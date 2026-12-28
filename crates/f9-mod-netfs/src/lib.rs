//! Statically compiled remote and device filesystem panel module (`f9-mod-netfs`).
//!
//! Implements a unified `NetFsBackend` trait across:
//! - `file://` local loopback URLs
//! - SFTP / SCP / SSH Shell (`russh` + `russh-sftp`)
//! - FTP / FTPS (`suppaftp` + `tokio-rustls-ring`)
//! - `WebDAV` / `WebDAVs` (`reqwest` + `rustls`)
//! - Native Android ADB (`adb_client`, zero external `adb` binary)

#![forbid(unsafe_code)]

pub mod adb_backend;
pub mod backend;
pub mod file_backend;
pub mod ftp_backend;
mod host_keys;
mod link;
pub mod sftp_backend;
pub mod ssh_config;
mod ssh_session;
pub mod webdav_backend;

use std::sync::Arc;

use f9_contracts::{ModuleClass, ModuleDescriptor, NetFsProtocol, NetFsSite, PanelResult};

pub use adb_backend::{AdbBackend, parse_adb_ls_la};
pub use backend::{
    KeychainSecretProvider, NetFsBackend, NetFsConsoleLog, NetFsSession, NetFsTarget, RemoteRun,
    join_remote, normalize_remote_path, protocol_scheme, read_keychain_secret,
    register_keychain_provider, store_keychain_secret,
};
pub use file_backend::FileUrlBackend;
pub use ftp_backend::FtpBackend;
pub use host_keys::{
    KnownHostStatus, SshHostKeyChallenge, check_known_host_in, default_known_hosts_path,
    format_host_pattern, is_loopback_host, record_known_host, record_known_host_in,
};
pub use link::Timeouts;
pub use sftp_backend::{SftpBackend, SftpConnectOutcome};
pub use ssh_config::{
    IdentityAgent, SshHostConfig, host_aliases, resolve_ssh_config, user_config_file,
};
pub use ssh_session::{KeyPassphrase, PassphraseRequest};
pub use webdav_backend::WebDavBackend;

/// Interactive connection outcome: connected, or what the user has to answer first.
#[derive(Debug)]
pub enum NetFsConnectOutcome {
    Connected(NetFsSession),
    UnknownHostKey(SshHostKeyChallenge),
    Passphrase(PassphraseRequest),
}

/// Connects a [`NetFsSession`] from a parsed [`NetFsTarget`]. An unknown non-loopback SSH host
/// key and the passphrase of a private key are returned for the user to answer.
pub fn connect_target_interactive(target: &NetFsTarget) -> PanelResult<NetFsConnectOutcome> {
    let target = &target.with_saved_secret();
    let console = Arc::new(NetFsConsoleLog::new());
    let backend: Box<dyn NetFsBackend> = match target.protocol {
        NetFsProtocol::File => Box::new(FileUrlBackend::connect(target, Arc::clone(&console))?),
        NetFsProtocol::Sftp => {
            match SftpBackend::connect_interactive(target, Arc::clone(&console))? {
                SftpConnectOutcome::Connected(sftp) => Box::new(sftp),
                SftpConnectOutcome::UnknownHostKey(challenge) => {
                    return Ok(NetFsConnectOutcome::UnknownHostKey(challenge));
                }
                SftpConnectOutcome::Passphrase(request) => {
                    return Ok(NetFsConnectOutcome::Passphrase(request));
                }
            }
        }
        NetFsProtocol::Ftp | NetFsProtocol::Ftps => {
            Box::new(FtpBackend::connect(target, Arc::clone(&console))?)
        }
        NetFsProtocol::WebDav | NetFsProtocol::WebDavs => {
            Box::new(WebDavBackend::connect(target, Arc::clone(&console))?)
        }
        NetFsProtocol::Adb => Box::new(AdbBackend::connect(target, Arc::clone(&console))?),
    };
    Ok(NetFsConnectOutcome::Connected(NetFsSession::from_backend(
        backend, console,
    )))
}

/// Connects a [`NetFsSession`] from a parsed [`NetFsTarget`].
pub fn connect_target(target: &NetFsTarget) -> PanelResult<NetFsSession> {
    match connect_target_interactive(target)? {
        NetFsConnectOutcome::Connected(session) => Ok(session),
        NetFsConnectOutcome::Passphrase(request) => {
            Err(f9_contracts::PanelError::PermissionDenied(format!(
                "SSH key {} needs its passphrase",
                request.key.display()
            )))
        }
        NetFsConnectOutcome::UnknownHostKey(challenge) => {
            Err(f9_contracts::PanelError::PermissionDenied(format!(
                "SSH host key for {} ({}) requires TOFU confirmation",
                challenge.host_pattern, challenge.fingerprint_sha256
            )))
        }
    }
}

/// Parses a `net:<url>` or protocol URL and opens a live [`NetFsSession`] (interactive TOFU).
pub fn connect_url_interactive(raw_url: &str) -> PanelResult<NetFsConnectOutcome> {
    let target = NetFsTarget::parse_url(raw_url)?;
    connect_target_interactive(&target)
}

/// Parses a `net:<url>` or protocol URL and opens a live [`NetFsSession`].
pub fn connect_url(raw_url: &str) -> PanelResult<NetFsSession> {
    let target = NetFsTarget::parse_url(raw_url)?;
    connect_target(&target)
}

/// Opens a live [`NetFsSession`] from a saved [`NetFsSite`], supporting interactive TOFU.
pub fn connect_site_interactive(site: &NetFsSite) -> PanelResult<NetFsConnectOutcome> {
    let target = NetFsTarget::from_site(site);
    connect_target_interactive(&target)
}

/// Opens a live [`NetFsSession`] from a saved [`NetFsSite`], reading its secret from macOS Keychain.
pub fn connect_site(site: &NetFsSite) -> PanelResult<NetFsSession> {
    let target = NetFsTarget::from_site(site);
    connect_target(&target)
}

#[cfg(test)]
mod mock_tests;

pub const fn descriptor() -> ModuleDescriptor {
    let _ = f9_platform::descriptor();
    ModuleDescriptor {
        id: "netfs",
        class: ModuleClass::Panel,
    }
}
