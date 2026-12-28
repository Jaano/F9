//! Native macOS `libproc` and `sysctl` process inspection (backing `f9-mod-tasks`).

use std::ffi::CStr;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Metadata for a running macOS process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: i32,
    pub ppid: i32,
    pub pgid: i32,
    pub uid: u32,
    pub gid: u32,
    pub status: u32,
    pub name: String,
    pub executable_path: Option<PathBuf>,
    /// `None` when macOS denies access to another user's process.
    pub task: Option<TaskInfo>,
}

/// Resource counters of a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskInfo {
    pub rss_bytes: u64,
    pub virtual_bytes: u64,
    pub user_ns: u64,
    pub system_ns: u64,
    pub threads: u32,
    pub faults: u64,
    pub context_switches: u64,
    pub unix_syscalls: u64,
    pub mach_syscalls: u64,
}

/// Start time and scheduling priority, readable for every process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessSchedule {
    pub start_sec: i64,
    pub nice: i8,
}

/// Lists all active PIDs on the macOS host via `proc_listallpids`.
pub fn list_pids() -> io::Result<Vec<i32>> {
    // SAFETY: NULL/0 asks for the number of processes.
    let expected = unsafe { libc::proc_listallpids(core::ptr::null_mut(), 0) };
    if expected <= 0 {
        return Err(io::Error::last_os_error());
    }
    let mut capacity = expected as usize + 64;
    loop {
        let mut pids = vec![0_i32; capacity];
        let buf_bytes = i32::try_from(capacity * core::mem::size_of::<i32>()).unwrap_or(i32::MAX);
        // SAFETY: `pids` has `buf_bytes` writable bytes.
        let filled = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), buf_bytes) };
        if filled < 0 {
            return Err(io::Error::last_os_error());
        }
        if (filled as usize) < capacity {
            pids.truncate(filled as usize);
            pids.retain(|&pid| pid > 0);
            return Ok(pids);
        }
        capacity *= 2;
    }
}

/// Reads one fixed-size `proc_pidinfo` flavor; `T` must be the C struct of that flavor.
fn pid_info<T>(pid: i32, flavor: libc::c_int) -> io::Result<T> {
    let mut info = core::mem::MaybeUninit::<T>::zeroed();
    let size = i32::try_from(core::mem::size_of::<T>()).unwrap_or(0);
    // SAFETY: `info` has `size` writable bytes.
    let got = unsafe { libc::proc_pidinfo(pid, flavor, 0, info.as_mut_ptr().cast(), size) };
    if got < size {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel filled the whole struct, which holds plain integers and arrays.
    Ok(unsafe { info.assume_init() })
}

fn c_text(chars: &[libc::c_char]) -> String {
    let bytes: Vec<u8> = chars
        .iter()
        .map(|&c| u8::from_ne_bytes(c.to_ne_bytes()))
        .take_while(|&c| c != 0)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn executable_path(pid: i32) -> Option<PathBuf> {
    let mut buf = vec![0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buf` has `PROC_PIDPATHINFO_MAXSIZE` writable bytes.
    let len = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    (len > 0).then(|| PathBuf::from(String::from_utf8_lossy(&buf[..len as usize]).into_owned()))
}

fn mach_to_ns(ticks: u64) -> u64 {
    static TIMEBASE: OnceLock<(u64, u64)> = OnceLock::new();
    #[allow(deprecated)]
    let (numer, denom) = *TIMEBASE.get_or_init(|| {
        let mut info = libc::mach_timebase_info { numer: 0, denom: 0 };
        // SAFETY: `info` is a valid out pointer.
        unsafe { libc::mach_timebase_info(&raw mut info) };
        (u64::from(info.numer.max(1)), u64::from(info.denom.max(1)))
    });
    u64::try_from(u128::from(ticks) * u128::from(numer) / u128::from(denom)).unwrap_or(u64::MAX)
}

fn task_info(pid: i32) -> Option<TaskInfo> {
    let task: libc::proc_taskinfo = pid_info(pid, libc::PROC_PIDTASKINFO).ok()?;
    let count = |value: i32| u64::try_from(value).unwrap_or(0);
    Some(TaskInfo {
        rss_bytes: task.pti_resident_size,
        virtual_bytes: task.pti_virtual_size,
        user_ns: mach_to_ns(task.pti_total_user),
        system_ns: mach_to_ns(task.pti_total_system),
        threads: u32::try_from(task.pti_threadnum).unwrap_or(0),
        faults: count(task.pti_faults),
        context_switches: count(task.pti_csw),
        unix_syscalls: count(task.pti_syscalls_unix),
        mach_syscalls: count(task.pti_syscalls_mach),
    })
}

/// The identity fields that both kernel records carry.
struct Identity {
    parent: i32,
    group: i32,
    uid: u32,
    gid: u32,
    status: u32,
    name: String,
}

fn identity(pid: i32, executable: Option<&Path>) -> io::Result<Identity> {
    let to_pid = |value: u32| i32::try_from(value).unwrap_or(0);
    if let Ok(full) = pid_info::<libc::proc_bsdinfo>(pid, libc::PROC_PIDTBSDINFO) {
        let name = c_text(&full.pbi_name);
        return Ok(Identity {
            parent: to_pid(full.pbi_ppid),
            group: to_pid(full.pbi_pgid),
            uid: full.pbi_uid,
            gid: full.pbi_gid,
            status: full.pbi_status,
            name: if name.is_empty() {
                c_text(&full.pbi_comm)
            } else {
                name
            },
        });
    }
    let short: libc::proc_bsdshortinfo = pid_info(pid, libc::PROC_PIDT_SHORTBSDINFO)?;
    // The short record truncates the name to 16 bytes.
    let truncated = c_text(&short.pbsi_comm);
    let name = executable
        .and_then(Path::file_name)
        .and_then(|file| file.to_str())
        .filter(|file| file.starts_with(&truncated))
        .map_or_else(|| truncated.clone(), str::to_owned);
    Ok(Identity {
        parent: to_pid(short.pbsi_ppid),
        group: to_pid(short.pbsi_pgid),
        uid: short.pbsi_uid,
        gid: short.pbsi_gid,
        status: short.pbsi_status,
        name,
    })
}

/// Inspects a single process. Other users' processes come without resource counters.
pub fn inspect_process(pid: i32) -> io::Result<ProcessInfo> {
    let executable_path = executable_path(pid);
    let identity = identity(pid, executable_path.as_deref())?;
    Ok(ProcessInfo {
        pid,
        ppid: identity.parent,
        pgid: identity.group,
        uid: identity.uid,
        gid: identity.gid,
        status: identity.status,
        name: if identity.name.is_empty() {
            format!("pid-{pid}")
        } else {
            identity.name
        },
        executable_path,
        task: task_info(pid),
    })
}

/// Fills `buf` with one `sysctl` value and returns its length.
fn sysctl_bytes(mib: &mut [libc::c_int], buf: &mut [u8]) -> Option<usize> {
    let mut len = buf.len();
    // SAFETY: `buf` has `len` writable bytes and `mib` holds `mib.len()` entries.
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            buf.as_mut_ptr().cast(),
            &raw mut len,
            core::ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && len > 0).then_some(len.min(buf.len()))
}

/// Start time and nice value of `pid` from its `kinfo_proc` record.
pub fn process_schedule(pid: i32) -> Option<ProcessSchedule> {
    // Layout of `struct kinfo_proc`, the same on `x86_64` and `arm64`.
    const SIZE: usize = 648;
    const START_SEC: usize = 0;
    const NICE: usize = 242;
    let mut buf = [0_u8; SIZE];
    let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
    let len = sysctl_bytes(&mut mib, &mut buf)?;
    (len == SIZE).then(|| ProcessSchedule {
        start_sec: i64::from_ne_bytes(array_at(&buf, START_SEC)),
        nice: i8::from_ne_bytes(array_at(&buf, NICE)),
    })
}

/// Name of the account `uid`, or the number when there is none.
pub fn user_name(uid: u32) -> String {
    let mut passwd = core::mem::MaybeUninit::<libc::passwd>::zeroed();
    let mut text = [0 as libc::c_char; 1024];
    let mut found = core::ptr::null_mut();
    // SAFETY: all out pointers are valid and `text` holds `text.len()` bytes.
    let rc = unsafe {
        libc::getpwuid_r(
            uid,
            passwd.as_mut_ptr(),
            text.as_mut_ptr(),
            text.len(),
            &raw mut found,
        )
    };
    if rc == 0 && !found.is_null() {
        // SAFETY: on success `pw_name` is a NUL-terminated string inside `text`.
        let name = unsafe { CStr::from_ptr((*found).pw_name) };
        return name.to_string_lossy().into_owned();
    }
    uid.to_string()
}

/// Current working folder of `pid`; `None` when macOS denies access.
pub fn working_directory(pid: i32) -> Option<PathBuf> {
    let info: libc::proc_vnodepathinfo = pid_info(pid, libc::PROC_PIDVNODEPATHINFO).ok()?;
    let path = c_text(info.pvi_cdir.vip_path.as_flattened());
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// Arguments and environment of `pid`; `None` when macOS denies access.
pub fn arguments_and_environment(pid: i32) -> Option<(Vec<String>, Vec<String>)> {
    let mut max = [0_u8; 4];
    sysctl_bytes(&mut [libc::CTL_KERN, libc::KERN_ARGMAX], &mut max)?;
    let mut buf = vec![0_u8; usize::try_from(i32::from_ne_bytes(max)).ok()?];
    let len = sysctl_bytes(&mut [libc::CTL_KERN, libc::KERN_PROCARGS2, pid], &mut buf)?;
    parse_arguments(&buf[..len])
}

/// Splits a `KERN_PROCARGS2` record: `argc`, the executable path, padding, then strings.
fn parse_arguments(record: &[u8]) -> Option<(Vec<String>, Vec<String>)> {
    let argc = usize::try_from(i32::from_ne_bytes(record.get(..4)?.try_into().ok()?)).ok()?;
    let rest = &record[4..];
    let path_end = rest.iter().position(|&b| b == 0)?;
    let first = path_end + rest[path_end..].iter().position(|&b| b != 0)?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let mut strings = rest[first..].split(|&b| b == 0);
    let arguments: Vec<String> = strings.by_ref().take(argc).map(text).collect();
    let environment = strings
        .skip_while(|s| s.is_empty())
        .take_while(|s| !s.is_empty())
        .map(text)
        .collect();
    Some((arguments, environment))
}

/// Open files and sockets of `pid`, one line per descriptor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Descriptors {
    pub files: Vec<String>,
    pub sockets: Vec<String>,
}

fn array_at<const N: usize>(buf: &[u8], offset: usize) -> [u8; N] {
    let mut out = [0; N];
    out.copy_from_slice(&buf[offset..offset + N]);
    out
}

/// Lists the open files and sockets of `pid`; `None` when macOS denies access.
pub fn open_descriptors(pid: i32) -> Option<Descriptors> {
    const PROC_PIDFDVNODEPATHINFO: libc::c_int = 2;
    const PROC_PIDFDSOCKETINFO: libc::c_int = 3;
    // Layout of `vnode_fdinfowithpath`, the same on `x86_64` and `arm64`.
    const VNODE_SIZE: usize = 1200;
    const VNODE_PATH: usize = 176;
    let record = core::mem::size_of::<libc::proc_fdinfo>();
    // SAFETY: NULL/0 asks for the buffer size.
    let needed =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, core::ptr::null_mut(), 0) };
    if needed <= 0 {
        return None;
    }
    let empty = libc::proc_fdinfo {
        proc_fd: 0,
        proc_fdtype: 0,
    };
    let mut fds = vec![empty; needed as usize / record + 16];
    let size = i32::try_from(fds.len() * record).ok()?;
    // SAFETY: `fds` has `size` writable bytes.
    let got =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast(), size) };
    if got <= 0 {
        return None;
    }
    fds.truncate(got as usize / record);

    let mut out = Descriptors::default();
    let mut buf = [0_u8; VNODE_SIZE];
    for fd in fds {
        let (flavor, size) = match i32::try_from(fd.proc_fdtype).unwrap_or(-1) {
            libc::PROX_FDTYPE_VNODE => (PROC_PIDFDVNODEPATHINFO, VNODE_SIZE),
            libc::PROX_FDTYPE_SOCKET => (PROC_PIDFDSOCKETINFO, SOCKET_INFO_SIZE),
            _ => continue,
        };
        // SAFETY: `buf` holds at least `size` writable bytes.
        let got = unsafe {
            libc::proc_pidfdinfo(
                pid,
                fd.proc_fd,
                flavor,
                buf.as_mut_ptr().cast(),
                i32::try_from(size).unwrap_or(0),
            )
        };
        if usize::try_from(got).unwrap_or(0) < size {
            continue;
        }
        if flavor == PROC_PIDFDVNODEPATHINFO {
            let path = bytes_text(&buf[VNODE_PATH..]);
            if !path.is_empty() {
                out.files.push(format!("fd {:<4} {path}", fd.proc_fd));
            }
        } else if let Some(socket) = socket_line(&buf[..SOCKET_INFO_SIZE]) {
            out.sockets.push(format!("fd {:<4} {socket}", fd.proc_fd));
        }
    }
    Some(out)
}

fn bytes_text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// Size of `socket_fdinfo`, the same on `x86_64` and `arm64`, as are the offsets below.
const SOCKET_INFO_SIZE: usize = 792;

fn socket_line(info: &[u8]) -> Option<String> {
    const FAMILY: usize = 184;
    const KIND: usize = 256;
    const FOREIGN_PORT: usize = 264;
    const LOCAL_PORT: usize = 268;
    const FOREIGN_ADDRESS: usize = 296;
    const LOCAL_ADDRESS: usize = 312;
    const IPV4_IN_ADDRESS: usize = 12;
    const TCP_STATE: usize = 344;
    const UNIX_PATH: usize = 282;
    const UNIX_PATH_LEN: usize = 104;
    const SOCKINFO_TCP: i32 = 2;
    const TCP_STATES: [&str; 11] = [
        "CLOSED",
        "LISTEN",
        "SYN_SENT",
        "SYN_RECEIVED",
        "ESTABLISHED",
        "CLOSE_WAIT",
        "FIN_WAIT_1",
        "CLOSING",
        "LAST_ACK",
        "FIN_WAIT_2",
        "TIME_WAIT",
    ];
    let int = |offset| i32::from_ne_bytes(array_at(info, offset));
    let family = int(FAMILY);
    if family == libc::AF_UNIX {
        let path = bytes_text(&info[UNIX_PATH..UNIX_PATH + UNIX_PATH_LEN]);
        return (!path.is_empty()).then(|| format!("UNIX  {path}"));
    }
    let v6 = family == libc::AF_INET6;
    if !v6 && family != libc::AF_INET {
        return None;
    }
    let endpoint = |address: usize, port: usize| {
        let ip = if v6 {
            IpAddr::V6(Ipv6Addr::from(array_at::<16>(info, address)))
        } else {
            IpAddr::V4(Ipv4Addr::from(array_at::<4>(
                info,
                address + IPV4_IN_ADDRESS,
            )))
        };
        // The port is in network byte order in the low half of the integer.
        SocketAddr::new(ip, u16::from_be(int(port) as u16))
    };
    let local = endpoint(LOCAL_ADDRESS, LOCAL_PORT);
    let remote = endpoint(FOREIGN_ADDRESS, FOREIGN_PORT);
    let version = if v6 { '6' } else { '4' };
    Some(if int(KIND) == SOCKINFO_TCP {
        let state = usize::try_from(int(TCP_STATE))
            .ok()
            .and_then(|state| TCP_STATES.get(state))
            .unwrap_or(&"?");
        format!("TCP{version}  {local} -> {remote}  [{state}]")
    } else {
        format!("UDP{version}  {local} -> {remote}")
    })
}

/// Sends `SIGTERM` (or `SIGKILL` when `force == true`) to a macOS process `pid`.
pub fn terminate_process(pid: i32, force: bool) -> io::Result<()> {
    if pid <= 1 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to signal PID <= 1",
        ));
    }
    let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
    // SAFETY: `libc::kill` takes a valid positive pid and standard POSIX signal constant.
    let rc = unsafe { libc::kill(pid, sig) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Whether `pid` still exists.
pub fn process_exists(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || io::Error::last_os_error().kind() == io::ErrorKind::PermissionDenied
}
