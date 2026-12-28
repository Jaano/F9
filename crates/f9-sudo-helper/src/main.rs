//! Standalone elevated-operations helper (`f9_sudoapp`) communicating over Unix socket IPC.

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    let mut socket_path: Option<PathBuf> = None;
    let mut allowed_uid: Option<u32> = None;
    let mut client_pid: Option<i32> = None;
    let mut client_version: Option<u32> = None;
    let mut idle_timeout_secs: u64 = f9_sudo_helper::DEFAULT_IDLE_TIMEOUT_SECS;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" => {
                socket_path = args.next().map(PathBuf::from);
            }
            "--allow-uid" => {
                allowed_uid = args.next().and_then(|v| v.parse::<u32>().ok());
            }
            "--client-pid" => {
                client_pid = args.next().and_then(|v| v.parse::<i32>().ok());
            }
            "--client-version" => {
                client_version = args.next().and_then(|v| v.parse::<u32>().ok());
            }
            "--idle-timeout" => {
                if let Some(secs) = args.next().and_then(|v| v.parse::<u64>().ok()) {
                    idle_timeout_secs = secs;
                }
            }
            _ => {
                eprintln!(
                    "Usage: f9_sudoapp --socket <path> --allow-uid <uid> --client-pid <pid> \
                     --client-version <version> [--idle-timeout <secs>]"
                );
                return ExitCode::from(2);
            }
        }
    }

    let Some(sock) = socket_path else {
        eprintln!("Missing --socket <path>");
        return ExitCode::from(2);
    };
    let Some(uid) = allowed_uid else {
        eprintln!("Missing --allow-uid <uid>");
        return ExitCode::from(2);
    };

    let (Some(pid), Some(version)) = (client_pid, client_version) else {
        eprintln!("Missing --client-pid <pid> or --client-version <version>");
        return ExitCode::from(2);
    };
    let client = f9_sudo_helper::Client::new(uid, f9_sudo_helper::ProcessId { pid, version });

    if let Err(err) = f9_sudo_helper::serve_socket_with_timeout(
        &sock,
        client,
        Duration::from_secs(idle_timeout_secs),
    ) {
        eprintln!("f9_sudoapp error: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
