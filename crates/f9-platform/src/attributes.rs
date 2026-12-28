//! Changing ownership, permissions, BSD flags and timestamps.

use std::ffi::{CStr, CString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::apfs::{PosixStat, lstat_meta};

const PROTECTIVE_FLAGS: u32 = libc::UF_IMMUTABLE | libc::UF_APPEND | 0x0002_0000 | 0x0004_0000;

unsafe extern "C" {
    fn lchflags(path: *const libc::c_char, flags: libc::c_uint) -> libc::c_int;
}

/// A change to apply to an item. Everything not named here stays as it is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(
    clippy::unsafe_derive_deserialize,
    reason = "no field value can break the unsafe calls"
)]
pub struct AttributeEdit {
    pub set_mode: u32,
    pub clear_mode: u32,
    pub set_flags: u32,
    pub clear_flags: u32,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub modified: Option<i64>,
    pub accessed: Option<i64>,
    pub created: Option<i64>,
}

impl AttributeEdit {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Whether applying the edit to an item with `stat` would change anything.
    #[must_use]
    pub fn changes(&self, stat: &PosixStat) -> bool {
        let mode = stat.mode & 0o7777;
        (mode & !self.clear_mode) | self.set_mode != mode
            || (stat.bsd_flags & !self.clear_flags) | self.set_flags != stat.bsd_flags
            || self.uid.is_some_and(|uid| uid != stat.uid)
            || self.gid.is_some_and(|gid| gid != stat.gid)
            || self.modified.is_some()
            || self.accessed.is_some()
            || self.created.is_some()
    }

    /// Applies the edit to `path` itself; a symbolic link is never followed.
    ///
    /// # Errors
    /// Returns the first system error. Earlier parts of the edit stay applied.
    pub fn apply(&self, path: &Path) -> io::Result<()> {
        let stat = lstat_meta(path)?;
        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in path"))?;
        let flags = (stat.bsd_flags & !self.clear_flags) | self.set_flags;
        // Protective flags block every other change, so they are lifted first and set last.
        let mut current = stat.bsd_flags;
        if current & self.clear_flags & PROTECTIVE_FLAGS != 0 {
            current &= !self.clear_flags;
            change_flags(&c_path, current)?;
        }
        let uid = self.uid.filter(|uid| *uid != stat.uid);
        let gid = self.gid.filter(|gid| *gid != stat.gid);
        if uid.is_some() || gid.is_some() {
            // SAFETY: valid NUL-terminated path; `u32::MAX` leaves an owner unchanged.
            check(unsafe {
                libc::lchown(
                    c_path.as_ptr(),
                    uid.unwrap_or(u32::MAX),
                    gid.unwrap_or(u32::MAX),
                )
            })?;
        }
        let mode = stat.mode & 0o7777;
        let next_mode = (mode & !self.clear_mode) | self.set_mode;
        // `chown` drops the set-ID bits, so an owner change restores the mode.
        if next_mode != mode || ((uid.is_some() || gid.is_some()) && next_mode & 0o6000 != 0) {
            let next_mode = libc::mode_t::try_from(next_mode & 0o7777)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid mode bits"))?;
            // SAFETY: valid NUL-terminated path.
            check(unsafe {
                libc::fchmodat(
                    libc::AT_FDCWD,
                    c_path.as_ptr(),
                    next_mode,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            })?;
        }
        // Creation time goes last: an earlier modification time would pull it back.
        self.apply_times(&c_path)?;
        if flags != current {
            change_flags(&c_path, flags)?;
        }
        Ok(())
    }

    fn apply_times(&self, path: &CStr) -> io::Result<()> {
        if self.modified.is_some() || self.accessed.is_some() {
            let spec = |seconds: Option<i64>| libc::timespec {
                tv_sec: seconds.unwrap_or(0),
                tv_nsec: if seconds.is_some() {
                    0
                } else {
                    libc::UTIME_OMIT
                },
            };
            let times = [spec(self.accessed), spec(self.modified)];
            // SAFETY: valid path and an array of the two entries the call reads.
            check(unsafe {
                libc::utimensat(
                    libc::AT_FDCWD,
                    path.as_ptr(),
                    times.as_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            })?;
        }
        if let Some(seconds) = self.created {
            // SAFETY: `attrlist` is plain data.
            let mut list: libc::attrlist = unsafe { std::mem::zeroed() };
            list.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
            list.commonattr = libc::ATTR_CMN_CRTIME;
            let mut time = libc::timespec {
                tv_sec: seconds,
                tv_nsec: 0,
            };
            // SAFETY: the list names one `timespec`, which is what the buffer holds.
            check(unsafe {
                libc::setattrlist(
                    path.as_ptr(),
                    (&raw mut list).cast(),
                    (&raw mut time).cast(),
                    std::mem::size_of::<libc::timespec>(),
                    libc::FSOPT_NOFOLLOW,
                )
            })?;
        }
        Ok(())
    }
}

fn check(result: libc::c_int) -> io::Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn change_flags(path: &CStr, flags: u32) -> io::Result<()> {
    // SAFETY: valid NUL-terminated path.
    check(unsafe { lchflags(path.as_ptr(), flags) })
}

/// Every user account as `(uid, name)`, sorted by name. Call from one thread only.
#[must_use]
pub fn list_users() -> Vec<(u32, String)> {
    let mut users = Vec::new();
    // SAFETY: each record is copied before the next call overwrites it.
    unsafe {
        libc::setpwent();
        loop {
            let record = libc::getpwent();
            if record.is_null() {
                break;
            }
            let name = CStr::from_ptr((*record).pw_name)
                .to_string_lossy()
                .into_owned();
            users.push(((*record).pw_uid, name));
        }
        libc::endpwent();
    }
    sorted_by_name(users)
}

/// Every group as `(gid, name)`, sorted by name. Call from one thread only.
#[must_use]
pub fn list_groups() -> Vec<(u32, String)> {
    let mut groups = Vec::new();
    // SAFETY: each record is copied before the next call overwrites it.
    unsafe {
        libc::setgrent();
        loop {
            let record = libc::getgrent();
            if record.is_null() {
                break;
            }
            let name = CStr::from_ptr((*record).gr_name)
                .to_string_lossy()
                .into_owned();
            groups.push(((*record).gr_gid, name));
        }
        libc::endgrent();
    }
    sorted_by_name(groups)
}

fn sorted_by_name(mut entries: Vec<(u32, String)>) -> Vec<(u32, String)> {
    entries.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    entries.dedup();
    entries
}
