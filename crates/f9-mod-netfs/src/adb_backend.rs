//! Pure-Rust native Android ADB backend powered by `adb_client`.
//!
//! Communicates directly over the ADB server TCP protocol (`host:port`, default `127.0.0.1:5037`)
//! without spawning or requiring any external `adb` CLI binary.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::Path;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use adb_client::server::ADBServer;
use adb_client::server_device::ADBServerDevice;
use adb_client::{ADBDeviceExt, RustADBError};
use f9_contracts::{
    CompactString, NetFsProtocol, PanelCapabilities, PanelEntry, PanelError, PanelResult,
    TransferObserver,
};

use crate::backend::{
    NetFsBackend, NetFsConsoleLog, NetFsTarget, ensure_local_parent, map_io_err,
    normalize_remote_path, remote_panel_capabilities,
};
use crate::link::{Connect, Failure, Link, Progress, Timeouts, block_on};

/// How often a waiting request looks whether it moved or was cancelled.
const TICK: Duration = Duration::from_millis(50);

/// The server, which every request opens its own connection to.
struct AdbRoute {
    addr: SocketAddrV4,
    serial: Option<String>,
    timeouts: Timeouts,
}

/// What a running request has moved, and whether it was given up on.
#[derive(Debug, Default)]
struct Moved {
    bytes: AtomicU64,
    abandoned: AtomicBool,
}

/// Counts what passes through a transfer, and ends one that was given up on.
struct Counted<T> {
    inner: T,
    moved: Arc<Moved>,
}

impl<T> Counted<T> {
    fn count(&self, result: std::io::Result<usize>) -> std::io::Result<usize> {
        if self.moved.abandoned.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("transfer abandoned"));
        }
        if let Ok(bytes) = result {
            self.moved.bytes.fetch_add(bytes as u64, Ordering::SeqCst);
        }
        result
    }
}

impl<T: Read> Read for Counted<T> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let result = self.inner.read(buf);
        self.count(result)
    }
}

impl<T: Write> Write for Counted<T> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let result = self.inner.write(buf);
        self.count(result)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn failed(what: &str, error: &RustADBError) -> Failure {
    let text = format!("{what}: {error}");
    match error {
        RustADBError::IOError(_) => Failure::Lost(text),
        _ => Failure::Refused(PanelError::Io(text)),
    }
}

/// Runs `work`, which blocks, and gives up when nothing moves for `limit` or `progress` is
/// cancelled. A thread given up on ends when its server answers or closes.
async fn watched<T: Send + 'static>(
    limit: Duration,
    what: &str,
    moved: &Arc<Moved>,
    progress: Option<&Progress<'_>>,
    work: impl FnOnce() -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    let mut task = pin!(tokio::task::spawn_blocking(work));
    let mut seen = 0;
    let mut since = Instant::now();
    loop {
        let finished = tokio::time::timeout(TICK.min(limit), &mut task).await;
        let bytes = moved.bytes.load(Ordering::SeqCst);
        if let Some(progress) = progress {
            progress.reached(bytes);
        }
        if let Ok(result) = finished {
            return result.map_err(|e| Failure::Lost(format!("{what}: {e}")))?;
        }
        if bytes != seen {
            seen = bytes;
            since = Instant::now();
        }
        let cancelled = progress
            .and_then(Progress::observer)
            .is_some_and(TransferObserver::is_cancelled);
        if cancelled || since.elapsed() >= limit {
            moved.abandoned.store(true, Ordering::SeqCst);
            return Err(if cancelled {
                Failure::Refused(PanelError::Cancelled)
            } else {
                Failure::Lost(format!(
                    "{what} timed out after {} s without an answer",
                    limit.as_secs_f32()
                ))
            });
        }
    }
}

/// The serials of the attached devices.
async fn devices(addr: SocketAddrV4, limit: Duration) -> Result<Vec<String>, Failure> {
    let what = format!("ADB server {addr}");
    watched(limit, &what, &Arc::default(), None, move || {
        ADBServer::new(addr)
            .devices()
            .map(|devices| devices.into_iter().map(|d| d.identifier).collect())
            .map_err(|e| Failure::Lost(format!("ADB server {addr} unreachable: {e}")))
    })
    .await
}

fn open_device(addr: SocketAddrV4, serial: Option<&str>) -> Result<ADBServerDevice, Failure> {
    let mut server = ADBServer::new(addr);
    let missing = |text: String| Failure::Refused(PanelError::NotFound(text));
    match serial {
        Some(serial) => server.get_device_by_name(serial).map_err(|e| match e {
            RustADBError::IOError(e) => Failure::Lost(format!("ADB device '{serial}': {e}")),
            e => missing(format!("ADB device '{serial}': {e}")),
        }),
        None => server.get_device().map_err(|e| match e {
            RustADBError::IOError(e) => Failure::Lost(format!("ADB: {e}")),
            e => missing(format!("No ADB device attached: {e}")),
        }),
    }
}

impl Connect for AdbRoute {
    type Connection = ();

    async fn open(&self) -> PanelResult<()> {
        devices(self.addr, self.timeouts.connect).await?;
        Ok(())
    }

    async fn answers(&self, (): &()) -> bool {
        devices(self.addr, self.timeouts.probe()).await.is_ok()
    }
}

impl AdbRoute {
    /// Runs `command` in the device's shell and returns what it printed.
    async fn shell(&self, what: &str, command: String) -> Result<Vec<u8>, Failure> {
        let (addr, serial) = (self.addr, self.serial.clone());
        let failure = what.to_owned();
        let moved = Arc::new(Moved::default());
        let count = Arc::clone(&moved);
        watched(self.timeouts.request, what, &moved, None, move || {
            let device = open_device(addr, serial.as_deref())?;
            let mut output = Counted {
                inner: Vec::new(),
                moved: count,
            };
            device
                .shell_command(&command, Some(&mut output), None)
                .map_err(|e| failed(&failure, &e))?;
            Ok(output.inner)
        })
        .await
    }
}

/// Native pure-Rust ADB backend via `adb_client::server::ADBServer`.
pub struct AdbBackend {
    link: Link<AdbRoute>,
    home_dir: String,
    console: Arc<NetFsConsoleLog>,
}

impl std::fmt::Debug for AdbBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdbBackend")
            .field("server_addr", &self.link.connector.addr)
            .field("serial", &self.link.connector.serial)
            .field("home_dir", &self.home_dir)
            .finish_non_exhaustive()
    }
}

impl AdbBackend {
    pub fn connect(target: &NetFsTarget, console: Arc<NetFsConsoleLog>) -> PanelResult<Self> {
        let ip = target
            .host
            .parse::<Ipv4Addr>()
            .unwrap_or(Ipv4Addr::LOCALHOST);
        let addr = SocketAddrV4::new(ip, target.effective_port());
        let found = block_on(async { Ok(devices(addr, target.timeouts.connect).await?) })?;

        // `adb://emulator-5554/sdcard` passes serial as host if host is not IP/localhost,
        // or `adb://127.0.0.1:5037/<serial>/...`, or picks the first connected device.
        let serial = if !target.host.eq_ignore_ascii_case("localhost")
            && target.host.parse::<Ipv4Addr>().is_err()
            && !target.host.is_empty()
        {
            Some(target.host.clone())
        } else {
            found.first().cloned()
        };

        let home_dir = if target.remote_path.is_empty() {
            "/".to_owned()
        } else {
            normalize_remote_path("/", &target.remote_path)
        };

        console.push(format!(
            "ADB connected to {addr} (devices: {}, active: {serial:?})",
            found.len(),
        ));

        let route = AdbRoute {
            addr,
            serial,
            timeouts: target.timeouts,
        };
        Ok(Self {
            link: Link::new(route, (), Arc::clone(&console)),
            home_dir,
            console,
        })
    }

    /// Runs a command that changes the device, once.
    fn change(&self, what: &str, command: String) -> PanelResult<()> {
        block_on(self.link.once(async |()| {
            self.link.connector.shell(what, command).await?;
            Ok(())
        }))
    }
}

impl NetFsBackend for AdbBackend {
    fn protocol(&self) -> NetFsProtocol {
        NetFsProtocol::Adb
    }

    fn display_host(&self) -> String {
        let route = &self.link.connector;
        route
            .serial
            .clone()
            .unwrap_or_else(|| route.addr.to_string())
    }

    fn server_key(&self) -> Option<String> {
        Some(format!("adb://{}", self.display_host()))
    }

    fn capabilities(&self) -> PanelCapabilities {
        remote_panel_capabilities(false)
    }

    fn home_dir(&self) -> String {
        self.home_dir.clone()
    }

    fn check_dir(&self, _dir: &str) -> PanelResult<()> {
        Ok(())
    }

    fn list(&self, dir: &str) -> PanelResult<Vec<PanelEntry>> {
        let output = block_on(self.link.repeatable(async |()| {
            let command = format!("ls -la {}", shell_quote_single(dir));
            self.link
                .connector
                .shell(&format!("ADB ls '{dir}'"), command)
                .await
        }))?;
        Ok(parse_adb_ls_la(&String::from_utf8_lossy(&output)))
    }

    fn download_file(
        &self,
        remote_path: &str,
        local_dest: &Path,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        ensure_local_parent(local_dest)?;
        if observer.is_some_and(TransferObserver::is_cancelled) {
            return Err(PanelError::Cancelled);
        }
        self.console.push(format!(
            "ADB PULL {remote_path} -> {}",
            local_dest.display()
        ));
        if let Some(obs) = observer {
            obs.on_file_start(remote_path, &local_dest.display().to_string(), 0);
        }
        let route = &self.link.connector;
        let progress = Progress::new(observer);
        block_on(self.link.repeatable(async |()| {
            let what = format!("ADB pull '{remote_path}'");
            let (addr, serial) = (route.addr, route.serial.clone());
            let (remote, dest) = (remote_path.to_owned(), local_dest.to_path_buf());
            let failure = what.clone();
            let moved = Arc::new(Moved::default());
            let count = Arc::clone(&moved);
            watched(
                route.timeouts.stall,
                &what,
                &moved,
                Some(&progress),
                move || {
                    let device = open_device(addr, serial.as_deref())?;
                    let mut out = Counted {
                        inner: File::create(&dest).map_err(|e| Failure::Refused(map_io_err(e)))?,
                        moved: count,
                    };
                    device
                        .pull(&remote, &mut out)
                        .map_err(|e| failed(&failure, &e))
                },
            )
            .await
        }))?;
        if let Some(obs) = observer {
            obs.on_file_complete(fs::metadata(local_dest).map_or(0, |m| m.len()));
        }
        Ok(())
    }

    fn upload_file(
        &self,
        local_src: &Path,
        remote_path: &str,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        if observer.is_some_and(TransferObserver::is_cancelled) {
            return Err(PanelError::Cancelled);
        }
        let size = fs::metadata(local_src).map_or(0, |m| m.len());
        self.console
            .push(format!("ADB PUSH {} -> {remote_path}", local_src.display()));
        if let Some(obs) = observer {
            obs.on_file_start(&local_src.display().to_string(), remote_path, size);
        }
        let route = &self.link.connector;
        let progress = Progress::new(observer);
        block_on(self.link.once(async |()| {
            let what = format!("ADB push '{remote_path}'");
            let (addr, serial) = (route.addr, route.serial.clone());
            let (src, remote) = (local_src.to_path_buf(), remote_path.to_owned());
            let failure = what.clone();
            let moved = Arc::new(Moved::default());
            let count = Arc::clone(&moved);
            watched(
                route.timeouts.stall,
                &what,
                &moved,
                Some(&progress),
                move || {
                    let device = open_device(addr, serial.as_deref())?;
                    let mut file = Counted {
                        inner: File::open(&src).map_err(|e| Failure::Refused(map_io_err(e)))?,
                        moved: count,
                    };
                    device
                        .push(&mut file, &remote)
                        .map_err(|e| failed(&failure, &e))
                },
            )
            .await
        }))?;
        if let Some(obs) = observer {
            obs.on_file_complete(size);
        }
        Ok(())
    }

    fn mkdir(&self, remote_path: &str) -> PanelResult<()> {
        self.change(
            &format!("ADB mkdir '{remote_path}'"),
            format!("mkdir -p {}", shell_quote_single(remote_path)),
        )
    }

    fn rename(&self, old_path: &str, new_path: &str) -> PanelResult<()> {
        self.change(
            &format!("ADB mv '{old_path}' -> '{new_path}'"),
            format!(
                "mv {} {}",
                shell_quote_single(old_path),
                shell_quote_single(new_path)
            ),
        )
    }

    fn delete(&self, remote_path: &str, is_dir: bool) -> PanelResult<()> {
        let flag = if is_dir { "-rf" } else { "-f" };
        self.change(
            &format!("ADB rm '{remote_path}'"),
            format!("rm {flag} {}", shell_quote_single(remote_path)),
        )
    }

    fn supports_remote_shell(&self) -> bool {
        true
    }

    fn exec_shell(&self, command: &str) -> PanelResult<String> {
        let output = block_on(self.link.once(async |()| {
            // A command may run for any time, so it is not watched.
            let route = &self.link.connector;
            let (addr, serial) = (route.addr, route.serial.clone());
            let command = command.to_owned();
            tokio::task::spawn_blocking(move || {
                let device = open_device(addr, serial.as_deref())?;
                let mut out = Vec::new();
                device
                    .shell_command(&command, Some(&mut out), None)
                    .map_err(|e| failed(&format!("ADB shell '{command}'"), &e))?;
                Ok::<_, Failure>(out)
            })
            .await
            .map_err(|e| Failure::Lost(e.to_string()))?
        }))?;
        Ok(String::from_utf8_lossy(&output).into_owned())
    }
}

fn shell_quote_single(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Parses Toybox/Busybox `ls -la` output from Android devices into [`PanelEntry`] rows.
#[must_use]
pub fn parse_adb_ls_la(output: &str) -> Vec<PanelEntry> {
    let mut entries = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("total ") {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() < 8 {
            continue;
        }
        let perms = parts[0];
        let is_dir = perms.starts_with('d');
        let is_symlink = perms.starts_with('l');
        let size = parts[4].parse::<u64>().unwrap_or(0);
        let owner = parts[2].to_owned();
        let raw_name = parts[7..].join(" ");
        let name = if is_symlink {
            raw_name
                .split_once(" -> ")
                .map_or(raw_name.clone(), |(lhs, _)| lhs.to_owned())
        } else {
            raw_name
        };
        if name == "." || name == ".." || name.is_empty() {
            continue;
        }
        entries.push(PanelEntry {
            name: name.as_str().into(),
            size: if is_dir { 0 } else { size },
            packed_size: 0,
            mtime_sec: 0,
            mtime_nsec: 0,
            mode: if is_dir { 0o755 } else { 0o644 },
            bsd_flags: 0,
            crc32: 0,
            is_dir,
            is_symlink,
            is_hidden: name.starts_with('.'),
            owner: owner.into(),
            description: CompactString::default(),
            ..PanelEntry::default()
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries
}
