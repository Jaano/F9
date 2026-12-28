//! Structured Unix-socket IPC protocol for `f9-sudo-helper` (`f9_sudoapp`).
//!
//! Takes requests from the one process that started it, identified by its audit token and, in
//! signed builds, its code signature. Frames are length-prefixed and bounded.

mod shell;

use std::ffi::CString;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs as unix_fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use f9_platform::{AttributeEdit, Peer, signing_team};
use serde::{Deserialize, Serialize};

pub use f9_platform::{ProcessId, own_process};
pub use shell::ShellRequest;

use crate::shell::Shell;

/// The identifier the application is signed with.
const APP_IDENTIFIER: &str = "space.rosin.f9";

/// Maximum request frame size (1 MiB), read by the elevated helper.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
/// Maximum response frame size (256 MiB); folder listings can be large.
pub const MAX_RESPONSE_FRAME_BYTES: usize = 256 * 1024 * 1024;
/// Default inactivity timeout (15 minutes) before an elevated `f9_sudoapp` exits automatically.
pub const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 900;

/// Elevated operation request sent from `f9-core`/`f9-ffi` to `f9_sudoapp`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SudoRequest {
    Ping,
    Mkdir {
        path: PathBuf,
        mode: u32,
    },
    MkdirAll {
        path: PathBuf,
        mode: u32,
    },
    /// The item itself, not what a link points at; an empty list when there is none.
    Stat {
        path: PathBuf,
    },
    /// Appends the next part of `src` to the new file `part`, which offset `0` creates.
    CopyChunk {
        src: PathBuf,
        part: PathBuf,
        offset: u64,
    },
    /// Gives `part` the metadata of `src` and renames it to `dst`.
    CommitFile {
        src: PathBuf,
        part: PathBuf,
        dst: PathBuf,
        replace: bool,
    },
    CopyLink {
        src: PathBuf,
        dst: PathBuf,
        replace: bool,
    },
    /// Copies a folder's metadata once its contents are in place.
    FinishDir {
        src: PathBuf,
        dst: PathBuf,
    },
    /// Renames, or answers [`SudoResponse::CrossDevice`] when that takes a copy.
    MoveRename {
        src: PathBuf,
        dst: PathBuf,
        replace: bool,
    },
    Rename {
        src: PathBuf,
        dst: PathBuf,
    },
    RemoveFile {
        path: PathBuf,
    },
    RemoveDir {
        path: PathBuf,
    },
    Chmod {
        path: PathBuf,
        mode: u32,
    },
    SetAttributes {
        path: PathBuf,
        edit: AttributeEdit,
    },
    CreateSymlink {
        target: PathBuf,
        link_path: PathBuf,
    },
    CreateHardLink {
        target: PathBuf,
        link_path: PathBuf,
    },
    SecureWipe {
        path: PathBuf,
        passes: u8,
    },
    ListDirectory {
        path: PathBuf,
    },
    /// Answered by [`SudoResponse::ShellStarted`], then by [`SudoResponse::ShellExited`] on the
    /// same connection. Closing the connection hangs the shell up.
    SpawnShell(ShellRequest),
    /// Sends `SIGTERM` to a process group of the root shell.
    TerminateGroup {
        group: i32,
    },
    Shutdown,
}

/// One folder item with its `lstat` metadata, as listed by the elevated helper.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SudoDirEntry {
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub link_target: Option<String>,
    pub size: u64,
    pub blocks_bytes: u64,
    pub mtime_sec: i64,
    pub mtime_nsec: u32,
    pub created_sec: i64,
    pub accessed_sec: i64,
    pub changed_sec: i64,
    pub links: u32,
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
    pub bsd_flags: u32,
}

/// Structured response returned by `f9_sudoapp`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SudoResponse {
    Ok,
    Pong { pid: u32, euid: u32 },
    Entries { entries: Vec<SudoDirEntry> },
    Copied { bytes: u64 },
    CrossDevice,
    ShellStarted { pid: u32, hooks: PathBuf },
    ShellExited { code: i32 },
    Error { message: String },
}

/// Reads the effective UID of the connected peer on macOS using `getpeereid(3)`.
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let mut user_id: libc::uid_t = 0;
    let mut group_id: libc::gid_t = 0;
    // SAFETY: `stream.as_raw_fd()` is an open Unix domain socket and out pointers are valid.
    let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &raw mut user_id, &raw mut group_id) };
    if rc == 0 {
        Ok(user_id)
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Writes a length-prefixed JSON frame of at most `limit` bytes over `stream`.
pub fn write_frame<T: Serialize>(
    stream: &mut impl Write,
    value: &T,
    limit: usize,
) -> io::Result<()> {
    let payload = serde_json::to_vec(value)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    if payload.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "IPC frame exceeds its size limit",
        ));
    }
    let len = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "frame length overflow"))?;
    stream.write_all(&len.to_be_bytes())?;
    stream.write_all(&payload)?;
    stream.flush()
}

/// Reads a length-prefixed JSON frame of at most `limit` bytes from `stream`.
pub fn read_frame<T: for<'de> Deserialize<'de>>(
    stream: &mut impl Read,
    limit: usize,
) -> io::Result<T> {
    let mut len_buf = [0_u8; 4];
    stream.read_exact(&mut len_buf)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid IPC frame length: {len}"),
        ));
    }
    let mut payload = vec![0_u8; len];
    stream.read_exact(&mut payload)?;
    serde_json::from_slice(&payload)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}

/// Bytes one [`SudoRequest::CopyChunk`] moves at most.
const COPY_CHUNK_BYTES: u64 = 8 * 1024 * 1024;

fn reply(result: io::Result<SudoResponse>) -> SudoResponse {
    result.unwrap_or_else(|error| SudoResponse::Error {
        message: error.to_string(),
    })
}

fn done(result: io::Result<()>) -> SudoResponse {
    reply(result.map(|()| SudoResponse::Ok))
}

/// Executes a single `SudoRequest` and returns a `SudoResponse`.
/// Returns `true` in the second tuple element when `Shutdown` was requested.
pub fn dispatch_request(req: SudoRequest) -> (SudoResponse, bool) {
    let set_mode = |path: &Path, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode));
    let response = match req {
        SudoRequest::Ping => SudoResponse::Pong {
            pid: std::process::id(),
            // SAFETY: `geteuid()` is always safe and side-effect free.
            euid: unsafe { libc::geteuid() },
        },
        SudoRequest::Mkdir { path, mode } => {
            done(fs::create_dir(&path).and_then(|()| set_mode(&path, mode)))
        }
        SudoRequest::MkdirAll { path, mode } => {
            done(fs::create_dir_all(&path).and_then(|()| set_mode(&path, mode)))
        }
        SudoRequest::Stat { path } => reply(match fs::symlink_metadata(&path) {
            Ok(_) => Ok(SudoResponse::Entries {
                entries: describe(&path).into_iter().collect(),
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(SudoResponse::Entries {
                entries: Vec::new(),
            }),
            Err(error) => Err(error),
        }),
        SudoRequest::CopyChunk { src, part, offset } => {
            reply(copy_chunk(&src, &part, offset).map(|bytes| SudoResponse::Copied { bytes }))
        }
        SudoRequest::CommitFile {
            src,
            part,
            dst,
            replace,
        } => done(commit_file(&src, &part, &dst, replace)),
        SudoRequest::CopyLink { src, dst, replace } => done(copy_link(&src, &dst, replace)),
        SudoRequest::FinishDir { src, dst } => done(f9_platform::copy_metadata(&src, &dst)),
        SudoRequest::MoveRename { src, dst, replace } => match place(&src, &dst, replace) {
            Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
                SudoResponse::CrossDevice
            }
            result => done(result),
        },
        SudoRequest::Rename { src, dst } => done(fs::rename(&src, &dst)),
        SudoRequest::RemoveFile { path } => done(fs::remove_file(&path)),
        SudoRequest::RemoveDir { path } => done(fs::remove_dir(&path)),
        SudoRequest::Chmod { path, mode } => done(set_mode(&path, mode)),
        SudoRequest::SetAttributes { path, edit } => done(
            edit.apply(&path)
                .map_err(|error| io::Error::other(error.to_string())),
        ),
        SudoRequest::CreateSymlink { target, link_path } => {
            done(unix_fs::symlink(&target, &link_path))
        }
        SudoRequest::CreateHardLink { target, link_path } => {
            done(fs::hard_link(&target, &link_path))
        }
        SudoRequest::SecureWipe { path, passes } => done(elevated_secure_wipe(&path, passes)),
        SudoRequest::ListDirectory { path } => reply(
            list_directory(&path)
                .map(|entries| SudoResponse::Entries { entries })
                .map_err(|error| {
                    io::Error::new(error.kind(), format!("list {}: {error}", path.display()))
                }),
        ),
        SudoRequest::SpawnShell(_) => SudoResponse::Error {
            message: "a shell needs its own connection".to_owned(),
        },
        SudoRequest::TerminateGroup { group } => done(terminate_group(group)),
        SudoRequest::Shutdown => return (SudoResponse::Ok, true),
    };
    (response, false)
}

/// Renames `from` onto `to`, refusing to replace unless asked.
fn place(from: &Path, to: &Path, replace: bool) -> io::Result<()> {
    if replace {
        fs::rename(from, to)
    } else {
        f9_platform::rename_exclusive(from, to)
    }
}

fn copy_chunk(src: &Path, part: &Path, offset: u64) -> io::Result<u64> {
    // The source is opened first, so an unreadable one leaves nothing behind.
    let mut source = fs::File::open(src)?;
    io::Seek::seek(&mut source, io::SeekFrom::Start(offset))?;
    let mut options = fs::OpenOptions::new();
    options.append(true);
    if offset == 0 {
        options.create_new(true);
    }
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut target = options.open(part)?;
    let copied = io::copy(&mut source.take(COPY_CHUNK_BYTES), &mut target)?;
    if copied < COPY_CHUNK_BYTES {
        target.sync_all()?;
    }
    Ok(copied)
}

fn commit_file(src: &Path, part: &Path, dst: &Path, replace: bool) -> io::Result<()> {
    // Locking flags would block the rename, so they are set after it.
    let flags = f9_platform::get_bsd_flags(src).unwrap_or(0);
    f9_platform::copy_metadata(src, part)?;
    let _ = f9_platform::set_bsd_flags(part, 0);
    place(part, dst, replace)?;
    if flags != 0 {
        let _ = f9_platform::set_bsd_flags(dst, flags);
    }
    Ok(())
}

fn copy_link(src: &Path, dst: &Path, replace: bool) -> io::Result<()> {
    let target = fs::read_link(src)?;
    let name = dst.file_name().unwrap_or_default().to_string_lossy();
    let short: String = name.chars().take(40).collect();
    let part = dst.with_file_name(format!(".{short}.{}.link", std::process::id()));
    unix_fs::symlink(target, &part)?;
    place(&part, dst, replace).inspect_err(|_| {
        let _ = fs::remove_file(&part);
    })
}

fn describe(path: &Path) -> Option<SudoDirEntry> {
    use std::os::macos::fs::MetadataExt;

    let meta = fs::symlink_metadata(path).ok()?;
    let is_symlink = meta.file_type().is_symlink();
    Some(SudoDirEntry {
        name: path.file_name()?.to_string_lossy().into_owned(),
        is_dir: if is_symlink {
            fs::metadata(path).is_ok_and(|target| target.is_dir())
        } else {
            meta.is_dir()
        },
        is_symlink,
        link_target: is_symlink
            .then(|| fs::read_link(path).ok())
            .flatten()
            .map(|target| target.to_string_lossy().into_owned()),
        size: meta.st_size(),
        blocks_bytes: meta.st_blocks().saturating_mul(512),
        mtime_sec: meta.st_mtime(),
        mtime_nsec: u32::try_from(meta.st_mtime_nsec()).unwrap_or(0),
        created_sec: meta.st_birthtime(),
        accessed_sec: meta.st_atime(),
        changed_sec: meta.st_ctime(),
        links: u32::try_from(meta.st_nlink()).unwrap_or(u32::MAX),
        uid: meta.st_uid(),
        gid: meta.st_gid(),
        mode: meta.st_mode(),
        bsd_flags: meta.st_flags(),
    })
}

fn list_directory(path: &Path) -> io::Result<Vec<SudoDirEntry>> {
    Ok(fs::read_dir(path)?
        .filter_map(|item| describe(&item.ok()?.path()))
        .collect())
}

fn elevated_secure_wipe(path: &Path, passes: u8) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_file() {
        let len = meta.len();
        if len > 0 {
            let mut file = fs::OpenOptions::new().write(true).open(path)?;
            let pass_count = passes.max(1);
            let mut buf = [0_u8; 8192];
            for pass in 0..pass_count {
                let pattern_byte = match pass % 3 {
                    0 => 0x00,
                    1 => 0xFF,
                    _ => 0xAA,
                };
                buf.fill(pattern_byte);
                let mut remaining = len;
                io::Seek::seek(&mut file, io::SeekFrom::Start(0))?;
                while remaining > 0 {
                    let chunk = usize::try_from(remaining.min(buf.len() as u64)).unwrap_or(8192);
                    file.write_all(&buf[..chunk])?;
                    remaining -= chunk as u64;
                }
                file.sync_all()?;
            }
        }
    }
    fs::remove_file(path)
}

fn terminate_group(group: i32) -> io::Result<()> {
    // Groups 0 and 1 would reach the helper itself or every process.
    if group <= 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a process group",
        ));
    }
    // SAFETY: `kill` has no memory preconditions.
    if unsafe { libc::kill(-group, libc::SIGTERM) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The one process a helper takes requests from.
#[derive(Debug, Clone)]
pub struct Client {
    uid: u32,
    process: ProcessId,
    requirement: Option<String>,
}

impl Client {
    /// `process` of user `uid`. A signed helper also requires the application's signature from
    /// its own team.
    #[must_use]
    pub fn new(uid: u32, process: ProcessId) -> Self {
        let requirement = signing_team().map(|team| {
            format!(
                "identifier \"{APP_IDENTIFIER}\" and anchor apple generic \
                 and certificate leaf[subject.OU] = \"{team}\""
            )
        });
        Self {
            uid,
            process,
            requirement,
        }
    }

    fn check_process(&self, stream: &UnixStream) -> Result<Peer, String> {
        let peer = Peer::of(stream).map_err(|error| format!("unauthorized peer: {error}"))?;
        if peer.process() == self.process {
            Ok(peer)
        } else {
            Err(format!("unauthorized peer process {}", peer.process().pid))
        }
    }

    fn admit(&self, stream: &UnixStream) -> Result<(), String> {
        let uid = peer_uid(stream).map_err(|error| format!("unauthorized peer: {error}"))?;
        if uid != self.uid {
            return Err(format!("unauthorized peer uid {uid}"));
        }
        let peer = self.check_process(stream)?;
        match &self.requirement {
            Some(requirement) => peer
                .satisfies(requirement)
                .map_err(|error| format!("unauthorized peer signature: {error}")),
            None => Ok(()),
        }
    }
}

/// What the connections of one helper share.
#[derive(Debug, Default)]
struct Server {
    stop: AtomicBool,
    in_flight: AtomicUsize,
    last_activity: Mutex<Option<Instant>>,
    shells: Mutex<Vec<u32>>,
}

impl Server {
    fn touch(&self) {
        *self
            .last_activity
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }

    fn idle(&self) -> Duration {
        self.last_activity
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .map_or(Duration::ZERO, |last| last.elapsed())
    }

    fn shells(&self) -> std::sync::MutexGuard<'_, Vec<u32>> {
        self.shells.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn end_shells(&self) {
        let shells = self.shells().clone();
        if shells.is_empty() {
            return;
        }
        for &pid in &shells {
            shell::hang_up(pid);
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline && !self.shells().is_empty() {
            std::thread::sleep(Duration::from_millis(10));
        }
        self.shells().iter().for_each(|&pid| shell::kill_group(pid));
    }
}

/// Counts a request as running until it is dropped.
struct Running<'a>(&'a Server);

impl<'a> Running<'a> {
    fn new(server: &'a Server) -> Self {
        server.in_flight.fetch_add(1, Ordering::SeqCst);
        server.touch();
        Self(server)
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.touch();
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

fn refuse(stream: &mut UnixStream, message: String) -> io::Result<()> {
    write_frame(
        stream,
        &SudoResponse::Error { message },
        MAX_RESPONSE_FRAME_BYTES,
    )
}

/// Serves the requests of an already connected stream from `client`.
/// Returns `Ok(true)` if it asked to shut down, or `Ok(false)` when the stream closes.
pub fn serve_stream(stream: &mut UnixStream, client: &Client) -> io::Result<bool> {
    serve_connection(stream, client, &Server::default())
}

fn serve_connection(stream: &mut UnixStream, client: &Client, server: &Server) -> io::Result<bool> {
    if let Err(message) = client.admit(stream) {
        let _ = refuse(stream, message);
        return Ok(false);
    }
    loop {
        let request = match read_frame::<SudoRequest>(stream, MAX_FRAME_BYTES) {
            Ok(request) => request,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(e) => {
                let _ = refuse(stream, e.to_string());
                return Ok(false);
            }
        };
        // A connection handed to another process changes who is asking.
        if let Err(message) = client.check_process(stream) {
            let _ = refuse(stream, message);
            return Ok(false);
        }
        let running = Running::new(server);
        if let SudoRequest::SpawnShell(request) = &request {
            match Shell::start(request, client.uid) {
                Ok(shell) => {
                    drop(running);
                    serve_shell(stream, shell, server)?;
                    return Ok(false);
                }
                Err(error) => refuse(stream, format!("start the shell: {error}"))?,
            }
            continue;
        }
        let (response, shut_down) = dispatch_request(request);
        write_frame(stream, &response, MAX_RESPONSE_FRAME_BYTES)?;
        if shut_down {
            return Ok(true);
        }
    }
}

/// A waiting shell is not a running request, so it does not hold the helper open.
fn serve_shell(stream: &mut UnixStream, shell: Shell, server: &Server) -> io::Result<()> {
    let pid = shell.pid();
    server.shells().push(pid);
    let started = write_frame(
        stream,
        &SudoResponse::ShellStarted {
            pid,
            hooks: shell.hooks(),
        },
        MAX_RESPONSE_FRAME_BYTES,
    );
    if started.is_err() {
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }
    let code = shell.watch(stream);
    server.shells().retain(|&other| other != pid);
    started?;
    write_frame(
        stream,
        &SudoResponse::ShellExited { code },
        MAX_RESPONSE_FRAME_BYTES,
    )
}

/// A queue that becomes readable when process `pid` ends.
fn exit_watch(pid: i32) -> io::Result<OwnedFd> {
    // SAFETY: `kqueue` has no preconditions.
    let queue = unsafe { libc::kqueue() };
    if queue < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `queue` is a new descriptor that nothing else owns.
    let queue = unsafe { OwnedFd::from_raw_fd(queue) };
    let change = libc::kevent {
        ident: usize::try_from(pid).unwrap_or_default(),
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // SAFETY: one valid change is read and no events are asked for.
    let status = unsafe {
        libc::kevent(
            queue.as_raw_fd(),
            &raw const change,
            1,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        )
    };
    if status < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(queue)
    }
}

fn bind_private(socket_path: &Path, owner: u32) -> io::Result<UnixListener> {
    let _ = fs::remove_file(socket_path);
    let listener = UnixListener::bind(socket_path)?;
    let path = CString::new(socket_path.as_os_str().as_bytes())?;
    // The folder belongs to the user, so neither call may follow a link put in the socket's
    // place while running as root.
    // SAFETY: `path` is NUL-terminated.
    let status = unsafe {
        libc::fchmodat(
            libc::AT_FDCWD,
            path.as_ptr(),
            0o600,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `geteuid()` is always safe.
    if unsafe { libc::geteuid() } == 0 {
        // SAFETY: `path` is NUL-terminated; a group of `-1` stays unchanged.
        let _ = unsafe { libc::lchown(path.as_ptr(), owner, libc::gid_t::MAX) };
    }
    Ok(listener)
}

/// Binds a `0600` socket at `socket_path` and serves `client` until it asks to shut down, its
/// process ends, or no request has run for `idle_timeout`. Ends its root shells on the way out.
pub fn serve_socket_with_timeout(
    socket_path: &Path,
    client: Client,
    idle_timeout: Duration,
) -> io::Result<()> {
    let listener = bind_private(socket_path, client.uid)?;
    listener.set_nonblocking(true)?;
    let client_exit = match exit_watch(client.process.pid) {
        Ok(watch) => watch,
        Err(error) => {
            let _ = fs::remove_file(socket_path);
            return Err(error);
        }
    };

    // Connections are served side by side, so that a running job does not stall another request.
    let client = Arc::new(client);
    let server = Arc::new(Server::default());
    server.touch();
    let result = loop {
        if server.stop.load(Ordering::SeqCst) {
            break Ok(());
        }
        if !idle_timeout.is_zero()
            && server.in_flight.load(Ordering::SeqCst) == 0
            && server.idle() >= idle_timeout
        {
            break Ok(());
        }
        let mut polled = [listener.as_raw_fd(), client_exit.as_raw_fd()].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        // SAFETY: `polled` holds two valid `pollfd` structs.
        let ready = unsafe { libc::poll(polled.as_mut_ptr(), 2, 100) };
        if ready < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break Err(err);
        }
        if polled[1].revents != 0 {
            break Ok(());
        }
        if polled[0].revents == 0 {
            continue;
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                stream.set_nonblocking(false)?;
                let (client, server) = (Arc::clone(&client), Arc::clone(&server));
                std::thread::spawn(move || {
                    if matches!(serve_connection(&mut stream, &client, &server), Ok(true)) {
                        server.stop.store(true, Ordering::SeqCst);
                    }
                });
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => break Err(e),
        }
    };
    server.end_shells();
    let _ = fs::remove_file(socket_path);
    result
}

/// Client helper connecting to a running `f9_sudoapp` Unix socket.
#[derive(Debug)]
pub struct SudoClient {
    stream: UnixStream,
}

/// A running root shell and the connection that reports its end.
#[derive(Debug)]
pub struct RootShell {
    pub pid: u32,
    pub hooks: PathBuf,
    stream: UnixStream,
}

impl RootShell {
    /// Blocks until the shell ends and returns its exit status.
    pub fn wait(&mut self) -> io::Result<i32> {
        match read_frame(&mut self.stream, MAX_RESPONSE_FRAME_BYTES)? {
            SudoResponse::ShellExited { code } => Ok(code),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected answer: {other:?}"),
            )),
        }
    }

    /// The same connection; shutting it down hangs the shell up.
    pub fn connection(&self) -> io::Result<UnixStream> {
        self.stream.try_clone()
    }
}

impl SudoClient {
    pub fn connect(socket_path: &Path) -> io::Result<Self> {
        let stream = UnixStream::connect(socket_path)?;
        Ok(Self { stream })
    }

    pub fn from_stream(stream: UnixStream) -> Self {
        Self { stream }
    }

    pub fn send(&mut self, request: &SudoRequest) -> io::Result<SudoResponse> {
        write_frame(&mut self.stream, request, MAX_FRAME_BYTES)?;
        read_frame(&mut self.stream, MAX_RESPONSE_FRAME_BYTES)
    }

    /// Starts a root shell, which keeps this connection.
    pub fn start_shell(mut self, request: ShellRequest) -> io::Result<RootShell> {
        match self.send(&SudoRequest::SpawnShell(request))? {
            SudoResponse::ShellStarted { pid, hooks } => Ok(RootShell {
                pid,
                hooks,
                stream: self.stream,
            }),
            SudoResponse::Error { message } => Err(io::Error::other(message)),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected answer: {other:?}"),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    #[test]
    fn unix_socket_ipc_round_trip_and_uid_check() {
        let tmp = std::env::temp_dir().join(format!("f9-sudo-ipc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).expect("create tmp dir");
        let created_dir = tmp.join("elevated-dir");
        let renamed_dir = tmp.join("elevated-dir-renamed");

        // SAFETY: `geteuid()` is always safe.
        let my_uid = unsafe { libc::geteuid() };
        let (mut server_stream, client_stream) =
            UnixStream::pair().expect("create unix stream pair");
        let me = own_client(my_uid);
        let server = thread::spawn(move || serve_stream(&mut server_stream, &me));

        let mut client = SudoClient::from_stream(client_stream);
        let pong = client.send(&SudoRequest::Ping).expect("ping");
        assert!(matches!(pong, SudoResponse::Pong { euid, .. } if euid == my_uid));

        assert_eq!(
            client
                .send(&SudoRequest::Mkdir {
                    path: created_dir.clone(),
                    mode: 0o750,
                })
                .expect("mkdir"),
            SudoResponse::Ok
        );
        assert!(created_dir.is_dir());

        assert_eq!(
            client
                .send(&SudoRequest::Rename {
                    src: created_dir.clone(),
                    dst: renamed_dir.clone(),
                })
                .expect("rename"),
            SudoResponse::Ok
        );
        assert!(renamed_dir.is_dir());

        assert_eq!(
            client
                .send(&SudoRequest::RemoveDir {
                    path: renamed_dir.clone(),
                })
                .expect("rmdir"),
            SudoResponse::Ok
        );
        assert!(!renamed_dir.exists());

        assert_eq!(
            client.send(&SudoRequest::Shutdown).expect("shutdown"),
            SudoResponse::Ok
        );
        let shutdown = server
            .join()
            .expect("server thread")
            .expect("server exit ok");
        assert!(shutdown);
        let _ = fs::remove_dir_all(&tmp);
    }

    fn own_client(uid: u32) -> Client {
        Client::new(uid, own_process().expect("own audit token"))
    }

    fn rejection(client: Client) -> String {
        let (mut server_stream, client_stream) =
            UnixStream::pair().expect("create unix stream pair");
        let server = thread::spawn(move || serve_stream(&mut server_stream, &client));
        let mut client_stream = client_stream;
        let answer = refusal(&mut client_stream);
        assert!(
            !server
                .join()
                .expect("server thread")
                .expect("server exit ok")
        );
        answer
    }

    fn refusal(stream: &mut UnixStream) -> String {
        match read_frame(stream, MAX_RESPONSE_FRAME_BYTES) {
            Ok(SudoResponse::Error { message }) => message,
            other => panic!("expected a rejection, got {other:?}"),
        }
    }

    #[test]
    fn other_users_and_other_processes_of_the_same_user_are_rejected() {
        // SAFETY: `geteuid()` is always safe.
        let my_uid = unsafe { libc::geteuid() };
        let me = own_process().expect("own audit token");
        let other_user = rejection(Client::new(my_uid.wrapping_add(1), me));
        assert!(other_user.contains("unauthorized peer uid"), "{other_user}");

        let replaced = ProcessId {
            version: me.version.wrapping_add(1),
            ..me
        };
        let replaced = rejection(Client::new(my_uid, replaced));
        assert!(replaced.contains("unauthorized peer process"), "{replaced}");

        let mut owner = std::process::Command::new("/bin/sleep")
            .arg("2")
            .spawn()
            .expect("sleep");
        let owner_id = ProcessId {
            pid: i32::try_from(owner.id()).expect("pid"),
            version: 0,
        };
        let sock = std::env::temp_dir().join(format!("f9-sudo-owner-{}.sock", std::process::id()));
        let serving = sock.clone();
        let server = thread::spawn(move || {
            serve_socket_with_timeout(
                &serving,
                Client::new(my_uid, owner_id),
                Duration::from_secs(8),
            )
        });
        wait_for(&sock);
        assert_eq!(
            fs::symlink_metadata(&sock)
                .expect("socket")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let mut asking = UnixStream::connect(&sock).expect("connect");
        let refused = refusal(&mut asking);
        assert!(refused.contains("unauthorized peer process"), "{refused}");
        let started = Instant::now();
        owner.wait().expect("sleep ends");
        server.join().expect("join").expect("serve ok");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(!sock.exists());
    }

    fn wait_for(sock: &Path) {
        for _ in 0..100 {
            let ready = fs::symlink_metadata(sock)
                .is_ok_and(|socket| socket.permissions().mode() & 0o777 == 0o600);
            if ready {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn elevated_copy_move_remove_all_and_idle_timeout_work() {
        let tmp = std::env::temp_dir().join(format!("f9-sudo-ops-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let src_dir = tmp.join("src_tree");
        fs::create_dir_all(src_dir.join("nested")).expect("mkdir src_tree");
        fs::write(src_dir.join("nested/file.txt"), b"elevated-data").expect("write");
        let copied_dir = tmp.join("copied_tree");
        let moved_dir = tmp.join("moved_tree");

        let my_uid = unsafe { libc::geteuid() };
        let sock = tmp.join("helper.sock");
        let sock_server = sock.clone();
        let me = own_client(my_uid);
        let serving = me.clone();
        let server = thread::spawn(move || {
            serve_socket_with_timeout(&sock_server, serving, Duration::from_secs(5))
        });

        wait_for(&sock);
        let mut client = SudoClient::connect(&sock).expect("connect socket");
        let ask = |client: &mut SudoClient, request| client.send(&request).expect("send");
        let file = src_dir.join("nested/file.txt");
        fs::create_dir_all(moved_dir.join("nested")).expect("mkdir target");
        let target = moved_dir.join("nested/file.txt");
        fs::write(&target, b"old").expect("old target");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).expect("chmod");
        let part = copied_dir.with_extension("part");
        let missing = SudoRequest::CopyChunk {
            src: tmp.join("missing"),
            part: part.clone(),
            offset: 0,
        };
        assert!(matches!(
            ask(&mut client, missing),
            SudoResponse::Error { .. }
        ));
        assert!(!part.exists());
        assert_eq!(fs::read(&target).expect("kept"), b"old");

        let chunk = SudoRequest::CopyChunk {
            src: file.clone(),
            part: part.clone(),
            offset: 0,
        };
        assert_eq!(ask(&mut client, chunk), SudoResponse::Copied { bytes: 13 });
        let commit = |replace| SudoRequest::CommitFile {
            src: file.clone(),
            part: part.clone(),
            dst: target.clone(),
            replace,
        };
        assert!(matches!(
            ask(&mut client, commit(false)),
            SudoResponse::Error { .. }
        ));
        assert_eq!(fs::read(&target).expect("kept"), b"old");
        assert_eq!(ask(&mut client, commit(true)), SudoResponse::Ok);
        assert_eq!(fs::read(&target).expect("replaced"), b"elevated-data");
        assert_eq!(
            fs::metadata(&target).expect("meta").permissions().mode() & 0o777,
            0o640
        );
        let other = SudoClient::connect(&sock).map(|mut other| other.send(&SudoRequest::Ping));
        assert!(matches!(other, Ok(Ok(SudoResponse::Pong { .. }))));
        assert_eq!(
            client
                .send(&SudoRequest::SetAttributes {
                    path: moved_dir.join("nested/file.txt"),
                    edit: AttributeEdit {
                        set_mode: 0o600,
                        clear_mode: 0o7777,
                        ..AttributeEdit::default()
                    },
                })
                .expect("attrs"),
            SudoResponse::Ok
        );
        assert_eq!(
            client.send(&SudoRequest::Shutdown).expect("shutdown"),
            SudoResponse::Ok
        );
        server.join().expect("join").expect("serve ok");
        assert!(!sock.exists());

        let idle_sock = tmp.join("idle.sock");
        let idle_srv = idle_sock.clone();
        let server = thread::spawn(move || {
            serve_socket_with_timeout(&idle_srv, me, Duration::from_millis(300))
        });
        wait_for(&idle_sock);
        let mut open = SudoClient::connect(&idle_sock).expect("connect idle");
        ask(&mut open, SudoRequest::Ping);
        server.join().expect("join").expect("idle ok");
        assert!(!idle_sock.exists());
        let _ = fs::remove_dir_all(&tmp);
    }

    fn open_terminal() -> (fs::File, fs::File, PathBuf) {
        let (mut master, mut slave) = (0, 0);
        let mut name = [0; 128];
        // SAFETY: both descriptors are out pointers and `name` has room for a terminal path.
        let status = unsafe {
            libc::openpty(
                &raw mut master,
                &raw mut slave,
                name.as_mut_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(status, 0, "{}", io::Error::last_os_error());
        // SAFETY: `openpty` returned two new descriptors and a NUL-terminated name.
        unsafe {
            let name = std::ffi::CStr::from_ptr(name.as_ptr());
            (
                fs::File::from_raw_fd(master),
                fs::File::from_raw_fd(slave),
                PathBuf::from(name.to_string_lossy().into_owned()),
            )
        }
    }

    #[test]
    fn a_shell_runs_on_the_client_terminal_and_ends_with_the_helper() {
        // SAFETY: `geteuid()` is always safe.
        let my_uid = unsafe { libc::geteuid() };
        let sock = std::env::temp_dir().join(format!("f9-sudo-shell-{}.sock", std::process::id()));
        let serving = sock.clone();
        let me = own_client(my_uid);
        let server =
            thread::spawn(move || serve_socket_with_timeout(&serving, me, Duration::from_secs(5)));
        wait_for(&sock);

        let terminals: [_; 3] = std::array::from_fn(|_| open_terminal());
        let request = |terminal: usize, script: &str| ShellRequest {
            tty: terminals[terminal].2.clone(),
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            cwd: "/usr".into(),
            env: vec![("F9_WORD".into(), "passed".into())],
            hooks: "# hooks".into(),
        };
        let connect = || SudoClient::connect(&sock).expect("connect");

        let not_a_terminal = ShellRequest {
            tty: "/dev/null".into(),
            ..request(0, "true")
        };
        assert!(connect().start_shell(not_a_terminal).is_err());

        let mut shell = connect()
            .start_shell(request(
                0,
                "printf '%s %s %s' \"$F9_WORD\" \"${HOME:-unset}\" \"$PWD\"; test -t 0 && exit 3",
            ))
            .expect("start shell");
        assert_eq!(fs::read_to_string(&shell.hooks).expect("hooks"), "# hooks");
        assert!(shell.hooks.starts_with(shell::hooks_base(my_uid)));
        assert_eq!(shell::hooks_base(0), Path::new("/private/var/tmp"));
        let mut output = [0_u8; 256];
        let read = (&terminals[0].0).read(&mut output).expect("shell output");
        assert_eq!(&output[..read], b"passed unset /usr");
        assert_eq!(shell.wait().expect("exit status"), 3);
        assert!(!shell.hooks.exists());

        let dropped = connect()
            .start_shell(request(1, "exec sleep 30"))
            .expect("start shell");
        let group = i32::try_from(dropped.pid).expect("pid");
        drop(dropped);
        let mut kept = connect()
            .start_shell(request(2, "exec sleep 30"))
            .expect("start shell");
        assert!(matches!(
            connect().send(&SudoRequest::TerminateGroup { group: 1 }),
            Ok(SudoResponse::Error { .. })
        ));
        connect().send(&SudoRequest::Shutdown).expect("shutdown");
        server.join().expect("join").expect("serve ok");
        assert_eq!(kept.wait().expect("hung up"), 128 + libc::SIGHUP);
        // SAFETY: signal 0 only checks whether the process exists.
        assert_ne!(unsafe { libc::kill(group, 0) }, 0);
    }

    #[test]
    fn dispatch_create_links_and_secure_wipe() {
        let tmp = std::env::temp_dir().join(format!("f9-sudo-links-wipe-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).expect("create tmp");

        let src = tmp.join("source.txt");
        fs::write(&src, "secret-payload").expect("write src");

        let sym = tmp.join("sym.txt");
        assert_eq!(
            dispatch_request(SudoRequest::CreateSymlink {
                target: src.clone(),
                link_path: sym.clone(),
            }),
            (SudoResponse::Ok, false)
        );
        assert!(
            fs::symlink_metadata(&sym)
                .expect("sym meta")
                .file_type()
                .is_symlink()
        );

        let hard = tmp.join("hard.txt");
        assert_eq!(
            dispatch_request(SudoRequest::CreateHardLink {
                target: src.clone(),
                link_path: hard.clone(),
            }),
            (SudoResponse::Ok, false)
        );
        assert_eq!(fs::read(&hard).expect("read hard"), b"secret-payload");

        assert_eq!(
            dispatch_request(SudoRequest::SecureWipe {
                path: hard.clone(),
                passes: 3,
            }),
            (SudoResponse::Ok, false)
        );
        assert!(!hard.exists());
        let _ = fs::remove_dir_all(&tmp);
    }
}
