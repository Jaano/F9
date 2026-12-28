//! Pure-Rust FTP / FTPS backend backed by `suppaftp` + `tokio-rustls-ring`.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use f9_contracts::{
    CompactString, NetFsProtocol, PanelCapabilities, PanelEntry, PanelError, PanelResult,
    TransferObserver,
};
use rustls_platform_verifier::BuilderVerifierExt;
use suppaftp::list::File as FtpListFile;
use suppaftp::tokio::{AsyncRustlsConnector, AsyncRustlsFtpStream};
use suppaftp::tokio_rustls::TlsConnector;
use suppaftp::tokio_rustls::rustls::ClientConfig;
use suppaftp::types::FileType;
use suppaftp::{FtpError, Status};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::AbortHandle;

use crate::backend::{
    NetFsBackend, NetFsConsoleLog, NetFsTarget, ensure_local_parent, map_io_err,
    normalize_remote_path, remote_panel_capabilities,
};
use crate::link::{Connect, Failure, Link, Progress, Timeouts, block_on, step, within};

const IO_CHUNK: usize = 64 * 1024;

/// Everything needed to log in again.
struct FtpRoute {
    host: String,
    port: u16,
    username: String,
    password: String,
    tls: bool,
    timeouts: Timeouts,
}

/// One logged-in control connection, kept alive with `NOOP`.
struct FtpConnection {
    stream: Arc<AsyncMutex<AsyncRustlsFtpStream>>,
    /// The replies no longer match the commands, after a failed transfer.
    broken: Arc<AtomicBool>,
    keepalive: AbortHandle,
}

impl Drop for FtpConnection {
    fn drop(&mut self) {
        self.keepalive.abort();
    }
}

/// Whether the server answered `error`, or the connection is gone.
fn failed(what: &str, error: &FtpError) -> Failure {
    let text = format!("{what}: {error}");
    match error {
        FtpError::UnexpectedResponse(response) if response.status != Status::NotAvailable => {
            Failure::Refused(PanelError::Io(text))
        }
        _ => Failure::Lost(text),
    }
}

impl FtpRoute {
    async fn log_in(&self) -> PanelResult<AsyncRustlsFtpStream> {
        let addr = format!("{}:{}", self.host, self.port);
        let mut ftp = AsyncRustlsFtpStream::connect(&addr)
            .await
            .map_err(|e| PanelError::Io(format!("FTP connect '{addr}': {e}")))?;

        if self.tls {
            #[allow(deprecated)]
            let provider =
                Arc::new(suppaftp::tokio_rustls::rustls::crypto::ring::default_provider());
            let tls_cfg = ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| PanelError::Io(format!("FTPS TLS config failed: {e}")))?
                .with_platform_verifier()
                .map_err(|e| PanelError::Io(format!("FTPS platform verifier failed: {e}")))?
                .with_no_client_auth();
            let connector = AsyncRustlsConnector::from(TlsConnector::from(Arc::new(tls_cfg)));
            ftp = ftp
                .into_secure(connector, &self.host)
                .await
                .map_err(|e| PanelError::Io(format!("FTPS TLS upgrade failed: {e}")))?;
        }

        ftp.login(&self.username, &self.password)
            .await
            .map_err(|e| PanelError::PermissionDenied(format!("FTP login failed: {e}")))?;
        ftp.transfer_type(FileType::Binary)
            .await
            .map_err(|e| PanelError::Io(format!("FTP TYPE I failed: {e}")))?;
        Ok(ftp)
    }
}

impl Connect for FtpRoute {
    type Connection = FtpConnection;

    async fn open(&self) -> PanelResult<FtpConnection> {
        let ftp = within(self.timeouts.connect, "FTP connection", self.log_in()).await??;
        let stream = Arc::new(AsyncMutex::new(ftp));
        let broken = Arc::new(AtomicBool::new(false));
        let weak = Arc::downgrade(&stream);
        let dead = Arc::clone(&broken);
        let timeouts = self.timeouts;
        let keepalive = tokio::spawn(async move {
            loop {
                tokio::time::sleep(timeouts.keepalive).await;
                let Some(stream) = weak.upgrade() else {
                    break;
                };
                // A busy connection is alive.
                let Ok(mut ftp) = stream.try_lock() else {
                    continue;
                };
                if !matches!(
                    within(timeouts.probe(), "FTP NOOP", ftp.noop()).await,
                    Ok(Ok(()))
                ) {
                    dead.store(true, Ordering::SeqCst);
                    break;
                }
            }
        })
        .abort_handle();
        Ok(FtpConnection {
            stream,
            broken,
            keepalive,
        })
    }

    async fn answers(&self, connection: &FtpConnection) -> bool {
        let Ok(mut ftp) = connection.stream.try_lock() else {
            return true;
        };
        matches!(
            within(self.timeouts.probe(), "FTP NOOP", ftp.noop()).await,
            Ok(Ok(()))
        )
    }

    fn usable(&self, connection: &FtpConnection) -> bool {
        !connection.broken.load(Ordering::SeqCst)
    }
}

/// Async FTP / FTPS backend with pure-Rust `rustls` (`ring`) TLS support.
pub struct FtpBackend {
    link: Link<FtpRoute>,
    protocol: NetFsProtocol,
    host: String,
    server_key: String,
    home_dir: String,
    console: Arc<NetFsConsoleLog>,
}

impl std::fmt::Debug for FtpBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FtpBackend")
            .field("protocol", &self.protocol)
            .field("host", &self.host)
            .field("home_dir", &self.home_dir)
            .finish_non_exhaustive()
    }
}

impl FtpBackend {
    pub fn connect(target: &NetFsTarget, console: Arc<NetFsConsoleLog>) -> PanelResult<Self> {
        let route = FtpRoute {
            host: target.host.clone(),
            port: target.effective_port(),
            username: target
                .username
                .clone()
                .unwrap_or_else(|| "anonymous".to_owned()),
            password: target
                .password
                .clone()
                .unwrap_or_else(|| "f9@localhost".to_owned()),
            tls: target.protocol == NetFsProtocol::Ftps,
            timeouts: target.timeouts,
        };
        console.push(format!(
            "{} connecting to {}@{}:{}",
            if route.tls { "FTPS" } else { "FTP" },
            route.username,
            route.host,
            route.port
        ));

        let (connection, resolved_dir) = block_on(async {
            let connection = route.open().await?;
            let limit = route.timeouts.request;
            let start = {
                let mut ftp = connection.stream.lock().await;
                if !target.remote_path.is_empty() && target.remote_path != "/" {
                    let _ = within(limit, "FTP CWD", ftp.cwd(&target.remote_path)).await?;
                    normalize_remote_path("/", &target.remote_path)
                } else {
                    within(limit, "FTP PWD", ftp.pwd())
                        .await?
                        .unwrap_or_else(|_| "/".to_owned())
                }
            };
            Ok((connection, start))
        })?;

        console.push(format!("FTP connected ({resolved_dir})"));
        Ok(Self {
            link: Link::new(route, connection, Arc::clone(&console)),
            protocol: target.protocol,
            host: target.host.clone(),
            server_key: target.server_key(),
            home_dir: resolved_dir,
            console,
        })
    }

    fn timeouts(&self) -> Timeouts {
        self.link.connector.timeouts
    }
}

async fn list_lines(
    connection: &FtpConnection,
    timeouts: Timeouts,
    dir: &str,
) -> Result<Vec<u8>, Failure> {
    let what = format!("FTP LIST '{dir}'");
    let mut ftp = connection.stream.lock().await;
    let (_, mut data) = within(
        timeouts.request,
        &what,
        ftp.custom_data_command(
            format!("LIST {dir}"),
            &[Status::AboutToSend, Status::AlreadyOpen],
        ),
    )
    .await?
    .map_err(|e| failed(&what, &e))?;
    let received = async {
        let mut listing = Vec::new();
        let mut buf = vec![0_u8; IO_CHUNK];
        loop {
            let n = step(timeouts.stall, None, &what, data.read(&mut buf))
                .await?
                .map_err(|e| Failure::Lost(format!("{what}: {e}")))?;
            if n == 0 {
                return Ok::<_, Failure>(listing);
            }
            listing.extend_from_slice(&buf[..n]);
        }
    }
    .await;
    if received.is_err() {
        connection.broken.store(true, Ordering::SeqCst);
    }
    let listing = received?;
    within(timeouts.request, &what, data.finish())
        .await?
        .map_err(|e| failed(&what, &e))?;
    Ok(listing)
}

async fn download(
    connection: &FtpConnection,
    timeouts: Timeouts,
    remote: &str,
    dest: &Path,
    progress: &Progress<'_>,
) -> Result<u64, Failure> {
    let observer = progress.observer();
    let what = format!("FTP RETR '{remote}'");
    let mut ftp = connection.stream.lock().await;
    let mut data = within(timeouts.request, &what, ftp.retr_as_stream(remote))
        .await?
        .map_err(|e| failed(&what, &e))?;
    let mut out_file = File::create(dest).map_err(|e| Failure::Refused(map_io_err(e)))?;
    let mut buf = vec![0_u8; IO_CHUNK];
    let mut copied = 0_u64;
    let received = loop {
        match step(timeouts.stall, observer, &what, data.read(&mut buf)).await {
            Ok(Ok(0)) => break Ok(()),
            Ok(Ok(n)) => {
                if let Err(e) = out_file.write_all(&buf[..n]) {
                    break Err(Failure::Refused(map_io_err(e)));
                }
                copied += n as u64;
                progress.reached(copied);
            }
            Ok(Err(e)) => break Err(Failure::Lost(format!("{what}: {e}"))),
            Err(failure) => break Err(failure),
        }
    };
    if received.is_err() {
        connection.broken.store(true, Ordering::SeqCst);
    }
    received?;
    within(timeouts.request, &what, data.finish())
        .await?
        .map_err(|e| failed(&what, &e))?;
    Ok(copied)
}

async fn upload(
    connection: &FtpConnection,
    timeouts: Timeouts,
    src: &Path,
    remote: &str,
    progress: &Progress<'_>,
) -> Result<u64, Failure> {
    let observer = progress.observer();
    let what = format!("FTP STOR '{remote}'");
    let mut local_file = File::open(src).map_err(|e| Failure::Refused(map_io_err(e)))?;
    let mut ftp = connection.stream.lock().await;
    let mut data = within(timeouts.request, &what, ftp.put_with_stream(remote))
        .await?
        .map_err(|e| failed(&what, &e))?;
    let mut buf = vec![0_u8; IO_CHUNK];
    let mut copied = 0_u64;
    let sent = loop {
        let n = match local_file.read(&mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => n,
            Err(e) => break Err(Failure::Refused(map_io_err(e))),
        };
        match step(timeouts.stall, observer, &what, data.write_all(&buf[..n])).await {
            Ok(Ok(())) => {
                copied += n as u64;
                progress.reached(copied);
            }
            Ok(Err(e)) => break Err(Failure::Lost(format!("{what}: {e}"))),
            Err(failure) => break Err(failure),
        }
    };
    if sent.is_err() {
        connection.broken.store(true, Ordering::SeqCst);
    }
    // The server's reason for stopping is in its reply.
    let reply = within(timeouts.stall, &what, async {
        let _ = data.flush().await;
        data.finish().await
    })
    .await;
    match (sent, reply) {
        (Ok(()), Ok(Ok(()))) => Ok(copied),
        (Err(Failure::Lost(why)), Ok(Err(reply))) => match failed(&what, &reply) {
            refused @ Failure::Refused(_) => Err(refused),
            Failure::Lost(_) => Err(Failure::Lost(why)),
        },
        (Err(failure), _) | (Ok(()), Err(failure)) => Err(failure),
        (Ok(()), Ok(Err(reply))) => Err(failed(&what, &reply)),
    }
}

impl NetFsBackend for FtpBackend {
    fn protocol(&self) -> NetFsProtocol {
        self.protocol
    }

    fn display_host(&self) -> String {
        self.host.clone()
    }

    fn server_key(&self) -> Option<String> {
        Some(self.server_key.clone())
    }

    fn capabilities(&self) -> PanelCapabilities {
        remote_panel_capabilities(false)
    }

    fn home_dir(&self) -> String {
        self.home_dir.clone()
    }

    fn check_dir(&self, dir: &str) -> PanelResult<()> {
        let limit = self.timeouts().request;
        block_on(self.link.repeatable(async |connection| {
            let mut ftp = connection.stream.lock().await;
            within(limit, "FTP CWD", ftp.cwd(dir))
                .await?
                .map_err(|e| match failed(dir, &e) {
                    Failure::Refused(_) => {
                        Failure::Refused(PanelError::NotFound(format!("FTP CWD '{dir}': {e}")))
                    }
                    lost @ Failure::Lost(_) => lost,
                })
        }))
    }

    fn list(&self, dir: &str) -> PanelResult<Vec<PanelEntry>> {
        let timeouts = self.timeouts();
        let listing = block_on(
            self.link
                .repeatable(async |connection| list_lines(connection, timeouts, dir).await),
        )?;

        let mut entries = Vec::new();
        for line in String::from_utf8_lossy(&listing).lines() {
            if let Ok(parsed) = FtpListFile::from_str(line.trim_end_matches('\r')) {
                let name = parsed.name().to_owned();
                if name == "." || name == ".." {
                    continue;
                }
                let is_dir = parsed.is_directory();
                entries.push(PanelEntry {
                    name: name.as_str().into(),
                    size: if is_dir { 0 } else { parsed.size() as u64 },
                    packed_size: 0,
                    mtime_sec: 0,
                    mtime_nsec: 0,
                    mode: if is_dir { 0o755 } else { 0o644 },
                    bsd_flags: 0,
                    crc32: 0,
                    is_dir,
                    is_symlink: parsed.is_symlink(),
                    is_hidden: name.starts_with('.'),
                    owner: CompactString::default(),
                    description: CompactString::default(),
                    ..PanelEntry::default()
                });
            }
        }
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
            "FTP RETR {remote_path} -> {}",
            local_dest.display()
        ));
        let timeouts = self.timeouts();
        if let Some(obs) = observer {
            let size = block_on(self.link.repeatable(async |connection| {
                let mut ftp = connection.stream.lock().await;
                match within(timeouts.request, "FTP SIZE", ftp.size(remote_path)).await? {
                    Ok(size) => Ok(size as u64),
                    Err(e) => match failed("FTP SIZE", &e) {
                        Failure::Refused(_) => Ok(0),
                        lost @ Failure::Lost(_) => Err(lost),
                    },
                }
            }))?;
            obs.on_file_start(remote_path, &local_dest.display().to_string(), size);
        }
        let progress = Progress::new(observer);
        let copied = block_on(self.link.repeatable(async |connection| {
            download(connection, timeouts, remote_path, local_dest, &progress).await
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
            .push(format!("FTP STOR {} -> {remote_path}", local_src.display()));
        if let Some(obs) = observer {
            let size = fs::metadata(local_src).map_or(0, |m| m.len());
            obs.on_file_start(&local_src.display().to_string(), remote_path, size);
        }
        let timeouts = self.timeouts();
        let progress = Progress::new(observer);
        let copied = block_on(self.link.once(async |connection| {
            upload(connection, timeouts, local_src, remote_path, &progress).await
        }))?;
        if let Some(obs) = observer {
            obs.on_file_complete(copied);
        }
        Ok(())
    }

    fn mkdir(&self, remote_path: &str) -> PanelResult<()> {
        let limit = self.timeouts().request;
        let what = format!("FTP MKD '{remote_path}'");
        block_on(self.link.once(async |connection| {
            let mut ftp = connection.stream.lock().await;
            within(limit, &what, ftp.mkdir(remote_path))
                .await?
                .map_err(|e| failed(&what, &e))
        }))
    }

    fn rename(&self, old_path: &str, new_path: &str) -> PanelResult<()> {
        let limit = self.timeouts().request;
        let what = format!("FTP RNFR/RNTO '{old_path}' -> '{new_path}'");
        block_on(self.link.once(async |connection| {
            let mut ftp = connection.stream.lock().await;
            within(limit, &what, ftp.rename(old_path, new_path))
                .await?
                .map_err(|e| failed(&what, &e))
        }))
    }

    fn delete(&self, remote_path: &str, is_dir: bool) -> PanelResult<()> {
        let limit = self.timeouts().request;
        let what = format!("FTP delete '{remote_path}'");
        block_on(self.link.once(async |connection| {
            let mut ftp = connection.stream.lock().await;
            within(limit, &what, async {
                if is_dir {
                    ftp.rmdir(remote_path).await
                } else {
                    ftp.rm(remote_path).await
                }
            })
            .await?
            .map_err(|e| failed(&what, &e))
        }))
    }
}
