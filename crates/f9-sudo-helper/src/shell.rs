//! The root shell the helper starts on a terminal the application holds.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// How long a hung up shell gets before it is killed.
const HANG_UP_GRACE: Duration = Duration::from_millis(500);

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A shell to run on `tty`, which the caller opened and keeps the other end of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellRequest {
    pub tty: PathBuf,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// The whole environment of the shell.
    pub env: Vec<(String, String)>,
    /// Script the shell sources later; written where only the helper's user can change it.
    pub hooks: String,
}

pub(crate) struct Shell {
    child: Child,
    hooks_dir: PathBuf,
}

impl Shell {
    /// `owner` is the user the terminal must belong to.
    pub(crate) fn start(request: &ShellRequest, owner: u32) -> io::Result<Self> {
        let terminal = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NOFOLLOW)
            .open(&request.tty)?;
        if !terminal.is_terminal() || terminal.metadata()?.uid() != owner {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "not a terminal of the requesting user",
            ));
        }
        let hooks_dir = write_hooks(&request.hooks)?;
        let mut command = Command::new(&request.program);
        command
            .args(&request.args)
            .env_clear()
            .envs(request.env.iter().map(|(name, value)| (name, value)))
            .current_dir(if request.cwd.is_dir() {
                request.cwd.as_path()
            } else {
                "/".as_ref()
            })
            .stdin(terminal.try_clone()?)
            .stdout(terminal.try_clone()?)
            .stderr(terminal);
        // SAFETY: `take_terminal` only makes async-signal-safe calls.
        unsafe { command.pre_exec(take_terminal) };
        match command.spawn() {
            Ok(child) => Ok(Self { child, hooks_dir }),
            Err(error) => {
                let _ = fs::remove_dir_all(&hooks_dir);
                Err(error)
            }
        }
    }

    pub(crate) fn pid(&self) -> u32 {
        self.child.id()
    }

    pub(crate) fn hooks(&self) -> PathBuf {
        self.hooks_dir.join("integration.sh")
    }

    /// Waits for the shell to end and returns its exit status. A closed `connection` hangs it up.
    pub(crate) fn watch(mut self, connection: &mut UnixStream) -> i32 {
        let code = loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                break exit_code(status);
            }
            if closed(connection) {
                hang_up(self.child.id());
                let deadline = Instant::now() + HANG_UP_GRACE;
                while Instant::now() < deadline && matches!(self.child.try_wait(), Ok(None)) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                let _ = self.child.kill();
                break self.child.wait().map_or(1, exit_code);
            }
        };
        let _ = fs::remove_dir_all(&self.hooks_dir);
        code
    }
}

/// Sends `SIGHUP` to the process group the shell leads.
pub(crate) fn hang_up(pid: u32) {
    signal_group(pid, libc::SIGHUP);
}

pub(crate) fn kill_group(pid: u32) {
    signal_group(pid, libc::SIGKILL);
}

fn signal_group(pid: u32, signal: libc::c_int) {
    if let Ok(group) = libc::pid_t::try_from(pid) {
        // SAFETY: `kill` has no memory preconditions.
        let _ = unsafe { libc::kill(-group, signal) };
    }
}

fn exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
        .unwrap_or(1)
}

/// Waits briefly on `connection`; returns whether the other end is gone.
fn closed(connection: &mut UnixStream) -> bool {
    let mut poll = libc::pollfd {
        fd: connection.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `poll` points to one valid `pollfd`.
    let ready = unsafe { libc::poll(&raw mut poll, 1, 50) };
    ready > 0 && !matches!(connection.read(&mut [0_u8; 64]), Ok(read) if read > 0)
}

/// Where a helper running as `user` can make a folder that nobody else can move away.
pub(crate) fn hooks_base(user: u32) -> PathBuf {
    if user == 0 {
        // Root-owned and sticky. `TMPDIR` is the caller's, who could rename a folder in it.
        PathBuf::from("/private/var/tmp")
    } else {
        std::env::temp_dir()
    }
}

fn write_hooks(script: &str) -> io::Result<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.subsec_nanos());
    // SAFETY: `geteuid()` is always safe.
    let dir = hooks_base(unsafe { libc::geteuid() }).join(format!(
        "f9-root-shell-{}-{}-{nanos}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed),
    ));
    DirBuilder::new().mode(0o700).create(&dir)?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join("integration.sh"))?
        .write_all(script.as_bytes())?;
    Ok(dir)
}

/// Makes the terminal on standard input the controlling one, as a login would.
fn take_terminal() -> io::Result<()> {
    // SAFETY: async-signal-safe calls between `fork` and `exec`.
    unsafe {
        if libc::setsid() < 0 || libc::ioctl(0, libc::c_ulong::from(libc::TIOCSCTTY), 0) < 0 {
            return Err(io::Error::last_os_error());
        }
        // The helper was started in the background, which ignores these.
        for signal in [
            libc::SIGHUP,
            libc::SIGINT,
            libc::SIGQUIT,
            libc::SIGTERM,
            libc::SIGTSTP,
            libc::SIGTTIN,
            libc::SIGTTOU,
            libc::SIGCHLD,
        ] {
            libc::signal(signal, libc::SIG_DFL);
        }
        if libc::geteuid() == 0 && (libc::setgid(0) != 0 || libc::setuid(0) != 0) {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
