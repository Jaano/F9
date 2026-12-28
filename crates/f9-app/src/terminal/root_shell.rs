//! A shell that the elevated helper runs on a terminal F9 holds.

use std::io;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, TryRecvError};
use std::time::Duration;

use f9_mod_terminal::{ElevatedShell, ElevatedShellRequest, ShellProcess};
use f9_sudo_helper::{ShellRequest, SudoClient, SudoRequest, SudoResponse};

/// How long a hung up root shell may take to report its end.
const END_TIMEOUT: Duration = Duration::from_secs(2);

/// A root shell that the helper runs on a terminal F9 holds.
struct RootShell {
    pid: u32,
    socket: PathBuf,
    connection: UnixStream,
    ended: mpsc::Receiver<i32>,
    code: Option<i32>,
}

impl ShellProcess for RootShell {
    fn process_id(&self) -> u32 {
        self.pid
    }

    fn exit_status(&mut self) -> Option<i32> {
        if self.code.is_none() {
            self.code = match self.ended.try_recv() {
                Ok(code) => Some(code),
                Err(TryRecvError::Disconnected) => Some(1),
                Err(TryRecvError::Empty) => None,
            };
        }
        self.code
    }

    fn end(&mut self) {
        if self.exit_status().is_none() {
            // Only this direction, so that the exit status still arrives.
            let _ = self.connection.shutdown(Shutdown::Write);
            self.code = Some(self.ended.recv_timeout(END_TIMEOUT).unwrap_or(1));
        }
    }

    fn terminate_group(&self, group: i32) -> bool {
        SudoClient::connect(&self.socket)
            .and_then(|mut client| client.send(&SudoRequest::TerminateGroup { group }))
            .is_ok_and(|response| response == SudoResponse::Ok)
    }
}

impl Drop for RootShell {
    fn drop(&mut self) {
        let _ = self.connection.shutdown(Shutdown::Both);
    }
}

pub(super) fn start_root_shell(
    socket: &Path,
    request: ElevatedShellRequest,
) -> io::Result<ElevatedShell> {
    let mut env = request.env;
    // SAFETY: `getuid` and `getgid` have no preconditions.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    env.push(("SUDO_UID".to_owned(), uid.to_string()));
    env.push(("SUDO_GID".to_owned(), gid.to_string()));
    let mut shell = SudoClient::connect(socket)?.start_shell(ShellRequest {
        tty: request.tty,
        program: request.program,
        args: request.args,
        cwd: request.cwd,
        env,
        hooks: request.hooks,
    })?;
    let connection = shell.connection()?;
    let (pid, hooks) = (shell.pid, shell.hooks.clone());
    let (report, ended) = mpsc::channel();
    std::thread::Builder::new()
        .name("f9-root-shell".to_owned())
        .spawn(move || {
            let _ = report.send(shell.wait().unwrap_or(1));
        })?;
    Ok(ElevatedShell {
        process: Box::new(RootShell {
            pid,
            socket: socket.to_path_buf(),
            connection,
            ended,
            code: None,
        }),
        hooks,
    })
}
