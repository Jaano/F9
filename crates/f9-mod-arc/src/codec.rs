//! `ArchiveCodec` trait, format detection, path-traversal guards, and streaming copy helpers.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use f9_contracts::{PanelError, PanelResult, TransferObserver};

/// Maximum single-entry extracted size guard against decompression bombs (2 GiB).
pub const MAX_EXTRACTED_ENTRY_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const STREAM_BUF_LEN: usize = 64 * 1024;
static TMP_ARCHIVE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Archive formats supported by the pure-Rust ADR-0003 codec stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArchiveFormat {
    Zip,
    Tar,
    TarGz,
    TarZst,
    SevenZ,
}

impl ArchiveFormat {
    /// Detects a supported archive format from filename extensions.
    #[must_use]
    #[allow(clippy::case_sensitive_file_extension_comparisons)]
    pub fn detect_from_path(path: &Path) -> Option<Self> {
        let lower = path.file_name()?.to_str()?.to_ascii_lowercase();
        if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
            Some(Self::TarGz)
        } else if lower.ends_with(".tar.zst") || lower.ends_with(".tzst") {
            Some(Self::TarZst)
        } else if lower.ends_with(".tar") {
            Some(Self::Tar)
        } else if lower.ends_with(".zip") || lower.ends_with(".jar") {
            Some(Self::Zip)
        } else if lower.ends_with(".7z") {
            Some(Self::SevenZ)
        } else {
            None
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Zip => "ZIP",
            Self::Tar => "TAR",
            Self::TarGz => "TAR.GZ",
            Self::TarZst => "TAR.ZST",
            Self::SevenZ => "7Z",
        }
    }
}

/// Normalized metadata for one entry inside an archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntryMeta {
    pub path: String,
    pub size: u64,
    pub packed_size: u64,
    pub mtime_sec: i64,
    pub mode: u32,
    pub crc32: u32,
    pub is_dir: bool,
}

/// Uniform codec contract implemented by `.zip`, `.tar`/`.tar.gz`/`.tar.zst`, and `.7z`.
pub trait ArchiveCodec: Send + Sync {
    fn format(&self) -> ArchiveFormat;
    fn list(&self, archive_path: &Path) -> PanelResult<Vec<ArchiveEntryMeta>>;
    fn extract(
        &self,
        archive_path: &Path,
        entry_paths: &[String],
        dest_dir: &Path,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()>;
    fn create(
        &self,
        archive_path: &Path,
        src_dir: &Path,
        item_names: &[String],
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()>;
    fn add_or_replace(
        &self,
        archive_path: &Path,
        internal_prefix: &str,
        src_dir: &Path,
        item_names: &[String],
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()>;
    fn delete_entries(
        &self,
        archive_path: &Path,
        entry_paths: &[String],
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()>;
}

/// Sanitizes an archive member path, blocking absolute paths, NUL bytes, and `..` traversal (zip-slip).
#[must_use]
pub fn sanitize_archive_path(raw: &str) -> Option<String> {
    if raw.contains('\0') {
        return None;
    }
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') {
        return None;
    }
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str()?;
                if !s.is_empty() {
                    parts.push(s);
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

/// Returns `true` when `candidate` equals `target` or is nested inside directory `target/`.
#[must_use]
pub fn entry_matches_selection(candidate: &str, targets: &[String]) -> bool {
    if targets.is_empty() {
        return true;
    }
    targets.iter().any(|t| {
        let norm = t.trim_matches('/');
        candidate == norm || candidate.starts_with(&format!("{norm}/"))
    })
}

/// Computes the relative output path inside `dest_dir` when extracting `entry_path` from `base_prefix`.
#[must_use]
pub fn relative_extract_path(entry_path: &str, base_prefix: &str) -> Option<PathBuf> {
    let clean = sanitize_archive_path(entry_path)?;
    let rel = if base_prefix.is_empty() {
        clean.as_str()
    } else {
        clean
            .strip_prefix(&format!("{}/", base_prefix.trim_matches('/')))
            .unwrap_or(clean.as_str())
    };
    let safe = sanitize_archive_path(rel)?;
    Some(PathBuf::from(safe))
}

/// Streams from `reader` into `writer` in 64 KiB chunks with cancellation and bomb-size checks.
pub fn copy_stream_guarded<R: Read + ?Sized, W: Write + ?Sized>(
    reader: &mut R,
    writer: &mut W,
    observer: Option<&dyn TransferObserver>,
) -> PanelResult<u64> {
    let mut buf = vec![0_u8; STREAM_BUF_LEN];
    let mut total = 0_u64;
    loop {
        if observer.is_some_and(TransferObserver::is_cancelled) {
            return Err(PanelError::Cancelled);
        }
        let n = reader
            .read(&mut buf)
            .map_err(|e| PanelError::Io(e.to_string()))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > MAX_EXTRACTED_ENTRY_BYTES {
            return Err(PanelError::Io(
                "archive entry exceeded safety extraction limit".to_owned(),
            ));
        }
        writer
            .write_all(&buf[..n])
            .map_err(|e| PanelError::Io(e.to_string()))?;
        if let Some(obs) = observer {
            obs.on_bytes_transferred(n as u64);
        }
    }
    Ok(total)
}

/// Collects `(archive_rel_path, disk_path, is_dir)` pairs recursively for `item_names` under `src_dir`.
pub fn collect_source_items(
    src_dir: &Path,
    item_names: &[String],
    internal_prefix: &str,
) -> io::Result<Vec<(String, PathBuf, bool)>> {
    let mut out = Vec::new();
    let prefix = internal_prefix.trim_matches('/');
    for name in item_names {
        let disk = src_dir.join(name);
        if !disk.exists() {
            continue;
        }
        let rel = if prefix.is_empty() {
            name.trim_matches('/').to_owned()
        } else {
            format!("{prefix}/{}", name.trim_matches('/'))
        };
        collect_recursive(&disk, &rel, &mut out)?;
    }
    Ok(out)
}

fn collect_recursive(
    disk_path: &Path,
    rel_path: &str,
    out: &mut Vec<(String, PathBuf, bool)>,
) -> io::Result<()> {
    let meta = fs::metadata(disk_path)?;
    if meta.is_dir() {
        out.push((rel_path.to_owned(), disk_path.to_path_buf(), true));
        let mut children: Vec<_> = fs::read_dir(disk_path)?.filter_map(Result::ok).collect();
        children.sort_by_key(fs::DirEntry::file_name);
        for child in children {
            let child_name = child.file_name().to_string_lossy().into_owned();
            let child_rel = format!("{rel_path}/{child_name}");
            collect_recursive(&child.path(), &child_rel, out)?;
        }
    } else {
        out.push((rel_path.to_owned(), disk_path.to_path_buf(), false));
    }
    Ok(())
}

/// Allocates a unique sibling temporary path for atomic archive rewrites.
#[must_use]
pub fn sibling_temp_archive_path(archive_path: &Path) -> PathBuf {
    let seq = TMP_ARCHIVE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = archive_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("archive");
    archive_path.with_file_name(format!(".{file_name}.f9tmp.{pid}.{seq}"))
}

/// Allocates a unique temporary staging directory for archive rebuilds.
pub fn unique_staging_dir(tag: &str) -> io::Result<PathBuf> {
    let seq = TMP_ARCHIVE_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("f9-arc-{tag}-{}-{seq}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}
