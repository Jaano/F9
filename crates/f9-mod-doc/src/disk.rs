//! Identity of a loaded file and the replacement write that keeps its metadata.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

static SAVE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Flags under which neither the file nor its replacement can be renamed or removed.
const LOCKED_FLAGS: u32 = 0x0000_0006 | 0x0006_0000;

/// What tells whether a file still is the one that was loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileStamp {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: (i64, i64),
}

impl FileStamp {
    pub(crate) fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        Some(Self {
            dev: meta.dev(),
            ino: meta.ino(),
            len: meta.len(),
            mtime: (meta.mtime(), meta.mtime_nsec()),
        })
    }
}

/// The file a chain of symbolic links ends at, which need not exist.
fn link_target(path: &Path) -> io::Result<PathBuf> {
    let mut path = path.to_path_buf();
    for _ in 0..32 {
        match fs::read_link(&path) {
            Ok(next) => {
                path = path
                    .parent()
                    .map_or_else(|| next.clone(), |dir| dir.join(&next));
            }
            Err(_) => return Ok(path),
        }
    }
    Err(io::Error::other("Too many levels of symbolic links"))
}

/// Writes `bytes` beside `target` and renames it into place; `new_file` refuses to replace.
pub(crate) fn write_replacing(target: &Path, bytes: &[u8], new_file: bool) -> io::Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let target = if new_file {
        target.to_path_buf()
    } else {
        link_target(target)?
    };
    let original = (!new_file).then(|| fs::metadata(&target).ok()).flatten();
    if original.is_some()
        && f9_platform::get_bsd_flags(&target).is_ok_and(|flags| flags & LOCKED_FLAGS != 0)
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "The file is locked",
        ));
    }
    let seq = SAVE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = target.file_name().and_then(|n| n.to_str()).unwrap_or("doc");
    let short: String = name.chars().take(40).collect();
    let tmp = target.with_file_name(format!(".{short}.{}.{seq}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    let result = file.write_all(bytes).and_then(|()| {
        if let Some(meta) = &original {
            keep_metadata(&target, meta, &tmp);
            file.set_modified(SystemTime::now())?;
        }
        file.sync_all()?;
        if new_file {
            fs::hard_link(&tmp, &target)
        } else {
            fs::rename(&tmp, &target)
        }
    });
    if new_file || result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Best effort: ownership and some attributes need privileges or filesystem support.
fn keep_metadata(from: &Path, meta: &fs::Metadata, to: &Path) {
    let _ = std::os::unix::fs::chown(to, Some(meta.uid()), Some(meta.gid()));
    if f9_platform::copy_metadata(from, to).is_err() {
        let _ = fs::set_permissions(to, fs::Permissions::from_mode(meta.mode() & 0o7777));
    }
}
