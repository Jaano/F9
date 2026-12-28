//! High-speed APFS/POSIX copy and move engine with adaptive 64 KiB–8 MiB buffers,
//! APFS `clonefile` fast path, sparse-file writing, xattrs/BSD flags preservation,
//! and optional `f9-sudo-helper` elevation routing.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs as unix_fs;
use std::path::Path;

use f9_contracts::{PanelError, PanelResult, TransferObserver};
use f9_platform::{
    clonefile_path, get_bsd_flags, get_xattr, list_xattrs, lstat_meta, rename_exclusive,
    same_filesystem, set_bsd_flags, set_mode_and_flags, set_xattr,
};
use f9_sudo_helper::{SudoClient, SudoRequest, SudoResponse};

pub const MIN_BUFFER_BYTES: usize = 64 * 1024;
pub const MAX_BUFFER_BYTES: usize = 8 * 1024 * 1024;

/// Conflict resolution strategy when destination already exists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OverwritePolicy {
    #[default]
    Fail,
    Overwrite,
    Skip,
}

/// How symlinks are handled during copy operations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SymlinkCopyMode {
    #[default]
    CopyLink,
    FollowLink,
}

/// Copy/move execution options gated by `CopyCapabilities`.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyOptions {
    pub overwrite: OverwritePolicy,
    pub preserve_mode: bool,
    pub preserve_xattrs: bool,
    pub preserve_bsd_flags: bool,
    pub use_apfs_clonefile: bool,
    pub sparse_files: bool,
    pub write_through: bool,
    pub symlink_mode: SymlinkCopyMode,
}

impl Default for CopyOptions {
    fn default() -> Self {
        Self {
            overwrite: OverwritePolicy::Fail,
            preserve_mode: true,
            preserve_xattrs: true,
            preserve_bsd_flags: true,
            use_apfs_clonefile: true,
            sparse_files: true,
            write_through: false,
            symlink_mode: SymlinkCopyMode::CopyLink,
        }
    }
}

/// Summary counters returned by [`copy_entry`] and [`move_entry`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CopyStats {
    pub files_copied: usize,
    pub dirs_created: usize,
    pub bytes_copied: u64,
    pub used_clonefile: usize,
    pub sparse_holes_skipped: usize,
    pub xattrs_copied: usize,
    pub bsd_flags_preserved: usize,
    pub used_atomic_rename: bool,
}

/// Chooses an adaptive I/O buffer size in `[64 KiB, 8 MiB]` based on source file size.
#[must_use]
pub const fn adaptive_buffer_size(file_size: u64) -> usize {
    if file_size <= 64 * 1024 {
        MIN_BUFFER_BYTES
    } else if file_size <= 1024 * 1024 {
        256 * 1024
    } else if file_size <= 32 * 1024 * 1024 {
        1024 * 1024
    } else if file_size <= 256 * 1024 * 1024 {
        4 * 1024 * 1024
    } else {
        MAX_BUFFER_BYTES
    }
}

/// Copies a file, symlink, or directory tree from `src` to `dst` honoring `options` and `observer`.
///
/// Uses APFS `clonefile(2)` first when enabled, preserving extended attributes and BSD flags,
/// and falls back to adaptive buffered / sparse I/O with cooperative cancellation.
///
/// # Errors
/// Returns [`PanelError`] on cancellation, conflict (`AlreadyExists`), permission, or I/O failure.
pub fn copy_entry(
    src: &Path,
    dst: &Path,
    options: CopyOptions,
    observer: Option<&dyn TransferObserver>,
) -> PanelResult<CopyStats> {
    if observer.is_some_and(TransferObserver::is_cancelled) {
        return Err(PanelError::Cancelled);
    }

    let meta = lstat_meta(src).map_err(map_io_error)?;
    let mut stats = CopyStats::default();

    if meta.is_symlink && options.symlink_mode == SymlinkCopyMode::CopyLink {
        copy_symlink(src, dst, options)?;
        stats.files_copied += 1;
        return Ok(stats);
    }

    let effective_is_dir = if meta.is_symlink && options.symlink_mode == SymlinkCopyMode::FollowLink
    {
        fs::metadata(src).map_err(map_io_error)?.is_dir()
    } else {
        meta.is_dir
    };

    if effective_is_dir {
        copy_directory_recursive(src, dst, options, observer, &mut stats)?;
    } else {
        copy_regular_file(src, dst, options, observer, &mut stats)?;
    }
    Ok(stats)
}

/// Moves `src` to `dst`: uses same-filesystem atomic rename when possible, or copy + remove across volumes.
///
/// # Errors
/// Returns [`PanelError`] on cancellation, conflict, permission, or I/O error.
pub fn move_entry(
    src: &Path,
    dst: &Path,
    options: CopyOptions,
    observer: Option<&dyn TransferObserver>,
) -> PanelResult<CopyStats> {
    if observer.is_some_and(TransferObserver::is_cancelled) {
        return Err(PanelError::Cancelled);
    }

    let dst_parent = dst.parent().unwrap_or_else(|| Path::new("/"));
    if same_filesystem(src, dst_parent).unwrap_or(false) {
        let renamed = match options.overwrite {
            OverwritePolicy::Fail => rename_exclusive(src, dst),
            OverwritePolicy::Skip => {
                if dst.exists() || lstat_meta(dst).is_ok() {
                    return Ok(CopyStats::default());
                }
                rename_exclusive(src, dst)
            }
            OverwritePolicy::Overwrite => fs::rename(src, dst),
        };
        match renamed {
            Ok(()) => {
                return Ok(CopyStats {
                    used_atomic_rename: true,
                    ..CopyStats::default()
                });
            }
            Err(err)
                if err.kind() == io::ErrorKind::CrossesDevices
                    || err.raw_os_error() == Some(18) =>
            {
                // Fall through to cross-volume copy + delete.
            }
            Err(err) => return Err(map_io_error(err)),
        }
    }

    let stats = copy_entry(src, dst, options, observer)?;
    let meta = lstat_meta(src).map_err(map_io_error)?;
    if meta.is_dir && !meta.is_symlink {
        fs::remove_dir_all(src).map_err(map_io_error)?;
    } else {
        fs::remove_file(src).map_err(map_io_error)?;
    }
    Ok(stats)
}

/// Executes an elevated mutation (`Mkdir`, `Rename`, `RemoveFile`, `RemoveDir`, `Chmod`)
/// through a connected `f9-sudo-helper` [`SudoClient`].
///
/// # Errors
/// Returns [`PanelError`] if IPC fails or the elevated helper returns an error response.
pub fn execute_elevated(client: &mut SudoClient, request: &SudoRequest) -> PanelResult<()> {
    let response = client
        .send(request)
        .map_err(|e| PanelError::Io(format!("sudo helper IPC error: {e}")))?;
    match response {
        SudoResponse::Ok
        | SudoResponse::Pong { .. }
        | SudoResponse::Entries { .. }
        | SudoResponse::Copied { .. } => Ok(()),
        SudoResponse::ShellStarted { .. } | SudoResponse::ShellExited { .. } => Err(
            PanelError::Io("the helper answered a file request with a shell".to_owned()),
        ),
        SudoResponse::CrossDevice => Err(PanelError::Io(
            "The destination is on another volume".into(),
        )),
        SudoResponse::Error { message } => Err(PanelError::PermissionDenied(message)),
    }
}

fn handle_existing_dst(dst: &Path, overwrite: OverwritePolicy) -> PanelResult<bool> {
    if lstat_meta(dst).is_err() {
        return Ok(true);
    }
    match overwrite {
        OverwritePolicy::Fail => Err(PanelError::AlreadyExists(dst.display().to_string())),
        OverwritePolicy::Skip => Ok(false),
        OverwritePolicy::Overwrite => {
            let meta = lstat_meta(dst).map_err(map_io_error)?;
            if meta.is_dir && !meta.is_symlink {
                fs::remove_dir_all(dst).map_err(map_io_error)?;
            } else {
                fs::remove_file(dst).map_err(map_io_error)?;
            }
            Ok(true)
        }
    }
}

fn copy_symlink(src: &Path, dst: &Path, options: CopyOptions) -> PanelResult<()> {
    if !handle_existing_dst(dst, options.overwrite)? {
        return Ok(());
    }
    let target = fs::read_link(src).map_err(map_io_error)?;
    unix_fs::symlink(&target, dst).map_err(map_io_error)?;
    if options.preserve_xattrs {
        let _ = copy_xattrs(src, dst);
    }
    Ok(())
}

fn copy_directory_recursive(
    src: &Path,
    dst: &Path,
    options: CopyOptions,
    observer: Option<&dyn TransferObserver>,
    stats: &mut CopyStats,
) -> PanelResult<()> {
    if observer.is_some_and(TransferObserver::is_cancelled) {
        return Err(PanelError::Cancelled);
    }

    if !dst.is_dir() {
        fs::create_dir_all(dst).map_err(map_io_error)?;
        stats.dirs_created += 1;
    }

    let entries = fs::read_dir(src).map_err(map_io_error)?;
    for entry_res in entries {
        if observer.is_some_and(TransferObserver::is_cancelled) {
            return Err(PanelError::Cancelled);
        }
        let entry = entry_res.map_err(map_io_error)?;
        let child_src = entry.path();
        let child_dst = dst.join(entry.file_name());
        let child_meta = lstat_meta(&child_src).map_err(map_io_error)?;
        if child_meta.is_symlink && options.symlink_mode == SymlinkCopyMode::CopyLink {
            copy_symlink(&child_src, &child_dst, options)?;
            stats.files_copied += 1;
        } else if child_meta.is_dir {
            copy_directory_recursive(&child_src, &child_dst, options, observer, stats)?;
        } else {
            copy_regular_file(&child_src, &child_dst, options, observer, stats)?;
        }
    }

    // Apply directory xattrs, mode, and BSD flags last (so UF_IMMUTABLE doesn't block child writes).
    apply_metadata(src, dst, options, stats)?;
    Ok(())
}

fn copy_regular_file(
    src: &Path,
    dst: &Path,
    options: CopyOptions,
    observer: Option<&dyn TransferObserver>,
    stats: &mut CopyStats,
) -> PanelResult<()> {
    if observer.is_some_and(TransferObserver::is_cancelled) {
        return Err(PanelError::Cancelled);
    }
    if !handle_existing_dst(dst, options.overwrite)? {
        return Ok(());
    }

    let meta = fs::metadata(src).map_err(map_io_error)?;
    let file_size = meta.len();
    if let Some(obs) = observer {
        obs.on_file_start(
            &src.display().to_string(),
            &dst.display().to_string(),
            file_size,
        );
    }

    // Fast path: APFS Copy-on-Write clonefile(2)
    if options.use_apfs_clonefile && !options.write_through && clonefile_path(src, dst).is_ok() {
        stats.used_clonefile += 1;
        stats.files_copied += 1;
        stats.bytes_copied = stats.bytes_copied.saturating_add(file_size);
        if options.preserve_bsd_flags {
            if let Ok(flags) = get_bsd_flags(src) {
                if flags != 0 {
                    let _ = set_bsd_flags(dst, flags);
                    stats.bsd_flags_preserved += 1;
                }
            }
        }
        if options.preserve_xattrs {
            if let Ok(names) = list_xattrs(src) {
                stats.xattrs_copied += names.len();
            }
        }
        if let Some(obs) = observer {
            obs.on_bytes_transferred(file_size);
            obs.on_file_complete(file_size);
        }
        return Ok(());
    }

    // Adaptive buffered / sparse copy fallback
    let mut reader = File::open(src).map_err(map_io_error)?;
    let mut writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(map_io_error)?;

    let buf_len = adaptive_buffer_size(file_size);
    let mut buf = vec![0_u8; buf_len];
    let mut total_written: u64 = 0;
    let mut ended_with_hole = false;

    loop {
        if observer.is_some_and(TransferObserver::is_cancelled) {
            drop(writer);
            let _ = fs::remove_file(dst);
            return Err(PanelError::Cancelled);
        }
        let n = reader.read(&mut buf).map_err(map_io_error)?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        if options.sparse_files {
            const SPARSE_BLOCK: usize = 64 * 1024;
            for sub in chunk.chunks(SPARSE_BLOCK) {
                if sub.iter().all(|&b| b == 0) {
                    writer
                        .seek(SeekFrom::Current(i64::try_from(sub.len()).unwrap_or(0)))
                        .map_err(map_io_error)?;
                    stats.sparse_holes_skipped += 1;
                    ended_with_hole = true;
                } else {
                    writer.write_all(sub).map_err(map_io_error)?;
                    ended_with_hole = false;
                }
            }
        } else {
            writer.write_all(chunk).map_err(map_io_error)?;
            ended_with_hole = false;
        }
        let delta = u64::try_from(n).unwrap_or(0);
        total_written = total_written.saturating_add(delta);
        if let Some(obs) = observer {
            obs.on_bytes_transferred(delta);
        }
    }

    if ended_with_hole {
        writer.set_len(total_written).map_err(map_io_error)?;
    }
    if options.write_through {
        writer.sync_all().map_err(map_io_error)?;
    }
    if let Ok(mtime) = meta.modified() {
        let _ = writer.set_modified(mtime);
    }
    drop(writer);

    apply_metadata(src, dst, options, stats)?;
    stats.files_copied += 1;
    stats.bytes_copied = stats.bytes_copied.saturating_add(total_written);
    if let Some(obs) = observer {
        obs.on_file_complete(file_size);
    }
    Ok(())
}

/// Writes `src` onto the end of the existing file `dst`: all of it, or with `resume` only
/// the part that `dst` does not have yet.
///
/// # Errors
/// Returns [`PanelError`] on cancellation or I/O failure; what was written stays.
pub fn append_file(
    src: &Path,
    dst: &Path,
    resume: bool,
    observer: Option<&dyn TransferObserver>,
) -> PanelResult<()> {
    let mut reader = File::open(src).map_err(map_io_error)?;
    let mut writer = OpenOptions::new()
        .append(true)
        .open(dst)
        .map_err(map_io_error)?;
    let size = reader.metadata().map_err(map_io_error)?.len();
    if let Some(obs) = observer {
        obs.on_file_start(&src.display().to_string(), &dst.display().to_string(), size);
    }
    if resume {
        let done = writer.metadata().map_err(map_io_error)?.len().min(size);
        reader.seek(SeekFrom::Start(done)).map_err(map_io_error)?;
        if let Some(obs) = observer {
            obs.on_bytes_transferred(done);
        }
    }
    let mut buf = vec![0_u8; adaptive_buffer_size(size)];
    loop {
        if observer.is_some_and(TransferObserver::is_cancelled) {
            return Err(PanelError::Cancelled);
        }
        let n = reader.read(&mut buf).map_err(map_io_error)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n]).map_err(map_io_error)?;
        if let Some(obs) = observer {
            obs.on_bytes_transferred(n as u64);
        }
    }
    if let Some(obs) = observer {
        obs.on_file_complete(size);
    }
    Ok(())
}

/// Copies the extended attributes, mode and flags that `options` ask for from `src` to `dst`.
///
/// # Errors
/// Returns [`PanelError`] if the destination does not accept them.
pub fn copy_metadata(src: &Path, dst: &Path, options: CopyOptions) -> PanelResult<()> {
    apply_metadata(src, dst, options, &mut CopyStats::default())
}

fn apply_metadata(
    src: &Path,
    dst: &Path,
    options: CopyOptions,
    stats: &mut CopyStats,
) -> PanelResult<()> {
    if options.preserve_xattrs {
        stats.xattrs_copied += copy_xattrs(src, dst)?;
    }
    let mode = if options.preserve_mode {
        lstat_meta(src).ok().map(|s| s.mode & 0o7777)
    } else {
        None
    };
    let flags = if options.preserve_bsd_flags {
        get_bsd_flags(src).ok().filter(|&f| f != 0)
    } else {
        None
    };
    if flags.is_some() {
        stats.bsd_flags_preserved += 1;
    }
    if mode.is_some() || flags.is_some() {
        set_mode_and_flags(dst, mode, flags).map_err(map_io_error)?;
    }
    Ok(())
}

fn copy_xattrs(src: &Path, dst: &Path) -> PanelResult<usize> {
    let Ok(names) = list_xattrs(src) else {
        return Ok(0);
    };
    let mut count = 0;
    for name in names {
        if let Ok(val) = get_xattr(src, &name) {
            set_xattr(dst, &name, &val).map_err(map_io_error)?;
            count += 1;
        }
    }
    Ok(count)
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn map_io_error(err: io::Error) -> PanelError {
    match err.kind() {
        io::ErrorKind::NotFound => PanelError::NotFound(err.to_string()),
        io::ErrorKind::PermissionDenied => PanelError::PermissionDenied(err.to_string()),
        io::ErrorKind::AlreadyExists => PanelError::AlreadyExists(err.to_string()),
        _ => PanelError::Io(err.to_string()),
    }
}
