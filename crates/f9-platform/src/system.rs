//! Host and memory facts shown by the Info panel.

use std::ffi::CStr;

/// Physical memory in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryStatus {
    pub total: u64,
    pub free: u64,
}

fn sysctl_u64(name: &CStr) -> Option<u64> {
    let mut value = 0_u64;
    let mut len = core::mem::size_of::<u64>();
    // SAFETY: `name` is NUL-terminated and `value` has `len` writable bytes; shorter values
    // fill its low bytes, and macOS is little-endian.
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&raw mut value).cast(),
            &raw mut len,
            core::ptr::null_mut(),
            0,
        )
    };
    (rc == 0).then_some(value)
}

#[must_use]
pub fn memory_status() -> Option<MemoryStatus> {
    let total = sysctl_u64(c"hw.memsize")?;
    let free = sysctl_u64(c"vm.page_free_count")? * sysctl_u64(c"hw.pagesize")?;
    Some(MemoryStatus { total, free })
}

#[must_use]
pub fn host_name() -> Option<String> {
    let mut buffer = [0_u8; 256];
    // SAFETY: `buffer` has room for the length passed.
    let rc = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len() - 1) };
    let name = CStr::from_bytes_until_nul(&buffer).ok()?;
    (rc == 0).then(|| name.to_string_lossy().into_owned())
}
