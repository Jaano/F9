//! SFTP file operations and SSH remote shell commands over `russh` + `russh-sftp`.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use f9_contracts::{
    CompactString, NetFsProtocol, PanelCapabilities, PanelEntry, PanelError, PanelResult,
    TransferObserver,
};
use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::StatusCode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::backend::{
    NetFsBackend, NetFsConsoleLog, NetFsTarget, ensure_local_parent, map_io_err,
    normalize_remote_path, remote_panel_capabilities,
};
use crate::host_keys::SshHostKeyChallenge;
use crate::link::{Connect, Failure, Link, Progress, block_on, step, within};
use crate::ssh_session::{PassphraseRequest, SshRoute, SshSession, Stop};

const IO_CHUNK: usize = 64 * 1024;

/// Outcome of an interactive SFTP connection, which the user may have to answer first.
#[derive(Debug)]
pub enum SftpConnectOutcome {
    Connected(SftpBackend),
    UnknownHostKey(SshHostKeyChallenge),
    Passphrase(PassphraseRequest),
}

/// The SFTP subsystem of one SSH session.
pub(crate) struct SftpConnection {
    session: SshSession,
    sftp: SftpSession,
}

/// Opens the SFTP subsystem over `route`.
async fn open_sftp(route: &SshRoute) -> Result<(SftpConnection, String), Stop> {
    let (session, config) = route.open().await?;
    let limit = route.timeouts.request;
    let channel = within(limit, "SSH session", session.ssh.channel_open_session())
        .await?
        .map_err(|e| PanelError::Io(format!("SSH open session failed: {e}")))?;
    within(
        limit,
        "SFTP request",
        channel.request_subsystem(true, "sftp"),
    )
    .await?
    .map_err(|e| PanelError::Io(format!("SFTP subsystem request failed: {e}")))?;
    let sftp = within(limit, "SFTP start", SftpSession::new(channel.into_stream()))
        .await?
        .map_err(|e| PanelError::Io(format!("SFTP init failed: {e}")))?;
    // Counted for each request and answer, so a long listing is not cut off.
    sftp.set_timeout(limit.as_secs().max(1));
    let endpoint = format!("{}@{}:{}", config.user, config.host_name, config.port);
    Ok((SftpConnection { session, sftp }, endpoint))
}

impl Connect for SshRoute {
    type Connection = SftpConnection;

    async fn open(&self) -> PanelResult<SftpConnection> {
        match open_sftp(self).await {
            Ok((connection, _)) => Ok(connection),
            Err(Stop::Failed(error)) => Err(error),
            Err(Stop::UnknownHostKey(challenge)) => Err(PanelError::PermissionDenied(format!(
                "SSH host key for {} ({}) requires confirmation; connect again",
                challenge.host_pattern, challenge.fingerprint_sha256
            ))),
            Err(Stop::Passphrase(request)) => Err(PanelError::PermissionDenied(format!(
                "SSH key {} needs its passphrase; connect again",
                request.key.display()
            ))),
        }
    }

    async fn answers(&self, connection: &SftpConnection) -> bool {
        if connection.session.ssh.is_closed() {
            return false;
        }
        let probe = within(self.timeouts.probe(), "SFTP", connection.sftp.metadata(".")).await;
        matches!(probe, Ok(Ok(_) | Err(SftpError::Status(_))))
    }
}

/// Whether the server answered `error`, or the connection is gone.
fn failed(what: &str, error: &SftpError) -> Failure {
    let text = format!("{what}: {error}");
    match error {
        SftpError::Status(status)
            if !matches!(
                status.status_code,
                StatusCode::NoConnection | StatusCode::ConnectionLost
            ) =>
        {
            Failure::Refused(PanelError::Io(text))
        }
        _ => Failure::Lost(text),
    }
}

/// A read or write of an open remote file that failed; the server's refusals arrive as errors of
/// no particular kind.
fn broken(connection: &SftpConnection, what: &str, error: &std::io::Error) -> Failure {
    let text = format!("{what}: {error}");
    if connection.session.ssh.is_closed()
        || matches!(
            error.kind(),
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::BrokenPipe
        )
    {
        Failure::Lost(text)
    } else {
        Failure::Refused(PanelError::Io(text))
    }
}

/// Async `russh` + `russh-sftp` backend supporting SFTP file operations and SSH remote shell exec.
pub struct SftpBackend {
    link: Link<SshRoute>,
    host: String,
    server_key: String,
    home_dir: String,
    console: Arc<NetFsConsoleLog>,
}

impl std::fmt::Debug for SftpBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SftpBackend")
            .field("host", &self.host)
            .field("home_dir", &self.home_dir)
            .finish_non_exhaustive()
    }
}

impl SftpBackend {
    /// Connects to an SFTP server, or says what the user has to answer first: an unknown host
    /// key or the passphrase of a private key.
    pub fn connect_interactive(
        target: &NetFsTarget,
        console: Arc<NetFsConsoleLog>,
    ) -> PanelResult<SftpConnectOutcome> {
        Self::connect_with_config(target, console, None)
    }

    /// Like [`Self::connect_interactive`], reading `config_file` in place of the user and
    /// system SSH configuration.
    pub fn connect_with_config(
        target: &NetFsTarget,
        console: Arc<NetFsConsoleLog>,
        config_file: Option<&Path>,
    ) -> PanelResult<SftpConnectOutcome> {
        let route = SshRoute {
            alias: target
                .host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .to_owned(),
            username: target.username.clone(),
            port: target.port,
            password: target.password.clone().unwrap_or_default(),
            passphrases: target.passphrases.clone(),
            config_file: config_file.map(PathBuf::from),
            timeouts: target.timeouts,
            console: Arc::clone(&console),
        };
        let opened = crate::link::runtime()?.block_on(async {
            let (connection, endpoint) = open_sftp(&route).await?;
            let start_dir = if target.remote_path.is_empty() || target.remote_path == "/" {
                within(
                    route.timeouts.request,
                    "SFTP",
                    connection.sftp.canonicalize("."),
                )
                .await?
                .unwrap_or_else(|_| "/".to_owned())
            } else {
                normalize_remote_path("/", &target.remote_path)
            };
            Ok::<_, Stop>((connection, endpoint, start_dir))
        });
        match opened {
            Err(Stop::UnknownHostKey(challenge)) => {
                Ok(SftpConnectOutcome::UnknownHostKey(*challenge))
            }
            Err(Stop::Passphrase(request)) => Ok(SftpConnectOutcome::Passphrase(request)),
            Err(Stop::Failed(error)) => Err(error),
            Ok((connection, endpoint, home_dir)) => {
                console.push(format!("SFTP connected ({home_dir})"));
                Ok(SftpConnectOutcome::Connected(Self {
                    link: Link::new(route, connection, Arc::clone(&console)),
                    host: target.host.clone(),
                    server_key: format!("sftp://{endpoint}"),
                    home_dir,
                    console,
                }))
            }
        }
    }

    pub fn connect(target: &NetFsTarget, console: Arc<NetFsConsoleLog>) -> PanelResult<Self> {
        match Self::connect_interactive(target, console)? {
            SftpConnectOutcome::Connected(backend) => Ok(backend),
            SftpConnectOutcome::UnknownHostKey(challenge) => {
                Err(PanelError::PermissionDenied(format!(
                    "SSH host key for {} ({}) requires TOFU confirmation",
                    challenge.host_pattern, challenge.fingerprint_sha256
                )))
            }
            SftpConnectOutcome::Passphrase(request) => Err(PanelError::PermissionDenied(format!(
                "SSH key {} needs its passphrase",
                request.key.display()
            ))),
        }
    }

    /// Runs a command over an SSH exec channel and streams the transcript into
    /// [`NetFsConsoleLog`]. The command is not repeated when the connection is lost.
    pub fn exec_command(&self, command: &str) -> PanelResult<String> {
        let output = block_on(self.link.once(async |connection| {
            let limit = self.link.connector.timeouts.request;
            let mut channel = within(
                limit,
                "SSH session",
                connection.session.ssh.channel_open_session(),
            )
            .await?
            .map_err(|e| Failure::Lost(format!("SSH exec open failed: {e}")))?;
            within(limit, "SSH command", channel.exec(true, command))
                .await?
                .map_err(|e| Failure::Lost(format!("SSH exec failed: {e}")))?;
            let mut output = Vec::new();
            let mut ended = false;
            // A command may run for any time without printing; keepalives watch the connection.
            while let Some(msg) = channel.wait().await {
                match msg {
                    russh::ChannelMsg::Data { data }
                    | russh::ChannelMsg::ExtendedData { data, .. } => {
                        output.extend_from_slice(&data);
                    }
                    russh::ChannelMsg::Close | russh::ChannelMsg::Eof => {
                        ended = true;
                        break;
                    }
                    _ => {}
                }
            }
            if !ended {
                return Err(Failure::Lost("SSH command was cut off".to_owned()));
            }
            Ok(String::from_utf8_lossy(&output).into_owned())
        }))?;
        for line in output.lines().filter(|line| !line.starts_with('\u{1e}')) {
            self.console.push(format!("  {line}"));
        }
        Ok(output)
    }
}

async fn download(
    connection: &SftpConnection,
    stall: std::time::Duration,
    remote: &str,
    dest: &Path,
    progress: &Progress<'_>,
) -> Result<u64, Failure> {
    let observer = progress.observer();
    let what = format!("SFTP download '{remote}'");
    let mut remote_file = step(stall, observer, &what, connection.sftp.open(remote))
        .await?
        .map_err(|e| failed(&what, &e))?;
    let mut local_file = File::create(dest).map_err(|e| Failure::Refused(map_io_err(e)))?;
    let mut buf = vec![0_u8; IO_CHUNK];
    let mut copied = 0_u64;
    loop {
        let n = step(stall, observer, &what, remote_file.read(&mut buf))
            .await?
            .map_err(|e| broken(connection, &what, &e))?;
        if n == 0 {
            return Ok(copied);
        }
        local_file
            .write_all(&buf[..n])
            .map_err(|e| Failure::Refused(map_io_err(e)))?;
        copied += n as u64;
        progress.reached(copied);
    }
}

async fn upload(
    connection: &SftpConnection,
    stall: std::time::Duration,
    src: &Path,
    remote: &str,
    progress: &Progress<'_>,
) -> Result<u64, Failure> {
    let observer = progress.observer();
    let what = format!("SFTP upload '{remote}'");
    let mut local_file = File::open(src).map_err(|e| Failure::Refused(map_io_err(e)))?;
    let mut remote_file = step(stall, observer, &what, connection.sftp.create(remote))
        .await?
        .map_err(|e| failed(&what, &e))?;
    let mut buf = vec![0_u8; IO_CHUNK];
    let mut copied = 0_u64;
    loop {
        let n = local_file
            .read(&mut buf)
            .map_err(|e| Failure::Refused(map_io_err(e)))?;
        if n == 0 {
            break;
        }
        step(stall, observer, &what, remote_file.write_all(&buf[..n]))
            .await?
            .map_err(|e| broken(connection, &what, &e))?;
        copied += n as u64;
        progress.reached(copied);
    }
    // Closing reports what the server could not store.
    step(stall, observer, &what, remote_file.shutdown())
        .await?
        .map_err(|e| broken(connection, &what, &e))?;
    Ok(copied)
}

impl NetFsBackend for SftpBackend {
    fn protocol(&self) -> NetFsProtocol {
        NetFsProtocol::Sftp
    }

    fn display_host(&self) -> String {
        self.host.clone()
    }

    fn server_key(&self) -> Option<String> {
        Some(self.server_key.clone())
    }

    fn capabilities(&self) -> PanelCapabilities {
        let mut caps = remote_panel_capabilities(true);
        caps.copy.access_mode = true;
        caps
    }

    fn home_dir(&self) -> String {
        self.home_dir.clone()
    }

    fn check_dir(&self, dir: &str) -> PanelResult<()> {
        block_on(self.link.repeatable(async |connection| {
            let meta = connection
                .sftp
                .metadata(dir)
                .await
                .map_err(|e| match failed(dir, &e) {
                    Failure::Refused(_) => {
                        Failure::Refused(PanelError::NotFound(format!("{dir}: {e}")))
                    }
                    lost @ Failure::Lost(_) => lost,
                })?;
            if !meta.is_dir() {
                return Err(PanelError::NotFound(format!("{dir} is not a directory")).into());
            }
            Ok(())
        }))
    }

    fn list(&self, dir: &str) -> PanelResult<Vec<PanelEntry>> {
        let mut entries = block_on(self.link.repeatable(async |connection| {
            let rd = connection
                .sftp
                .read_dir(dir)
                .await
                .map_err(|e| failed(&format!("SFTP read_dir '{dir}'"), &e))?;
            let mut out = Vec::new();
            for entry in rd {
                let name = entry.file_name();
                if name == "." || name == ".." {
                    continue;
                }
                let meta = entry.metadata();
                let is_dir = meta.is_dir();
                let is_symlink = meta.is_symlink();
                out.push(PanelEntry {
                    name: name.as_str().into(),
                    size: if is_dir { 0 } else { meta.size.unwrap_or(0) },
                    packed_size: 0,
                    mtime_sec: i64::from(meta.mtime.unwrap_or(0)),
                    mtime_nsec: 0,
                    mode: meta
                        .permissions
                        .unwrap_or(if is_dir { 0o755 } else { 0o644 }),
                    bsd_flags: 0,
                    crc32: 0,
                    is_dir,
                    is_symlink,
                    is_hidden: name.starts_with('.'),
                    accessed_sec: meta.atime.map(i64::from),
                    group: meta.group.unwrap_or_default().into(),
                    owner: meta.user.unwrap_or_default().into(),
                    description: CompactString::default(),
                    ..PanelEntry::default()
                });
            }
            Ok(out)
        }))?;
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }

    fn download_file(
        &self,
        remote_path: &str,
        local_dest: &Path,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        ensure_local_parent(local_dest)?;
        self.console.push(format!(
            "SFTP GET {remote_path} -> {}",
            local_dest.display()
        ));
        let stall = self.link.connector.timeouts.stall;
        if let Some(obs) = observer {
            let total = block_on(self.link.repeatable(async |connection| {
                match connection.sftp.metadata(remote_path).await {
                    Ok(meta) => Ok(meta.size.unwrap_or(0)),
                    Err(e) => match failed(remote_path, &e) {
                        Failure::Refused(_) => Ok(0),
                        lost @ Failure::Lost(_) => Err(lost),
                    },
                }
            }))?;
            obs.on_file_start(remote_path, &local_dest.display().to_string(), total);
        }
        let progress = Progress::new(observer);
        let copied = block_on(self.link.repeatable(async |connection| {
            download(connection, stall, remote_path, local_dest, &progress).await
        }))?;
        if let Some(obs) = observer {
            obs.on_file_complete(copied);
        }
        Ok(())
    }

    fn upload_file(
        &self,
        local_src: &Path,
        remote_path: &str,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        self.console
            .push(format!("SFTP PUT {} -> {remote_path}", local_src.display()));
        if let Some(obs) = observer {
            let total = fs::metadata(local_src).map_or(0, |m| m.len());
            obs.on_file_start(&local_src.display().to_string(), remote_path, total);
        }
        let stall = self.link.connector.timeouts.stall;
        let progress = Progress::new(observer);
        let copied = block_on(self.link.once(async |connection| {
            upload(connection, stall, local_src, remote_path, &progress).await
        }))?;
        if let Some(obs) = observer {
            obs.on_file_complete(copied);
        }
        Ok(())
    }

    fn mkdir(&self, remote_path: &str) -> PanelResult<()> {
        block_on(self.link.once(async |connection| {
            connection
                .sftp
                .create_dir(remote_path)
                .await
                .map_err(|e| failed(&format!("SFTP mkdir '{remote_path}'"), &e))
        }))
    }

    fn rename(&self, old_path: &str, new_path: &str) -> PanelResult<()> {
        block_on(self.link.once(async |connection| {
            connection
                .sftp
                .rename(old_path, new_path)
                .await
                .map_err(|e| failed(&format!("SFTP rename '{old_path}' -> '{new_path}'"), &e))
        }))
    }

    fn delete(&self, remote_path: &str, is_dir: bool) -> PanelResult<()> {
        block_on(self.link.once(async |connection| {
            if is_dir {
                connection.sftp.remove_dir(remote_path).await
            } else {
                connection.sftp.remove_file(remote_path).await
            }
            .map_err(|e| failed(&format!("SFTP delete '{remote_path}'"), &e))
        }))
    }

    fn create_symlink(&self, target: &str, link_path: &str) -> PanelResult<()> {
        block_on(self.link.once(async |connection| {
            connection
                .sftp
                .symlink(target, link_path)
                .await
                .map_err(|e| failed(&format!("SFTP symlink '{link_path}' -> '{target}'"), &e))
        }))
    }

    fn supports_remote_shell(&self) -> bool {
        true
    }

    fn exec_shell(&self, command: &str) -> PanelResult<String> {
        self.exec_command(command)
    }
}
