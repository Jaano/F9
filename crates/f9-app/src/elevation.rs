//! The cached connection to the elevated helper.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use f9_contracts::{PanelError, PanelResult};
use f9_sudo_helper::{SudoClient, SudoRequest, SudoResponse};

use crate::host::Host;

/// How often a working session is pinged.
const PING_INTERVAL: Duration = Duration::from_secs(5);

static SUDO_SOCK_SEQ: AtomicU64 = AtomicU64::new(1);

pub type CustomSudoLauncher = Arc<dyn Fn(&Path, u32, u32) -> bool + Send + Sync>;

/// Manages a cached, expiring Unix-socket connection to a live elevated `f9_sudoapp` helper.
#[derive(Default)]
pub(crate) struct SudoSessionManager {
    socket_path: Option<PathBuf>,
    last_used: Option<Instant>,
    last_ping: Option<Instant>,
    pub custom_launcher: Option<CustomSudoLauncher>,
    /// A helper is being started.
    pub launching: bool,
}

impl std::fmt::Debug for SudoSessionManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SudoSessionManager")
            .field("socket_path", &self.socket_path)
            .field("has_custom_launcher", &self.custom_launcher.is_some())
            .finish_non_exhaustive()
    }
}

impl SudoSessionManager {
    pub(crate) fn is_active(&self) -> bool {
        self.socket_path.is_some()
    }

    pub(crate) fn socket_path(&self) -> Option<&Path> {
        self.socket_path.as_deref()
    }

    /// Whether the session has been idle for its whole lifetime; `0` sets no lifetime.
    pub(crate) fn expired(&self, expiration_secs: u32) -> bool {
        let ttl = Duration::from_secs(u64::from(expiration_secs));
        expiration_secs > 0 && self.last_used.is_some_and(|last| last.elapsed() >= ttl)
    }

    /// How long until the session has to be looked at again: to keep a working one alive, or to
    /// end an idle one.
    pub(crate) fn next_check(&self, expiration_secs: u32, working: bool) -> Option<Duration> {
        if !self.is_active() {
            return None;
        }
        if working {
            return Some(PING_INTERVAL);
        }
        if expiration_secs == 0 {
            return None;
        }
        let ttl = Duration::from_secs(u64::from(expiration_secs));
        Some(ttl.saturating_sub(self.last_used?.elapsed()))
    }

    /// Counts work that sends no requests of its own, so that neither side expires.
    pub(crate) fn keep_alive(&mut self) {
        self.last_used = Some(Instant::now());
        if self
            .last_ping
            .is_some_and(|last| last.elapsed() < PING_INTERVAL)
        {
            return;
        }
        self.last_ping = self.last_used;
        let answered = self.socket_path.as_deref().is_some_and(|socket| {
            SudoClient::connect(socket)
                .and_then(|mut client| client.send(&SudoRequest::Ping))
                .is_ok()
        });
        if !answered {
            self.shutdown();
        }
    }

    /// Returns the running helper's client without asking for a password.
    pub(crate) fn live_client(&mut self, expiration_secs: u32) -> Option<SudoClient> {
        let ttl = Duration::from_secs(u64::from(expiration_secs));
        let (sock, last) = (self.socket_path.as_ref()?, self.last_used?);
        if expiration_secs > 0 && last.elapsed() < ttl {
            if let Ok(mut client) = SudoClient::connect(sock) {
                if matches!(
                    client.send(&SudoRequest::Ping),
                    Ok(SudoResponse::Pong { .. })
                ) {
                    self.last_used = Some(Instant::now());
                    return Some(client);
                }
            }
        }
        self.shutdown();
        None
    }

    /// Work that starts a helper and connects to it. It blocks while the password prompt is
    /// open, so run it off the GUI thread and give its socket to [`Self::adopt`].
    pub(crate) fn launch(
        &self,
        expiration_secs: u32,
        host: Arc<dyn Host>,
    ) -> impl FnOnce() -> PanelResult<(PathBuf, SudoClient)> + Send + use<> {
        let custom_launcher = self.custom_launcher.clone();
        move || {
            // SAFETY: `geteuid()` is always safe.
            let uid = unsafe { libc::geteuid() };
            let seq = SUDO_SOCK_SEQ.fetch_add(1, Ordering::Relaxed);
            let sock_dir = std::env::temp_dir().join(format!("f9-sudo-{uid}"));
            let _ = fs::create_dir_all(&sock_dir);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&sock_dir, fs::Permissions::from_mode(0o700));
            }
            let sock_path = sock_dir.join(format!("f9-sudo-{}-{seq}.sock", std::process::id()));
            let idle_timeout = expiration_secs.max(60);

            let launched = match custom_launcher {
                Some(launcher) => launcher(&sock_path, uid, idle_timeout),
                None => host.launch_elevated_helper(&sock_path, uid, idle_timeout),
            };
            if !launched {
                return Err(PanelError::Cancelled);
            }

            let mut client = SudoClient::connect(&sock_path).map_err(|e| {
                PanelError::PermissionDenied(format!("failed to connect to f9_sudoapp: {e}"))
            })?;
            match client.send(&SudoRequest::Ping) {
                Ok(SudoResponse::Pong { .. }) => Ok((sock_path, client)),
                Ok(SudoResponse::Error { message }) => Err(PanelError::PermissionDenied(message)),
                _ => Err(PanelError::PermissionDenied(
                    "unexpected handshake response from f9_sudoapp".to_owned(),
                )),
            }
        }
    }

    pub(crate) fn adopt(&mut self, socket_path: PathBuf) {
        self.socket_path = Some(socket_path);
        self.last_used = Some(Instant::now());
    }

    pub(crate) fn shutdown(&mut self) {
        if let Some(sock) = self.socket_path.take() {
            if let Ok(mut client) = SudoClient::connect(&sock) {
                let _ = client.send(&SudoRequest::Shutdown);
            }
            let _ = fs::remove_file(&sock);
        }
        self.last_used = None;
    }
}
