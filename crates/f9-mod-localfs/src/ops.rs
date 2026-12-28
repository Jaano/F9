//! Local filesystem mutations: atomic `RENAME_EXCL` rename, delete/Trash/wipe,
//! mkdir, links (`SymlinkRelative`, `SymlinkAbsolute`, `HardLink`, `MacAlias`),
//! and attributes/BSD flags (`Ctrl+A` / `Ctrl+Alt+A`).

use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::fs as unix_fs;
use std::path::{Component, Path, PathBuf};

use f9_contracts::{LinkType, PanelResult};
use f9_platform::{lstat_meta, rename_exclusive};

use crate::transfer::map_io_error;

/// Deletion mode for `F8` / `Alt+Del` / secure wipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteMode {
    Trash,
    Permanent,
    SecureWipe { passes: u8 },
}

/// Optional native macOS hooks injected by `f9-ffi` (bound to Swift `F9MacPlatform`).
pub trait MacNativeFsHooks: Send + Sync {
    fn trash_item(&self, path: &Path) -> PanelResult<()>;
    fn create_mac_alias(&self, target: &Path, alias_path: &Path) -> PanelResult<()>;
}

/// Default headless hooks used in standalone Rust unit tests when Swift `F9MacPlatform` is not linked.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultMacHooks;

impl MacNativeFsHooks for DefaultMacHooks {
    fn trash_item(&self, path: &Path) -> PanelResult<()> {
        let meta = lstat_meta(path).map_err(map_io_error)?;
        if meta.is_dir && !meta.is_symlink {
            fs::remove_dir_all(path).map_err(map_io_error)
        } else {
            fs::remove_file(path).map_err(map_io_error)
        }
    }

    fn create_mac_alias(&self, target: &Path, alias_path: &Path) -> PanelResult<()> {
        unix_fs::symlink(target, alias_path).map_err(map_io_error)
    }
}

/// Atomically renames `src` to `dst` using macOS `renameatx_np(RENAME_EXCL)` (fails if `dst` exists).
///
/// # Errors
/// Returns [`PanelError::AlreadyExists`] if `dst` already exists, or another [`PanelError`].
pub fn atomic_rename(src: &Path, dst: &Path) -> PanelResult<()> {
    rename_exclusive(src, dst).map_err(map_io_error)
}

/// Creates a directory (single or nested).
///
/// # Errors
/// Returns [`PanelError`] if creation fails.
pub fn make_directory(path: &Path, recursive: bool) -> PanelResult<()> {
    if recursive {
        fs::create_dir_all(path).map_err(map_io_error)
    } else {
        fs::create_dir(path).map_err(map_io_error)
    }
}

/// Deletes `target` via native Trash, permanent unlink, or multi-pass secure wipe.
///
/// # Errors
/// Returns [`PanelError`] if deletion fails.
pub fn delete_entry(
    target: &Path,
    mode: DeleteMode,
    hooks: &dyn MacNativeFsHooks,
) -> PanelResult<()> {
    match mode {
        DeleteMode::Trash => hooks.trash_item(target),
        DeleteMode::Permanent => {
            let meta = lstat_meta(target).map_err(map_io_error)?;
            if meta.is_dir && !meta.is_symlink {
                fs::remove_dir_all(target).map_err(map_io_error)
            } else {
                fs::remove_file(target).map_err(map_io_error)
            }
        }
        DeleteMode::SecureWipe { passes } => wipe_entry(target, passes.max(1)),
    }
}

/// Overwrites regular file contents across `passes` patterns (`0x00`/`0xFF`/`0xAA`) and unlinks.
fn wipe_entry(target: &Path, passes: u8) -> PanelResult<()> {
    let meta = lstat_meta(target).map_err(map_io_error)?;
    if meta.is_dir && !meta.is_symlink {
        for entry_res in fs::read_dir(target).map_err(map_io_error)? {
            let entry = entry_res.map_err(map_io_error)?;
            wipe_entry(&entry.path(), passes)?;
        }
        return fs::remove_dir(target).map_err(map_io_error);
    }

    if !meta.is_symlink && meta.size > 0 {
        let mut file = OpenOptions::new()
            .write(true)
            .open(target)
            .map_err(map_io_error)?;
        let patterns: [u8; 3] = [0x00, 0xFF, 0xAA];
        let chunk_size = usize::try_from(meta.size.min(64 * 1024)).unwrap_or(64 * 1024);
        let mut buf = vec![0_u8; chunk_size];

        for pass in 0..passes {
            let byte = patterns[usize::from(pass) % patterns.len()];
            buf.fill(byte);
            file.seek(SeekFrom::Start(0)).map_err(map_io_error)?;
            let mut remaining = meta.size;
            while remaining > 0 {
                let to_write =
                    usize::try_from(remaining.min(buf.len() as u64)).unwrap_or(buf.len());
                file.write_all(&buf[..to_write]).map_err(map_io_error)?;
                remaining -= to_write as u64;
            }
            file.sync_all().map_err(map_io_error)?;
        }
    }
    fs::remove_file(target).map_err(map_io_error)
}

/// Creates a relative symlink, absolute symlink, hard link, or macOS Finder Alias (`Alt+F6`).
///
/// # Errors
/// Returns [`PanelError`] if link creation fails.
pub fn create_link(
    target: &Path,
    link_path: &Path,
    kind: LinkType,
    hooks: &dyn MacNativeFsHooks,
) -> PanelResult<()> {
    match kind {
        LinkType::SymlinkAbsolute => {
            let abs = if target.is_absolute() {
                target.to_path_buf()
            } else {
                fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf())
            };
            unix_fs::symlink(&abs, link_path).map_err(map_io_error)
        }
        LinkType::SymlinkRelative => {
            let base = link_path.parent().unwrap_or_else(|| Path::new("/"));
            let rel = compute_relative_path(base, target);
            unix_fs::symlink(&rel, link_path).map_err(map_io_error)
        }
        LinkType::HardLink => fs::hard_link(target, link_path).map_err(map_io_error),
        LinkType::MacAlias => hooks.create_mac_alias(target, link_path),
    }
}

/// Computes a clean relative path from `from_dir` to `to_target`.
#[must_use]
pub fn compute_relative_path(from_dir: &Path, to_target: &Path) -> PathBuf {
    let from_comps: Vec<Component<'_>> = from_dir.components().collect();
    let to_comps: Vec<Component<'_>> = to_target.components().collect();

    let mut common = 0;
    while common < from_comps.len()
        && common < to_comps.len()
        && from_comps[common] == to_comps[common]
    {
        common += 1;
    }

    let mut result = PathBuf::new();
    for _ in common..from_comps.len() {
        result.push("..");
    }
    for comp in &to_comps[common..] {
        result.push(comp.as_os_str());
    }
    if result.as_os_str().is_empty() {
        result.push(".");
    }
    result
}
