//! Native macOS POSIX and APFS filesystem primitives (`clonefile`, `renameatx_np`, xattrs, and BSD flags).

use std::ffi::{CString, OsStr};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

const CLONE_NOFOLLOW: u32 = 0x0001;
const RENAME_EXCL: u32 = 0x0000_0004;

unsafe extern "C" {
    fn clonefile(src: *const libc::c_char, dst: *const libc::c_char, flags: u32) -> libc::c_int;
    fn renameatx_np(
        fromfd: libc::c_int,
        from: *const libc::c_char,
        tofd: libc::c_int,
        to: *const libc::c_char,
        flags: libc::c_uint,
    ) -> libc::c_int;
}

fn path_to_cstring(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "path contains interior NUL byte",
        )
    })
}

fn name_to_cstring(name: &str) -> io::Result<CString> {
    CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "xattr name contains NUL byte"))
}

/// Performs an APFS Copy-on-Write clone of `src` to `dst` without following a trailing symlink.
pub fn clonefile_path(src: &Path, dst: &Path) -> io::Result<()> {
    let c_src = path_to_cstring(src)?;
    let c_dst = path_to_cstring(dst)?;
    // SAFETY: Both pointers are valid NUL-terminated C strings for the duration of the syscall.
    let rc = unsafe { clonefile(c_src.as_ptr(), c_dst.as_ptr(), CLONE_NOFOLLOW) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Atomically renames `src` to `dst`, failing with `AlreadyExists` if `dst` already exists.
pub fn rename_exclusive(src: &Path, dst: &Path) -> io::Result<()> {
    let c_src = path_to_cstring(src)?;
    let c_dst = path_to_cstring(dst)?;
    // SAFETY: Both pointers are valid NUL-terminated C strings; AT_FDCWD uses cwd for relative paths.
    let rc = unsafe {
        renameatx_np(
            libc::AT_FDCWD,
            c_src.as_ptr(),
            libc::AT_FDCWD,
            c_dst.as_ptr(),
            RENAME_EXCL,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Copies permissions, ACL, flags, times and extended attributes onto a file that replaces `from`.
///
/// # Errors
/// Returns an `io::Error` if `copyfile` fails.
pub fn copy_metadata(from: &Path, to: &Path) -> io::Result<()> {
    let from = path_to_cstring(from)?;
    let to = path_to_cstring(to)?;
    // SAFETY: both arguments are valid NUL-terminated paths and no state object is used.
    let rc = unsafe {
        libc::copyfile(
            from.as_ptr(),
            to.as_ptr(),
            std::ptr::null_mut(),
            libc::COPYFILE_METADATA,
        )
    };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Lists extended attribute names attached to `path` (without following symlinks).
pub fn list_xattrs(path: &Path) -> io::Result<Vec<String>> {
    let c_path = path_to_cstring(path)?;
    // SAFETY: Querying buffer size with null pointer and zero size is defined by macOS listxattr(2).
    let needed = unsafe {
        libc::listxattr(
            c_path.as_ptr(),
            core::ptr::null_mut(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    if needed < 0 {
        return Err(io::Error::last_os_error());
    }
    if needed == 0 {
        return Ok(Vec::new());
    }
    let mut buf = vec![0_u8; needed as usize];
    // SAFETY: `buf` has capacity `needed` bytes and `c_path` is NUL-terminated.
    let got = unsafe {
        libc::listxattr(
            c_path.as_ptr(),
            buf.as_mut_ptr().cast::<libc::c_char>(),
            buf.len(),
            libc::XATTR_NOFOLLOW,
        )
    };
    if got < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut names = Vec::new();
    for slice in buf[..got as usize].split(|&b| b == 0) {
        if !slice.is_empty() {
            names.push(String::from_utf8_lossy(slice).into_owned());
        }
    }
    Ok(names)
}

/// Reads extended attribute `name` from `path` (without following symlinks).
pub fn get_xattr(path: &Path, name: &str) -> io::Result<Vec<u8>> {
    let c_path = path_to_cstring(path)?;
    let c_name = name_to_cstring(name)?;
    // SAFETY: Querying size with null value pointer is defined by macOS getxattr(2).
    let needed = unsafe {
        libc::getxattr(
            c_path.as_ptr(),
            c_name.as_ptr(),
            core::ptr::null_mut(),
            0,
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    if needed < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = vec![0_u8; needed as usize];
    // SAFETY: `buf` has length `needed` bytes and C strings remain valid across the call.
    let got = unsafe {
        libc::getxattr(
            c_path.as_ptr(),
            c_name.as_ptr(),
            buf.as_mut_ptr().cast::<libc::c_void>(),
            buf.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    if got < 0 {
        return Err(io::Error::last_os_error());
    }
    buf.truncate(got as usize);
    Ok(buf)
}

/// Writes extended attribute `name` on `path` (without following symlinks).
pub fn set_xattr(path: &Path, name: &str, value: &[u8]) -> io::Result<()> {
    let c_path = path_to_cstring(path)?;
    let c_name = name_to_cstring(name)?;
    // SAFETY: `value` slice pointer and length match valid memory; C strings are NUL-terminated.
    let rc = unsafe {
        libc::setxattr(
            c_path.as_ptr(),
            c_name.as_ptr(),
            value.as_ptr().cast::<libc::c_void>(),
            value.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Removes extended attribute `name` from `path` (without following symlinks).
pub fn remove_xattr(path: &Path, name: &str) -> io::Result<()> {
    let c_path = path_to_cstring(path)?;
    let c_name = name_to_cstring(name)?;
    // SAFETY: C strings are NUL-terminated and valid for the duration of the syscall.
    let rc = unsafe { libc::removexattr(c_path.as_ptr(), c_name.as_ptr(), libc::XATTR_NOFOLLOW) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Reads macOS BSD `st_flags` (e.g., `UF_HIDDEN`, `UF_IMMUTABLE`) via `lstat(2)`.
pub fn get_bsd_flags(path: &Path) -> io::Result<u32> {
    let c_path = path_to_cstring(path)?;
    let mut st: libc::stat = unsafe { core::mem::zeroed() };
    // SAFETY: `st` is valid writable memory and `c_path` is NUL-terminated.
    let rc = unsafe { libc::lstat(c_path.as_ptr(), &raw mut st) };
    if rc == 0 {
        Ok(st.st_flags)
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Updates macOS BSD file flags on `path` via `chflags(2)`.
pub fn set_bsd_flags(path: &Path, flags: u32) -> io::Result<()> {
    let c_path = path_to_cstring(path)?;
    // SAFETY: `c_path` is a valid NUL-terminated C string.
    let rc = unsafe { libc::chflags(c_path.as_ptr(), flags) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Helper converting a path to a lossy display string without panicking.
pub fn os_str_display(s: &OsStr) -> String {
    s.to_string_lossy().into_owned()
}

/// Snapshot of a mounted macOS filesystem volume returned by `statfs(2)` / `getfsstat(2)`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct VolumeInfo {
    pub mount_point: String,
    pub device_name: String,
    pub fs_type: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub is_apfs: bool,
    pub is_readonly: bool,
    pub is_local: bool,
    /// `false` for mounts Finder hides, such as Time Machine snapshots.
    pub is_browsable: bool,
}

fn c_char_buf_to_string(buf: &[libc::c_char]) -> String {
    let bytes: Vec<u8> = buf
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn volume_from_statfs(st: &libc::statfs) -> VolumeInfo {
    let block_size = u64::from(st.f_bsize);
    let total_bytes = st.f_blocks.saturating_mul(block_size);
    let available_bytes = st.f_bavail.saturating_mul(block_size);
    let fs_type = c_char_buf_to_string(&st.f_fstypename);
    let mount_point = c_char_buf_to_string(&st.f_mntonname);
    let device_name = c_char_buf_to_string(&st.f_mntfromname);
    let flags = st.f_flags;
    let is_apfs = fs_type.eq_ignore_ascii_case("apfs");
    let is_readonly = (flags & (libc::MNT_RDONLY as u32)) != 0;
    let is_local = (flags & (libc::MNT_LOCAL as u32)) != 0;
    let is_browsable = (flags & (libc::MNT_DONTBROWSE as u32)) == 0;

    VolumeInfo {
        mount_point,
        device_name,
        fs_type,
        total_bytes,
        available_bytes,
        is_apfs,
        is_readonly,
        is_local,
        is_browsable,
    }
}

/// Queries volume capacity and filesystem metadata for the volume hosting `path`.
pub fn stat_volume(path: &Path) -> io::Result<VolumeInfo> {
    let c_path = path_to_cstring(path)?;
    // SAFETY: `libc::statfs` is plain-old-data and zero-initialization is valid.
    let mut st: libc::statfs = unsafe { core::mem::zeroed() };
    // SAFETY: `c_path` is NUL-terminated and `st` is valid writable memory.
    let rc = unsafe { libc::statfs(c_path.as_ptr(), &raw mut st) };
    if rc == 0 {
        Ok(volume_from_statfs(&st))
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Lists all mounted macOS volumes via `getfsstat(2)` (`MNT_NOWAIT`).
pub fn list_mounted_volumes() -> io::Result<Vec<VolumeInfo>> {
    // SAFETY: Querying count with null buffer is defined by macOS getfsstat(2).
    let count = unsafe { libc::getfsstat(core::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if count <= 0 {
        return Ok(Vec::new());
    }
    let cap = usize::try_from(count).unwrap_or(0);
    // SAFETY: `libc::statfs` is POD.
    let mut buf: Vec<libc::statfs> = vec![unsafe { core::mem::zeroed() }; cap];
    let buf_bytes = i32::try_from(cap * core::mem::size_of::<libc::statfs>())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "getfsstat buffer overflow"))?;
    // SAFETY: `buf` has `buf_bytes` writable bytes.
    let got = unsafe { libc::getfsstat(buf.as_mut_ptr(), buf_bytes, libc::MNT_NOWAIT) };
    if got < 0 {
        return Err(io::Error::last_os_error());
    }
    let got_len = usize::try_from(got).unwrap_or(0).min(buf.len());
    let mut volumes = Vec::with_capacity(got_len);
    for st in &buf[..got_len] {
        let info = volume_from_statfs(st);
        if info.mount_point == "/" || info.mount_point.starts_with("/Volumes/") {
            volumes.push(info);
        }
    }
    Ok(volumes)
}

/// Returns `true` if `a` and `b` reside on the same mounted filesystem device (`st_dev`).
pub fn same_filesystem(a: &Path, b: &Path) -> io::Result<bool> {
    let ca = path_to_cstring(a)?;
    let cb = path_to_cstring(b)?;
    // SAFETY: `libc::stat` is POD.
    let mut sta: libc::stat = unsafe { core::mem::zeroed() };
    let mut stb: libc::stat = unsafe { core::mem::zeroed() };
    // SAFETY: Valid NUL-terminated C strings and out pointers.
    if unsafe { libc::lstat(ca.as_ptr(), &raw mut sta) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::lstat(cb.as_ptr(), &raw mut stb) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(sta.st_dev == stb.st_dev)
}

/// Whether the volume of `path` tells names apart by letter case.
#[must_use]
pub fn case_sensitive(path: &Path) -> bool {
    let Ok(path) = path_to_cstring(path) else {
        return false;
    };
    // SAFETY: Valid NUL-terminated C string.
    unsafe { libc::pathconf(path.as_ptr(), libc::_PC_CASE_SENSITIVE) == 1 }
}

/// Checks whether a file has macOS `UF_HIDDEN` (`0x8000`) or leading dot.
pub const UF_HIDDEN_FLAG: u32 = libc::UF_HIDDEN;
/// Checks whether a file has macOS `UF_IMMUTABLE` (`0x0002`).
pub const UF_IMMUTABLE_FLAG: u32 = libc::UF_IMMUTABLE;

/// Raw `lstat(2)` metadata summary for `f9-mod-localfs` directory enumeration (zero extra syscalls).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PosixStat {
    pub size: u64,
    pub blocks_bytes: u64,
    pub mtime_sec: i64,
    pub mtime_nsec: u32,
    pub created_sec: i64,
    pub accessed_sec: i64,
    pub changed_sec: i64,
    pub links: u32,
    pub mode: u32,
    pub bsd_flags: u32,
    pub uid: u32,
    pub gid: u32,
    pub is_dir: bool,
    pub is_symlink: bool,
}

/// Performs `lstat(2)` on `path` without following a trailing symlink.
pub fn lstat_meta(path: &Path) -> io::Result<PosixStat> {
    let c_path = path_to_cstring(path)?;
    // SAFETY: `libc::stat` is POD.
    let mut st: libc::stat = unsafe { core::mem::zeroed() };
    // SAFETY: Valid NUL-terminated string and writable stat buffer.
    if unsafe { libc::lstat(c_path.as_ptr(), &raw mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let file_type = st.st_mode & libc::S_IFMT;
    Ok(PosixStat {
        size: u64::try_from(st.st_size).unwrap_or(0),
        blocks_bytes: u64::try_from(st.st_blocks).unwrap_or(0).saturating_mul(512),
        mtime_sec: st.st_mtime,
        mtime_nsec: u32::try_from(st.st_mtime_nsec).unwrap_or(0),
        created_sec: st.st_birthtime,
        accessed_sec: st.st_atime,
        changed_sec: st.st_ctime,
        links: u32::from(st.st_nlink),
        mode: u32::from(st.st_mode),
        bsd_flags: st.st_flags,
        uid: st.st_uid,
        gid: st.st_gid,
        is_dir: file_type == libc::S_IFDIR,
        is_symlink: file_type == libc::S_IFLNK,
    })
}

#[must_use]
pub fn user_name(uid: u32) -> Option<String> {
    let mut buffer = [0; 4096];
    let mut result = std::ptr::null_mut();
    // SAFETY: The record and buffer are writable and remain alive for the name copy.
    unsafe {
        let mut record: libc::passwd = std::mem::zeroed();
        let status = libc::getpwuid_r(
            uid,
            &raw mut record,
            buffer.as_mut_ptr(),
            buffer.len(),
            &raw mut result,
        );
        if status != 0 || result.is_null() || record.pw_name.is_null() {
            return None;
        }
        Some(
            std::ffi::CStr::from_ptr(record.pw_name)
                .to_string_lossy()
                .into_owned(),
        )
    }
}

#[must_use]
pub fn group_name(gid: u32) -> Option<String> {
    let mut buffer = [0; 4096];
    let mut result = std::ptr::null_mut();
    // SAFETY: The record and buffer are writable and remain alive for the name copy.
    unsafe {
        let mut record: libc::group = std::mem::zeroed();
        let status = libc::getgrgid_r(
            gid,
            &raw mut record,
            buffer.as_mut_ptr(),
            buffer.len(),
            &raw mut result,
        );
        if status != 0 || result.is_null() || record.gr_name.is_null() {
            return None;
        }
        Some(
            std::ffi::CStr::from_ptr(record.gr_name)
                .to_string_lossy()
                .into_owned(),
        )
    }
}

/// Updates file permissions (`chmod(2)`) and optionally BSD flags (`chflags(2)`).
pub fn set_mode_and_flags(
    path: &Path,
    mode: Option<u32>,
    bsd_flags: Option<u32>,
) -> io::Result<()> {
    let c_path = path_to_cstring(path)?;
    if let Some(m) = mode {
        let mode_t = libc::mode_t::try_from(m & 0o7777)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid mode bits"))?;
        // SAFETY: Valid NUL-terminated path string.
        if unsafe { libc::chmod(c_path.as_ptr(), mode_t) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    if let Some(flags) = bsd_flags {
        set_bsd_flags(path, flags)?;
    }
    Ok(())
}
