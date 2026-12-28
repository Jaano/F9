//! Core `NetFsBackend` trait, URL/site target parsing, Keychain credential hook,
//! console activity log, and `NetFsSession` (`PanelSession` adapter).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use f9_contracts::{
    CopyCapabilities, LinkCapabilities, LinkType, NetFsProtocol, NetFsSite, PanelCapabilities,
    PanelEntry, PanelError, PanelInfo, PanelResult, PanelSession, TransferObserver,
};
use url::Url;

use crate::link::Timeouts;
use crate::ssh_session::KeyPassphrase;

const MAX_CONSOLE_LINES: usize = 512;

/// Host-registered macOS Keychain hook (populated by `f9-ffi` / Swift `F9MacPlatform`).
pub trait KeychainSecretProvider: Send + Sync {
    fn read_secret(&self, account: &str) -> Option<String>;

    fn store_secret(&self, account: &str, secret: &str);
}

static KEYCHAIN_PROVIDER: RwLock<Option<Arc<dyn KeychainSecretProvider>>> = RwLock::new(None);

/// Registers the host Keychain secret provider for saved `NetFS` site credentials.
pub fn register_keychain_provider(provider: Arc<dyn KeychainSecretProvider>) {
    if let Ok(mut slot) = KEYCHAIN_PROVIDER.write() {
        *slot = Some(provider);
    }
}

/// Reads a saved `NetFS` secret from the registered Keychain provider, if available.
#[must_use]
pub fn read_keychain_secret(account: &str) -> Option<String> {
    KEYCHAIN_PROVIDER
        .read()
        .ok()
        .and_then(|guard| guard.as_ref().and_then(|p| p.read_secret(account)))
}

/// Saves a secret through the registered Keychain provider, if there is one.
pub fn store_keychain_secret(account: &str, secret: &str) {
    let provider = KEYCHAIN_PROVIDER
        .read()
        .ok()
        .and_then(|guard| guard.clone());
    if let Some(provider) = provider {
        provider.store_secret(account, secret);
    }
}

/// Thread-safe protocol activity log streamed by `NetFS` backends for console/status diagnostics.
#[derive(Debug, Default)]
pub struct NetFsConsoleLog {
    lines: Mutex<VecDeque<String>>,
}

impl NetFsConsoleLog {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&self, line: impl Into<String>) {
        if let Ok(mut guard) = self.lines.lock() {
            if guard.len() >= MAX_CONSOLE_LINES {
                let _ = guard.pop_front();
            }
            guard.push_back(line.into());
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> Vec<String> {
        self.lines
            .lock()
            .map(|guard| guard.iter().cloned().collect())
            .unwrap_or_default()
    }
}

/// Parsed connection target for any supported `NetFs` protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetFsTarget {
    pub protocol: NetFsProtocol,
    pub host: String,
    pub port: Option<u16>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub remote_path: String,
    pub keychain_account: Option<String>,
    /// What the user answered when asked for the passphrases of private keys.
    pub passphrases: Vec<KeyPassphrase>,
    pub timeouts: Timeouts,
}

impl NetFsTarget {
    /// Parses a `net:<url>` or protocol URL (`sftp://`, `scp://`, `ftp://`, `ftps://`,
    /// `dav://`, `davs://`, `webdav://`, `webdavs://`, `adb://`, `file://`).
    pub fn parse_url(raw: &str) -> PanelResult<Self> {
        let trimmed = raw.trim();
        let stripped = if trimmed.len() >= 4 && trimmed[..4].eq_ignore_ascii_case("net:") {
            trimmed[4..].trim()
        } else {
            trimmed
        };
        let parsed = Url::parse(stripped)
            .map_err(|e| PanelError::Io(format!("invalid NetFS URL '{stripped}': {e}")))?;

        let protocol = match parsed.scheme().to_ascii_lowercase().as_str() {
            "sftp" | "scp" | "ssh" => NetFsProtocol::Sftp,
            "ftp" => NetFsProtocol::Ftp,
            "ftps" => NetFsProtocol::Ftps,
            "dav" | "webdav" | "http" => NetFsProtocol::WebDav,
            "davs" | "webdavs" | "https" => NetFsProtocol::WebDavs,
            "adb" => NetFsProtocol::Adb,
            "file" => NetFsProtocol::File,
            _ => return Err(PanelError::Unsupported("unsupported NetFS URL scheme")),
        };

        let host = parsed.host_str().unwrap_or("localhost").to_owned();
        let port = parsed.port();
        let username = (!parsed.username().is_empty()).then(|| parsed.username().to_owned());
        let password = parsed.password().map(str::to_owned);
        let remote_path = if parsed.path().is_empty() {
            "/".to_owned()
        } else {
            parsed.path().to_owned()
        };

        Ok(Self {
            protocol,
            host,
            port,
            username,
            password,
            remote_path,
            keychain_account: None,
            passphrases: Vec::new(),
            timeouts: Timeouts::default(),
        })
    }

    /// Parses what a user types: a URL, or `[user@]alias[:path]` for one of the SSH host
    /// `aliases`, which opens as SFTP.
    pub fn parse_address(raw: &str, aliases: &[String]) -> PanelResult<Self> {
        let trimmed = raw.trim();
        let is_url = trimmed.contains("://")
            || trimmed
                .get(..4)
                .is_some_and(|start| start.eq_ignore_ascii_case("net:"));
        if is_url {
            return Self::parse_url(trimmed);
        }
        let (username, rest) = match trimmed.split_once('@') {
            Some((user, rest)) => (Some(user.to_owned()), rest),
            None => (None, trimmed),
        };
        let (host, path) = rest.split_once(':').unwrap_or((rest, ""));
        if !aliases.iter().any(|alias| alias == host) {
            return Err(PanelError::Io(format!(
                "'{trimmed}' is not a URL, and '{host}' is not a host of the SSH configuration"
            )));
        }
        Ok(Self {
            protocol: NetFsProtocol::Sftp,
            host: host.to_owned(),
            port: None,
            username: username.filter(|user| !user.is_empty()),
            password: None,
            remote_path: if path.is_empty() {
                "/".to_owned()
            } else {
                normalize_remote_path("/", path)
            },
            keychain_account: None,
            passphrases: Vec::new(),
            timeouts: Timeouts::default(),
        })
    }

    /// Builds a connection target from a saved [`NetFsSite`]. Connecting reads its secret.
    #[must_use]
    pub fn from_site(site: &NetFsSite) -> Self {
        Self {
            protocol: site.protocol,
            host: site.host.clone(),
            port: site.port,
            username: site.username.clone(),
            password: None,
            remote_path: if site.remote_path.is_empty() {
                "/".to_owned()
            } else {
                site.remote_path.clone()
            },
            keychain_account: site.keychain_account.clone(),
            passphrases: Vec::new(),
            timeouts: Timeouts::default(),
        }
    }

    /// The target with its saved secret read from the Keychain. This can wait for the user, so call
    /// it off the main thread.
    #[must_use]
    pub fn with_saved_secret(&self) -> Self {
        let mut target = self.clone();
        if target.password.is_none() {
            target.password = target
                .keychain_account
                .as_deref()
                .and_then(read_keychain_secret);
        }
        target
    }

    #[must_use]
    pub const fn default_port(&self) -> u16 {
        match self.protocol {
            NetFsProtocol::Sftp => 22,
            NetFsProtocol::Ftp => 21,
            NetFsProtocol::Ftps => 990,
            NetFsProtocol::WebDav => 80,
            NetFsProtocol::WebDavs => 443,
            NetFsProtocol::Adb => 5037,
            NetFsProtocol::File => 0,
        }
    }

    #[must_use]
    pub const fn effective_port(&self) -> u16 {
        match self.port {
            Some(p) => p,
            None => self.default_port(),
        }
    }

    /// Canonical server identity without path or secrets for same-server link checks.
    /// An SFTP port left to the SSH configuration is not named.
    #[must_use]
    pub fn server_key(&self) -> String {
        let scheme = protocol_scheme(self.protocol);
        let user = self
            .username
            .as_deref()
            .filter(|user| !user.is_empty())
            .map_or_else(String::new, |user| format!("{user}@"));
        let port = if self.protocol == NetFsProtocol::Sftp && self.port.is_none() {
            String::new()
        } else {
            format!(":{}", self.effective_port())
        };
        format!("{scheme}://{user}{}{port}", self.host)
    }
}

#[must_use]
pub const fn protocol_scheme(proto: NetFsProtocol) -> &'static str {
    match proto {
        NetFsProtocol::Sftp => "sftp",
        NetFsProtocol::Ftp => "ftp",
        NetFsProtocol::Ftps => "ftps",
        NetFsProtocol::WebDav => "webdav",
        NetFsProtocol::WebDavs => "webdavs",
        NetFsProtocol::Adb => "adb",
        NetFsProtocol::File => "file",
    }
}

/// Normalizes a POSIX remote path (`..`, `.`, repeated `/`) into a canonical leading-slash path.
#[must_use]
pub fn normalize_remote_path(base: &str, target: &str) -> String {
    let combined = if target.starts_with('/') {
        target.to_owned()
    } else if base == "/" || base.is_empty() {
        format!("/{target}")
    } else {
        format!("{}/{target}", base.trim_end_matches('/'))
    };
    let mut stack: Vec<&str> = Vec::new();
    for seg in combined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                let _ = stack.pop();
            }
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", stack.join("/"))
    }
}

/// Joins a remote directory and child entry name cleanly.
#[must_use]
pub fn join_remote(dir: &str, name: &str) -> String {
    normalize_remote_path(dir, name)
}

/// Internal backend trait isolating each network/device protocol behind one uniform interface.
pub trait NetFsBackend: Send + Sync {
    fn protocol(&self) -> NetFsProtocol;
    fn display_host(&self) -> String;
    fn server_key(&self) -> Option<String>;
    fn capabilities(&self) -> PanelCapabilities;
    /// The folder the connection starts in.
    fn home_dir(&self) -> String;
    /// Checks that `dir`, an absolute normalized path, is a folder that can be shown.
    fn check_dir(&self, dir: &str) -> PanelResult<()>;
    fn list(&self, dir: &str) -> PanelResult<Vec<PanelEntry>>;
    fn download_file(
        &self,
        remote_path: &str,
        local_dest: &Path,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()>;
    fn upload_file(
        &self,
        local_src: &Path,
        remote_path: &str,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()>;
    fn mkdir(&self, remote_path: &str) -> PanelResult<()>;
    fn rename(&self, old_path: &str, new_path: &str) -> PanelResult<()>;
    fn delete(&self, remote_path: &str, is_dir: bool) -> PanelResult<()>;

    fn create_symlink(&self, _target: &str, _link_path: &str) -> PanelResult<()> {
        Err(PanelError::Unsupported("remote symlink"))
    }

    fn supports_remote_shell(&self) -> bool {
        false
    }

    /// Runs `script` in a new remote shell and returns what it printed.
    fn exec_shell(&self, _script: &str) -> PanelResult<String> {
        Err(PanelError::Unsupported("remote shell"))
    }
}

/// Precedes the folder a remote script ends in.
const DIR_MARK: &str = "\n\u{1e}F9DIR:";

/// What a remote command printed, and the folder its shell was left in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRun {
    pub output: String,
    pub dir: Option<String>,
}

/// Runs `command` in `dir` and reports the final folder even when the command calls `exit`.
fn remote_script(dir: &str, command: &str) -> String {
    let enter = if dir.is_empty() {
        String::new()
    } else {
        format!("cd '{}' || exit 1\n", dir.replace('\'', "'\\''"))
    };
    format!("{enter}trap 'printf \"\\n\\036F9DIR:%s\" \"$PWD\"' EXIT\n{command}")
}

fn split_dir(mut output: String) -> RemoteRun {
    let Some(at) = output.rfind(DIR_MARK) else {
        return RemoteRun { output, dir: None };
    };
    let tail = output.split_off(at);
    let dir = tail[DIR_MARK.len()..].trim_end_matches(['\r', '\n']);
    RemoteRun {
        output,
        dir: (!dir.is_empty()).then(|| dir.to_owned()),
    }
}

/// Default conservative remote copy capabilities (no local APFS `CoW` / BSD flags / xattrs).
#[must_use]
pub const fn remote_copy_capabilities() -> CopyCapabilities {
    CopyCapabilities {
        overwrite_mode: true,
        multiple_targets: true,
        access_mode: false,
        extended_attributes: false,
        write_through: false,
        sparse_files: false,
        copy_on_write: false,
        symlink_mode: false,
        filter: true,
        target_tree: true,
    }
}

/// Default remote panel capabilities with optional symlink support.
#[must_use]
pub const fn remote_panel_capabilities(supports_symlinks: bool) -> PanelCapabilities {
    PanelCapabilities {
        can_copy_out: true,
        can_move_out: true,
        can_copy_in: true,
        can_move_in: true,
        can_rename: true,
        can_delete: true,
        can_make_directory: true,
        custom_delete_confirm: false,
        copy: remote_copy_capabilities(),
        links: LinkCapabilities {
            symlink_relative: supports_symlinks,
            symlink_absolute: supports_symlinks,
            hard_link: false,
            mac_alias: false,
        },
    }
}

/// Uniform `PanelSession` adapter backed by any [`NetFsBackend`] implementation.
#[derive(Clone)]
pub struct NetFsSession {
    backend: Arc<dyn NetFsBackend>,
    console: Arc<NetFsConsoleLog>,
    /// Each clone browses on its own, so a copy can change folder while this one is shown.
    dir: String,
}

impl std::fmt::Debug for NetFsSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetFsSession")
            .field("protocol", &self.backend.protocol())
            .field("host", &self.backend.display_host())
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

impl NetFsSession {
    #[must_use]
    pub fn from_backend(backend: Box<dyn NetFsBackend>, console: Arc<NetFsConsoleLog>) -> Self {
        Self {
            dir: backend.home_dir(),
            backend: Arc::from(backend),
            console,
        }
    }

    /// The connection itself, for jobs that run outside the panel.
    #[must_use]
    pub fn backend(&self) -> Arc<dyn NetFsBackend> {
        Arc::clone(&self.backend)
    }

    #[must_use]
    pub fn protocol(&self) -> NetFsProtocol {
        self.backend.protocol()
    }

    #[must_use]
    pub fn supports_remote_shell(&self) -> bool {
        self.backend.supports_remote_shell()
    }

    #[must_use]
    pub fn console_log(&self) -> Vec<String> {
        self.console.snapshot()
    }

    /// Runs a command in the panel's remote folder (SSH Shell / ADB Shell).
    pub fn exec_shell(&self, command: &str) -> PanelResult<RemoteRun> {
        self.console.push(format!("$ {command}"));
        let script = remote_script(&self.dir, command);
        match self.backend.exec_shell(&script) {
            Ok(out) => Ok(split_dir(out)),
            Err(err) => {
                self.console.push(format!("ERROR: {err}"));
                Err(err)
            }
        }
    }

    fn download_entry_recursive(
        &self,
        remote_dir: &str,
        entry_name: &str,
        local_dest_dir: &Path,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<bool> {
        if observer.is_some_and(TransferObserver::is_cancelled) {
            return Err(PanelError::Cancelled);
        }
        let remote_path = join_remote(remote_dir, entry_name);
        let listing = self.backend.list(remote_dir)?;
        let is_dir = listing
            .iter()
            .find(|e| e.name == entry_name)
            .is_some_and(|e| e.is_dir);

        let local_target = local_dest_dir.join(entry_name);
        if is_dir {
            std::fs::create_dir_all(&local_target).map_err(|e| PanelError::Io(e.to_string()))?;
            for child in self.backend.list(&remote_path)? {
                if child.name == ".." || child.name == "." {
                    continue;
                }
                self.download_entry_recursive(&remote_path, &child.name, &local_target, observer)?;
            }
            Ok(true)
        } else {
            if let Some(parent) = local_target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| PanelError::Io(e.to_string()))?;
            }
            self.backend
                .download_file(&remote_path, &local_target, observer)?;
            Ok(false)
        }
    }

    fn upload_entry_recursive(
        &self,
        local_path: &Path,
        remote_target: &str,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        if observer.is_some_and(TransferObserver::is_cancelled) {
            return Err(PanelError::Cancelled);
        }
        let meta = std::fs::metadata(local_path).map_err(|e| PanelError::Io(e.to_string()))?;
        if meta.is_dir() {
            let _ = self.backend.mkdir(remote_target);
            for child in std::fs::read_dir(local_path)
                .map_err(|e| PanelError::Io(e.to_string()))?
                .flatten()
            {
                let child_name = child.file_name().to_string_lossy().into_owned();
                let child_remote = join_remote(remote_target, &child_name);
                self.upload_entry_recursive(&child.path(), &child_remote, observer)?;
            }
            Ok(())
        } else {
            self.backend
                .upload_file(local_path, remote_target, observer)
        }
    }
}

impl PanelSession for NetFsSession {
    fn info(&self) -> PanelInfo {
        let scheme = protocol_scheme(self.backend.protocol());
        let host = self.backend.display_host();
        let dir = self.dir.clone();
        PanelInfo {
            module_id: "netfs",
            display_name: scheme.to_ascii_uppercase(),
            host_file: None,
            cur_dir: dir.clone(),
            format: scheme.to_ascii_uppercase(),
            panel_title: format!("{scheme}://{host}{dir}"),
            add_dots: true,
            use_filter: true,
            use_sort_groups: true,
            use_highlighting: true,
            real_names: false,
        }
    }

    fn capabilities(&self) -> PanelCapabilities {
        self.backend.capabilities()
    }

    fn list_directory(&self) -> PanelResult<Vec<PanelEntry>> {
        let mut entries = self.backend.list(&self.dir)?;
        if !entries.iter().any(|e| e.name == "..") {
            entries.insert(
                0,
                PanelEntry {
                    name: "..".into(),
                    is_dir: true,
                    ..PanelEntry::default()
                },
            );
        }
        Ok(entries)
    }

    fn set_directory(&mut self, dir: &str) -> PanelResult<()> {
        let next = normalize_remote_path(&self.dir, dir);
        self.console.push(format!("CWD {next}"));
        self.backend.check_dir(&next)?;
        self.dir = next;
        Ok(())
    }

    fn download(
        &self,
        names: &[String],
        dest_dir: &Path,
        move_items: bool,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        std::fs::create_dir_all(dest_dir).map_err(|e| PanelError::Io(e.to_string()))?;
        let cur = self.dir.clone();
        for name in names {
            let is_dir = self.download_entry_recursive(&cur, name, dest_dir, observer)?;
            if move_items {
                let remote_path = join_remote(&cur, name);
                self.backend.delete(&remote_path, is_dir)?;
            }
        }
        Ok(())
    }

    fn upload(
        &self,
        src_dir: &Path,
        names: &[String],
        move_items: bool,
        observer: Option<&dyn TransferObserver>,
    ) -> PanelResult<()> {
        let cur = self.dir.clone();
        for name in names {
            let local_src = src_dir.join(name);
            let remote_target = join_remote(&cur, name);
            self.upload_entry_recursive(&local_src, &remote_target, observer)?;
            if move_items {
                if local_src.is_dir() {
                    let _ = std::fs::remove_dir_all(&local_src);
                } else {
                    let _ = std::fs::remove_file(&local_src);
                }
            }
        }
        Ok(())
    }

    fn rename(&self, old_name: &str, new_name: &str) -> PanelResult<()> {
        let cur = self.dir.clone();
        let old_p = join_remote(&cur, old_name);
        let new_p = join_remote(&cur, new_name);
        self.console.push(format!("RENAME {old_p} -> {new_p}"));
        self.backend.rename(&old_p, &new_p)
    }

    fn delete(&self, names: &[String], observer: Option<&dyn TransferObserver>) -> PanelResult<()> {
        let cur = self.dir.clone();
        let listing = self.backend.list(&cur)?;
        for name in names {
            if observer.is_some_and(TransferObserver::is_cancelled) {
                return Err(PanelError::Cancelled);
            }
            let is_dir = listing
                .iter()
                .find(|e| e.name == *name)
                .is_some_and(|e| e.is_dir);
            let remote_path = join_remote(&cur, name);
            self.console.push(format!("DELETE {remote_path}"));
            self.backend.delete(&remote_path, is_dir)?;
        }
        Ok(())
    }

    fn make_directory(&self, name: &str) -> PanelResult<()> {
        let remote_path = join_remote(&self.dir, name);
        self.console.push(format!("MKDIR {remote_path}"));
        self.backend.mkdir(&remote_path)
    }

    fn create_link(&self, target: &str, link_path: &str, kind: LinkType) -> PanelResult<()> {
        if !matches!(kind, LinkType::SymlinkRelative | LinkType::SymlinkAbsolute) {
            return Err(PanelError::Unsupported(
                "only remote symlinks are supported",
            ));
        }
        let full_link = join_remote(&self.dir, link_path);
        self.console
            .push(format!("SYMLINK {full_link} -> {target}"));
        self.backend.create_symlink(target, &full_link)
    }

    fn location_key(&self) -> String {
        let scheme = protocol_scheme(self.backend.protocol());
        format!("{scheme}://{}{}", self.backend.display_host(), self.dir)
    }

    fn server_key(&self) -> Option<String> {
        self.backend.server_key()
    }
}

/// Helper for converting `io::Error` into `PanelError`.
pub fn map_io_err(err: impl std::fmt::Display) -> PanelError {
    PanelError::Io(err.to_string())
}

/// Ensures local parent directories exist before writing downloaded files.
pub fn ensure_local_parent(path: &Path) -> PanelResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(map_io_err)?;
    }
    Ok(())
}

/// Helper to build a normalized local [`PathBuf`] from a `file://` URL path.
#[must_use]
pub fn file_url_path(remote_path: &str) -> PathBuf {
    PathBuf::from(remote_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_script_quotes_the_folder_and_reports_where_it_ends() {
        let script = remote_script("/srv/my 'dir'", "ls");
        assert!(script.starts_with("cd '/srv/my '\\''dir'\\''' || exit 1\n"));
        assert!(script.ends_with("\nls"));
        assert_eq!(
            split_dir("out\n\u{1e}F9DIR:/tmp\n".to_owned()),
            RemoteRun {
                output: "out".to_owned(),
                dir: Some("/tmp".to_owned()),
            }
        );
        assert_eq!(split_dir("cd: no such folder\n".to_owned()).dir, None);
    }
}
