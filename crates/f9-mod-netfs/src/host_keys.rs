//! SSH host keys: what `known_hosts` says about a server's key, and recording a new one.

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use f9_contracts::{PanelError, PanelResult};
use russh::client;
use russh::keys::{Algorithm, HashAlg, PublicKey};

use crate::backend::{NetFsConsoleLog, map_io_err};
use crate::ssh_config::SshHostConfig;

/// Host-key challenge surfaced when connecting to an unknown non-loopback SSH host (TOFU).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshHostKeyChallenge {
    /// Name and port that `known_hosts` is searched for, which differ from the address
    /// connected to when `HostKeyAlias` is set.
    pub host: String,
    pub port: u16,
    pub host_pattern: String,
    pub algorithm: String,
    pub key_base64: String,
    pub fingerprint_sha256: String,
    /// File an accepted key is added to; `~/.ssh/known_hosts` when `None`.
    pub known_hosts: Option<PathBuf>,
}

/// Result of checking a presented server key against `known_hosts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KnownHostStatus {
    Trusted,
    Unknown,
    Mismatch { expected_key: String },
}

/// Returns `true` for loopback hosts allowed without `~/.ssh/known_hosts` prompting.
#[must_use]
pub fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// Returns the default `~/.ssh/known_hosts` path when `$HOME` is set.
#[must_use]
pub fn default_known_hosts_path() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".ssh").join("known_hosts"))
}

/// Formats the canonical OpenSSH `known_hosts` host column (`host` for port 22, `[host]:port` otherwise).
#[must_use]
pub fn format_host_pattern(host: &str, port: u16) -> String {
    if port == 22 {
        host.to_owned()
    } else {
        format!("[{host}]:{port}")
    }
}

/// Keys recorded for `host` and `port`, including hashed entries.
fn recorded_host_keys(files: &[PathBuf], host: &str, port: u16) -> Vec<PublicKey> {
    files
        .iter()
        .filter_map(|file| russh::keys::known_hosts::known_host_keys_path(host, port, file).ok())
        .flatten()
        .map(|(_, key)| key)
        .collect()
}

fn check_known_hosts(files: &[PathBuf], challenge: &SshHostKeyChallenge) -> KnownHostStatus {
    if is_loopback_host(&challenge.host) {
        return KnownHostStatus::Trusted;
    }
    let presented = russh::keys::parse_public_key_base64(&challenge.key_base64).ok();
    let recorded = recorded_host_keys(files, &challenge.host, challenge.port);
    if let Some(presented) = &presented {
        if recorded
            .iter()
            .any(|key| key.key_data() == presented.key_data())
        {
            return KnownHostStatus::Trusted;
        }
    }
    recorded
        .iter()
        .find(|key| key.algorithm().as_str() == challenge.algorithm)
        .and_then(|key| key.to_openssh().ok())
        .map_or(KnownHostStatus::Unknown, |expected_key| {
            KnownHostStatus::Mismatch { expected_key }
        })
}

/// Evaluates a presented host key against a `known_hosts` file without mutating it.
#[must_use]
pub fn check_known_host_in(
    known_hosts_path: &Path,
    challenge: &SshHostKeyChallenge,
) -> KnownHostStatus {
    check_known_hosts(&[known_hosts_path.to_path_buf()], challenge)
}

/// Persists a user-approved SSH host key into `known_hosts_path`. A folder or file it has
/// to create is private to the user; existing permissions are left alone.
pub fn record_known_host_in(
    known_hosts_path: &Path,
    challenge: &SshHostKeyChallenge,
) -> PanelResult<()> {
    if let Some(parent) = known_hosts_path.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent).map_err(map_io_err)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
    }
    let mut options = fs::OpenOptions::new();
    options.create(true).read(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(known_hosts_path).map_err(map_io_err)?;
    let mut last = *b"\n";
    if file.seek(SeekFrom::End(-1)).is_ok() {
        file.read_exact(&mut last).map_err(map_io_err)?;
    }
    let separator = if last == *b"\n" { "" } else { "\n" };
    writeln!(
        file,
        "{separator}{} {} {}",
        challenge.host_pattern, challenge.algorithm, challenge.key_base64
    )
    .map_err(map_io_err)
}

/// Persists a user-approved SSH host key into the file the challenge names.
pub fn record_known_host(challenge: &SshHostKeyChallenge) -> PanelResult<()> {
    let path = challenge
        .known_hosts
        .clone()
        .or_else(default_known_hosts_path)
        .ok_or_else(|| {
            PanelError::Io("HOME is unset; cannot locate ~/.ssh/known_hosts".to_owned())
        })?;
    record_known_host_in(&path, challenge)
}

/// Where the server's key is looked up and recorded.
#[derive(Debug, Clone)]
pub(crate) struct HostKeyTrust {
    host: String,
    port: u16,
    pub(crate) files: Vec<PathBuf>,
    record_to: Option<PathBuf>,
    pub(crate) strict: bool,
}

impl HostKeyTrust {
    pub(crate) fn new(config: &SshHostConfig) -> Self {
        let (host, port) = match &config.host_key_alias {
            Some(alias) => (alias.clone(), 22),
            None => (config.host_name.clone(), config.port),
        };
        Self {
            host,
            port,
            files: config
                .user_known_hosts_files
                .iter()
                .chain(&config.global_known_hosts_files)
                .cloned()
                .collect(),
            record_to: config.user_known_hosts_files.first().cloned(),
            strict: config.strict_host_key_checking,
        }
    }

    pub(crate) fn recorded_algorithms(&self) -> Vec<Algorithm> {
        recorded_host_keys(&self.files, &self.host, self.port)
            .iter()
            .map(PublicKey::algorithm)
            .collect()
    }

    fn challenge(
        &self,
        server_key: &russh::keys::PublicKeyOrCertificate,
    ) -> Option<SshHostKeyChallenge> {
        let (openssh_line, fingerprint_sha256) = match server_key {
            russh::keys::PublicKeyOrCertificate::PublicKey { key, .. } => (
                key.to_openssh().ok()?,
                key.fingerprint(HashAlg::Sha256).to_string(),
            ),
            russh::keys::PublicKeyOrCertificate::Certificate(cert) => (
                cert.to_openssh().ok()?,
                cert.public_key().fingerprint(HashAlg::Sha256).to_string(),
            ),
        };
        let mut parts = openssh_line.split_whitespace();
        let algorithm = parts.next()?.to_owned();
        let key_base64 = parts.next()?.to_owned();
        Some(SshHostKeyChallenge {
            host: self.host.clone(),
            port: self.port,
            host_pattern: format_host_pattern(&self.host, self.port),
            algorithm,
            key_base64,
            fingerprint_sha256,
            known_hosts: self.record_to.clone(),
        })
    }
}

/// What a refused handshake leaves behind about the server's key.
#[derive(Debug, Default)]
pub(crate) struct KeyVerdict {
    /// A key that is not recorded and needs the user's confirmation.
    pub(crate) unknown: Mutex<Option<SshHostKeyChallenge>>,
    pub(crate) mismatch: AtomicBool,
}

#[derive(Debug)]
pub(crate) struct SshClientHandler {
    pub(crate) trust: HostKeyTrust,
    pub(crate) console: Arc<NetFsConsoleLog>,
    pub(crate) verdict: Arc<KeyVerdict>,
}

impl client::Handler for SshClientHandler {
    type Error = russh::Error;

    fn check_server_key(
        &mut self,
        server_public_key: &russh::keys::PublicKeyOrCertificate,
    ) -> impl std::future::Future<Output = Result<bool, Self::Error>> + Send {
        let Some(challenge) = self.trust.challenge(server_public_key) else {
            return std::future::ready(Ok(false));
        };
        match check_known_hosts(&self.trust.files, &challenge) {
            KnownHostStatus::Trusted => std::future::ready(Ok(true)),
            KnownHostStatus::Mismatch { .. } => {
                self.console.push(format!(
                    "SSH WARNING: Host key mismatch for {} ({})",
                    challenge.host_pattern, challenge.fingerprint_sha256
                ));
                self.verdict.mismatch.store(true, Ordering::SeqCst);
                std::future::ready(Ok(false))
            }
            KnownHostStatus::Unknown => {
                self.console.push(format!(
                    "SSH unknown host key for {} ({} {})",
                    challenge.host_pattern, challenge.algorithm, challenge.fingerprint_sha256
                ));
                if let Ok(mut slot) = self.verdict.unknown.lock() {
                    *slot = Some(challenge);
                }
                std::future::ready(Ok(false))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_A: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIAthadjSkMHRvvK5zrEDTSZcsL5jSsuHYopNpsThO/I5";
    const KEY_B: &str = "AAAAC3NzaC1lZDI1NTE5AAAAINe7YSElmWEZLIWHfxcsFbBTAJCSbYuRVgEnb3VLTSBY";
    const ECDSA: &str = "AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBAX9Hn1EvjeOOP+\
        uZcMcdqauL702R1PMIiWcrqFh4SEItkv+Pmg8zQbsaWcPGs/gU+ZYQudqWrIjPfX0mOhqtd0=";

    fn challenge(host: &str, port: u16, algorithm: &str, key: &str) -> SshHostKeyChallenge {
        SshHostKeyChallenge {
            host: host.to_owned(),
            port,
            host_pattern: format_host_pattern(host, port),
            algorithm: algorithm.to_owned(),
            key_base64: key.to_owned(),
            fingerprint_sha256: "SHA256:testfingerprint123".to_owned(),
            known_hosts: None,
        }
    }

    #[test]
    fn known_hosts_tofu_unknown_trusted_mismatch_and_loopback() {
        let base = std::env::temp_dir().join(format!("f9-tofu-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let kh = base.join(".ssh").join("known_hosts");

        // Loopback hosts are trusted without requiring known_hosts entries.
        assert_eq!(
            check_known_host_in(&kh, &challenge("127.0.0.1", 2222, "ssh-ed25519", KEY_A)),
            KnownHostStatus::Trusted
        );

        // Unknown non-loopback host returns Unknown without creating known_hosts.
        let ch = challenge("files.example.com", 2222, "ssh-ed25519", KEY_A);
        assert_eq!(check_known_host_in(&kh, &ch), KnownHostStatus::Unknown);
        assert!(!kh.exists());

        // Recording after explicit user confirmation marks the host Trusted.
        record_known_host_in(&kh, &ch).expect("record known host");
        assert_eq!(check_known_host_in(&kh, &ch), KnownHostStatus::Trusted);

        // A different key of the same type is a mismatch; another type is merely unknown.
        let mitm = challenge("files.example.com", 2222, "ssh-ed25519", KEY_B);
        assert!(matches!(
            check_known_host_in(&kh, &mitm),
            KnownHostStatus::Mismatch { .. }
        ));
        let other = challenge("files.example.com", 2222, "ecdsa-sha2-nistp256", ECDSA);
        assert_eq!(check_known_host_in(&kh, &other), KnownHostStatus::Unknown);

        // Appending starts a new line even when the file does not end with one.
        let text = fs::read_to_string(&kh).expect("read known_hosts");
        fs::write(&kh, text.trim_end()).expect("truncate newline");
        record_known_host_in(&kh, &other).expect("record second type");
        assert_eq!(check_known_host_in(&kh, &ch), KnownHostStatus::Trusted);
        assert_eq!(check_known_host_in(&kh, &other), KnownHostStatus::Trusted);

        // Hashed host names still match.
        let hashed = std::process::Command::new("/usr/bin/ssh-keygen")
            .args(["-q", "-H", "-f"])
            .arg(&kh)
            .output()
            .expect("hash known_hosts");
        assert!(hashed.status.success());
        assert!(!fs::read_to_string(&kh).unwrap().contains("example.com"));
        assert_eq!(check_known_host_in(&kh, &ch), KnownHostStatus::Trusted);

        let _ = fs::remove_dir_all(&base);
    }
}
