//! Opening an SSH session: jump hosts, proxy commands, algorithms and authentication.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use f9_contracts::{PanelError, PanelResult};
use russh::client::{self, Handle};
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::AgentClient;
use russh::keys::{Algorithm, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};

use crate::backend::{NetFsConsoleLog, read_keychain_secret, store_keychain_secret};
use crate::host_keys::{HostKeyTrust, KeyVerdict, SshClientHandler, SshHostKeyChallenge};
use crate::link::{Failure, Timeouts, within};
use crate::ssh_config::{IdentityAgent, SshHostConfig, resolve_ssh_config};

/// How long an authentication may take, which includes the agent asking the user to confirm.
const AUTH_WAIT: Duration = Duration::from_secs(120);

/// The most jump hosts one connection goes through.
const MAX_HOPS: usize = 8;

/// Keychain accounts of saved key passphrases start with this.
const PASSPHRASE_ACCOUNT: &str = "ssh-key:";

/// What the user answered when asked for the passphrase of a private key.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyPassphrase {
    pub key: PathBuf,
    /// Empty to leave the key unused.
    pub passphrase: String,
    /// Whether to keep it in the Keychain once it has opened the key.
    pub save: bool,
}

impl std::fmt::Debug for KeyPassphrase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyPassphrase")
            .field("key", &self.key)
            .field("save", &self.save)
            .finish_non_exhaustive()
    }
}

/// A private key the server would accept, which needs its passphrase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassphraseRequest {
    pub key: PathBuf,
    /// The server that asked for it.
    pub host: String,
    /// The passphrase given before did not open the key.
    pub wrong: bool,
}

/// Why a session was not opened.
#[derive(Debug)]
pub(crate) enum Stop {
    UnknownHostKey(Box<SshHostKeyChallenge>),
    Passphrase(PassphraseRequest),
    Failed(PanelError),
}

impl From<PanelError> for Stop {
    fn from(error: PanelError) -> Self {
        Self::Failed(error)
    }
}

impl From<Failure> for Stop {
    fn from(failure: Failure) -> Self {
        Self::Failed(failure.into())
    }
}

/// An authenticated session with the server, and the sessions it runs through.
pub(crate) struct SshSession {
    pub(crate) ssh: Handle<SshClientHandler>,
    _jumps: Vec<Handle<SshClientHandler>>,
    _proxy: Option<Child>,
}

/// One server on the way, the jump hosts first.
#[derive(Debug, Clone)]
struct Hop {
    alias: String,
    config: SshHostConfig,
}

impl Hop {
    fn endpoint(&self) -> String {
        format!(
            "{}@{}:{}",
            self.config.user, self.config.host_name, self.config.port
        )
    }
}

/// The `[user@]host[:port]` of one `ProxyJump` entry.
fn split_hop(spec: &str) -> (Option<&str>, &str, Option<u16>) {
    let spec = spec.strip_prefix("ssh://").unwrap_or(spec);
    let spec = spec.trim_end_matches('/');
    let (user, rest) = match spec.rsplit_once('@') {
        Some((user, rest)) => (Some(user), rest),
        None => (None, spec),
    };
    if let Some((host, port)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
        return (
            user,
            host,
            port.strip_prefix(':').and_then(|p| p.parse().ok()),
        );
    }
    match rest.split_once(':') {
        // Several colons are an IPv6 address without a port.
        Some((host, port)) if !port.contains(':') => (user, host, port.parse().ok()),
        _ => (user, rest, None),
    }
}

/// Everything needed to open the same session again.
#[derive(Debug, Clone)]
pub(crate) struct SshRoute {
    pub(crate) alias: String,
    pub(crate) username: Option<String>,
    pub(crate) port: Option<u16>,
    pub(crate) password: String,
    pub(crate) passphrases: Vec<KeyPassphrase>,
    pub(crate) config_file: Option<PathBuf>,
    pub(crate) timeouts: Timeouts,
    pub(crate) console: Arc<NetFsConsoleLog>,
}

impl SshRoute {
    fn resolve(
        &self,
        alias: &str,
        user: Option<&str>,
        port: Option<u16>,
    ) -> PanelResult<SshHostConfig> {
        resolve_ssh_config(alias, user, port, self.config_file.as_deref())
    }

    /// The servers on the way to `alias`, itself last.
    fn hops(&self, alias: &str, user: Option<&str>, port: Option<u16>) -> PanelResult<Vec<Hop>> {
        let mut hops = Vec::new();
        self.add_hops(alias, user, port, 0, &mut hops)?;
        Ok(hops)
    }

    fn add_hops(
        &self,
        alias: &str,
        user: Option<&str>,
        port: Option<u16>,
        depth: usize,
        hops: &mut Vec<Hop>,
    ) -> PanelResult<()> {
        if depth > MAX_HOPS || hops.len() > MAX_HOPS {
            return Err(PanelError::Io(format!(
                "SSH ProxyJump of '{alias}' goes through too many hosts"
            )));
        }
        let config = self.resolve(alias, user, port)?;
        for (index, spec) in config.proxy_jump.iter().enumerate() {
            let (user, host, port) = split_hop(spec);
            if index == 0 {
                // The first one is reached however its own configuration says.
                self.add_hops(host, user, port, depth + 1, hops)?;
            } else {
                hops.push(Hop {
                    alias: host.to_owned(),
                    config: self.resolve(host, user, port)?,
                });
            }
        }
        hops.push(Hop {
            alias: alias.to_owned(),
            config,
        });
        Ok(())
    }

    /// Opens the session. `Stop` says what the user has to answer first.
    pub(crate) async fn open(&self) -> Result<(SshSession, SshHostConfig), Stop> {
        let hops = self.hops(&self.alias, self.username.as_deref(), self.port)?;
        let count = hops.len();
        let mut jumps: Vec<Handle<SshClientHandler>> = Vec::new();
        let mut proxy = None;
        let mut last = None;
        for (index, hop) in hops.into_iter().enumerate() {
            let target = index + 1 == count;
            let endpoint = hop.endpoint();
            self.console
                .push(match (target, hop.config.host_name == hop.alias) {
                    (true, true) => format!("SSH connecting to {endpoint}"),
                    (true, false) => {
                        format!("SSH connecting to {endpoint} (configured as {})", hop.alias)
                    }
                    (false, _) => format!("SSH connecting to jump host {endpoint}"),
                });
            let limit = hop.config.connect_timeout.unwrap_or(self.timeouts.connect);
            let mut handle = if let Some(previous) = jumps.last() {
                let channel = within(
                    limit,
                    "SSH forwarding",
                    previous.channel_open_direct_tcpip(
                        hop.config.host_name.clone(),
                        u32::from(hop.config.port),
                        "127.0.0.1",
                        0,
                    ),
                )
                .await?
                .map_err(|e| PanelError::Io(format!("SSH jump to {endpoint} failed: {e}")))?;
                self.handshake(&hop, channel.into_stream(), limit).await?
            } else if let Some(command) = &hop.config.proxy_command {
                let (child, stream) = self.run_proxy(command)?;
                proxy = Some(child);
                self.handshake(&hop, stream, limit).await?
            } else {
                let address = (hop.config.host_name.as_str(), hop.config.port);
                let stream = within(limit, "SSH connection", TcpStream::connect(address))
                    .await?
                    .map_err(|e| PanelError::Io(format!("SSH connect failed: {e}")))?;
                let _ = stream.set_nodelay(true);
                self.handshake(&hop, stream, limit).await?
            };
            self.authenticate(&mut handle, &hop, target).await?;
            if target {
                last = Some((handle, hop.config));
            } else {
                jumps.push(handle);
            }
        }
        let (ssh, config) = last.ok_or_else(|| PanelError::Io("no SSH host".to_owned()))?;
        let session = SshSession {
            ssh,
            _jumps: jumps,
            _proxy: proxy,
        };
        Ok((session, config))
    }

    /// Starts `command` as OpenSSH does; its input and output carry the session.
    fn run_proxy(
        &self,
        command: &str,
    ) -> PanelResult<(Child, impl AsyncRead + AsyncWrite + Unpin + Send + 'static)> {
        let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
        // An app started from Finder lacks the folders package managers install into.
        let path = format!(
            "{}:/opt/homebrew/bin:/usr/local/bin",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned())
        );
        self.console.push(format!("SSH ProxyCommand: {command}"));
        let mut child = Command::new(shell)
            .arg("-c")
            .arg(format!("exec {command}"))
            .env("PATH", path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| PanelError::Io(format!("SSH ProxyCommand failed: {e}")))?;
        let (Some(input), Some(output), Some(errors)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(PanelError::Io("SSH ProxyCommand has no pipes".to_owned()));
        };
        let console = Arc::clone(&self.console);
        tokio::spawn(async move {
            let mut lines = BufReader::new(errors).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                console.push(format!("  {line}"));
            }
        });
        Ok((child, tokio::io::join(output, input)))
    }

    async fn handshake(
        &self,
        hop: &Hop,
        stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
        limit: Duration,
    ) -> Result<Handle<SshClientHandler>, Stop> {
        let config = &hop.config;
        let trust = HostKeyTrust::new(config);
        let strict = trust.strict;
        let client_config = Arc::new(client::Config {
            preferred: preferred_algorithms(config, &trust.recorded_algorithms())?,
            keepalive_interval: Some(
                config
                    .server_alive_interval
                    .unwrap_or(self.timeouts.keepalive),
            ),
            keepalive_max: config.server_alive_count_max.unwrap_or(3),
            ..client::Config::default()
        });
        let verdict = Arc::new(KeyVerdict::default());
        let handler = SshClientHandler {
            trust,
            console: Arc::clone(&self.console),
            verdict: Arc::clone(&verdict),
        };
        let connected = within(
            limit,
            "SSH handshake",
            client::connect_stream(client_config, stream, handler),
        )
        .await?;
        let error = match connected {
            Ok(handle) => return Ok(handle),
            Err(error) => error,
        };
        if let Some(challenge) = verdict.unknown.lock().ok().and_then(|mut slot| slot.take()) {
            if strict {
                return Err(PanelError::PermissionDenied(format!(
                    "SSH host key for {} is not in known_hosts and StrictHostKeyChecking is on",
                    challenge.host_pattern
                ))
                .into());
            }
            return Err(Stop::UnknownHostKey(Box::new(challenge)));
        }
        if verdict.mismatch.load(Ordering::SeqCst) {
            return Err(PanelError::PermissionDenied(format!(
                "SSH host key mismatch for {}:{} (possible MITM attack)",
                config.host_name, config.port
            ))
            .into());
        }
        Err(PanelError::Io(format!("SSH connect failed: {error}")).into())
    }

    /// Tries the keys and, for the server the panel shows, the password.
    async fn authenticate(
        &self,
        handle: &mut Handle<SshClientHandler>,
        hop: &Hop,
        target: bool,
    ) -> Result<(), Stop> {
        let config = &hop.config;
        let endpoint = hop.endpoint();
        let server_rsa_hash = within(
            self.timeouts.request,
            "SSH negotiation",
            handle.best_supported_rsa_hash(),
        )
        .await?
        .ok()
        .flatten();
        let mut auth = Authenticator {
            handle,
            config,
            endpoint: &endpoint,
            rsa_hash: rsa_signature_hash(server_rsa_hash, &config.pubkey_accepted_algorithms),
            console: &self.console,
        };

        let mut authed = false;
        if config.pubkey_authentication {
            let identities = Self::load_identities(&config.identity_files);
            let mut tried = Vec::new();
            authed = within(
                AUTH_WAIT,
                "SSH agent authentication",
                auth.agent(&identities, &mut tried),
            )
            .await?;
            if !authed {
                authed = self.try_files(&mut auth, identities, &tried).await?;
            }
        }

        if !authed && target && config.password_authentication && !self.password.is_empty() {
            let result = within(
                AUTH_WAIT,
                "SSH password authentication",
                auth.handle
                    .authenticate_password(&config.user, &self.password),
            )
            .await?
            .map_err(|e| PanelError::PermissionDenied(format!("SSH auth error: {e}")))?;
            authed = result.success();
            if authed {
                self.console.push("SSH authenticated via password");
            }
        }

        if authed {
            Ok(())
        } else {
            Err(PanelError::PermissionDenied(format!(
                "SSH authentication rejected for {endpoint} \
                 (ssh-agent, key files, and password failed)"
            ))
            .into())
        }
    }

    fn load_identities(files: &[PathBuf]) -> Vec<Identity> {
        files
            .iter()
            .filter(|path| path.is_file())
            .map(|path| {
                let loaded = russh::keys::load_secret_key(path, None);
                let encrypted = matches!(loaded, Err(russh::keys::Error::KeyIsEncrypted));
                let private = loaded.ok();
                let mut public_path = path.clone().into_os_string();
                public_path.push(".pub");
                let public = private
                    .as_ref()
                    .map(|key| key.public_key().clone())
                    .or_else(|| russh::keys::load_public_key(public_path).ok())
                    .or_else(|| russh::keys::load_public_key(path).ok())
                    .or_else(|| public_part(path));
                Identity {
                    path: path.clone(),
                    public,
                    private,
                    encrypted,
                }
            })
            .collect()
    }

    /// Offers the key files. An encrypted one asks for its passphrase only when the server
    /// would accept it.
    async fn try_files(
        &self,
        auth: &mut Authenticator<'_>,
        identities: Vec<Identity>,
        tried: &[PublicKey],
    ) -> Result<bool, Stop> {
        for identity in identities {
            if identity.public.as_ref().is_some_and(|public| {
                tried
                    .iter()
                    .any(|other| other.key_data() == public.key_data())
            }) {
                continue;
            }
            let key = match identity.private {
                Some(key) => key,
                None if identity.encrypted => match self.open_encrypted(auth, &identity).await? {
                    Some(key) => key,
                    None => continue,
                },
                None => continue,
            };
            if within(AUTH_WAIT, "SSH key authentication", auth.key(key)).await? {
                self.console
                    .push(format!("SSH authenticated via {}", identity.path.display()));
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The private key of an encrypted file, `None` when it is to be left unused.
    async fn open_encrypted(
        &self,
        auth: &mut Authenticator<'_>,
        identity: &Identity,
    ) -> Result<Option<PrivateKey>, Stop> {
        let account = format!("{PASSPHRASE_ACCOUNT}{}", identity.path.display());
        let answer = self
            .passphrases
            .iter()
            .rev()
            .find(|answer| answer.key == identity.path);
        if answer.is_some_and(|answer| answer.passphrase.is_empty()) {
            return Ok(None);
        }
        // A server that would not accept the key is not worth a question.
        if let Some(public) = &identity.public
            && !within(AUTH_WAIT, "SSH key offer", auth.wants(public)).await?
        {
            return Ok(None);
        }
        let ask = |wrong| {
            Stop::Passphrase(PassphraseRequest {
                key: identity.path.clone(),
                host: auth.endpoint.to_owned(),
                wrong,
            })
        };
        let Some(passphrase) = answer
            .map(|answer| answer.passphrase.clone())
            .or_else(|| read_keychain_secret(&account))
        else {
            return Err(ask(false));
        };
        match russh::keys::load_secret_key(&identity.path, Some(&passphrase)) {
            Ok(key) => {
                if answer.is_some_and(|answer| answer.save) {
                    store_keychain_secret(&account, &passphrase);
                }
                Ok(Some(key))
            }
            Err(_) => Err(ask(true)),
        }
    }
}

/// The public half that an encrypted OpenSSH key file holds in the clear.
fn public_part(path: &Path) -> Option<PublicKey> {
    let text = std::fs::read(path).ok()?;
    let key = PrivateKey::from_openssh(text).ok()?;
    Some(key.public_key().clone())
}

fn supported<T>(names: &[String], setting: &str) -> PanelResult<Vec<T>>
where
    T: for<'a> TryFrom<&'a str>,
{
    let found: Vec<T> = names
        .iter()
        .filter_map(|name| T::try_from(name.as_str()).ok())
        .collect();
    if found.is_empty() {
        return Err(PanelError::Io(format!(
            "SSH configuration leaves no supported {setting}: {}",
            names.join(",")
        )));
    }
    Ok(found)
}

/// The configured algorithms F9 supports. Host key types already in `known_hosts` come first.
fn preferred_algorithms(
    config: &SshHostConfig,
    known: &[Algorithm],
) -> PanelResult<russh::Preferred> {
    let mut host_keys: Vec<Algorithm> = config
        .host_key_algorithms
        .iter()
        .filter_map(|name| name.parse().ok())
        .filter(|algorithm| !matches!(algorithm, Algorithm::Other(_)))
        .collect();
    if host_keys.is_empty() {
        return Err(PanelError::Io(
            "SSH configuration leaves no supported HostKeyAlgorithms".to_owned(),
        ));
    }
    host_keys.sort_by_key(|offered| {
        !known.iter().any(|recorded| match (offered, recorded) {
            (Algorithm::Rsa { .. }, Algorithm::Rsa { .. }) => true,
            _ => offered == recorded,
        })
    });
    let mut kex: Vec<russh::kex::Name> = supported(&config.kex_algorithms, "KexAlgorithms")?;
    kex.extend([
        russh::kex::EXTENSION_SUPPORT_AS_CLIENT,
        russh::kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
    ]);
    Ok(russh::Preferred {
        kex: Cow::Owned(kex),
        key: Cow::Owned(host_keys),
        cipher: Cow::Owned(supported(&config.ciphers, "Ciphers")?),
        mac: Cow::Owned(supported(&config.macs, "MACs")?),
        ..russh::Preferred::DEFAULT
    })
}

/// The hash a user key signs with; `None` is the SHA-1 form of `ssh-rsa` or a key type that
/// needs no choice.
type SignatureHash = Option<HashAlg>;

/// The signature hash for an RSA user key, or `None` when the configuration allows no RSA.
/// `server` is what the server advertised, if it did.
fn rsa_signature_hash(server: Option<SignatureHash>, accepted: &[String]) -> Option<SignatureHash> {
    let allows = |name: &str| accepted.iter().any(|a| a == name);
    let allowed: Vec<Option<HashAlg>> = [
        (Some(HashAlg::Sha512), "rsa-sha2-512"),
        (Some(HashAlg::Sha256), "rsa-sha2-256"),
        (None, "ssh-rsa"),
    ]
    .into_iter()
    .filter(|(_, name)| allows(name))
    .map(|(hash, _)| hash)
    .collect();
    match server {
        Some(hash) if allowed.contains(&hash) => Some(hash),
        // A server that advertises nothing is old enough to need the SHA-1 form if enabled.
        None if allows("ssh-rsa") => Some(None),
        _ => allowed.first().copied(),
    }
}

/// An `IdentityFile`: the private key when it can be read without a passphrase, and the
/// public key that selects the same identity in the agent.
struct Identity {
    path: PathBuf,
    public: Option<PublicKey>,
    private: Option<PrivateKey>,
    encrypted: bool,
}

fn identity_key(identity: &AgentIdentity) -> PublicKey {
    match identity {
        AgentIdentity::PublicKey { key, .. } => key.clone(),
        AgentIdentity::Certificate { certificate, .. } => {
            PublicKey::new(certificate.public_key().clone(), "")
        }
    }
}

/// Learns whether the server would accept a key: it asks for a signature only then.
#[derive(Default)]
struct Probe {
    asked: bool,
}

struct ProbeError;

impl From<russh::SendError> for ProbeError {
    fn from(_: russh::SendError) -> Self {
        Self
    }
}

#[allow(
    clippy::unused_async_trait_impl,
    reason = "the trait asks for a future"
)]
impl russh::Signer for Probe {
    type Error = ProbeError;

    async fn auth_sign(
        &mut self,
        _key: &AgentIdentity,
        _hash_alg: Option<HashAlg>,
        _to_sign: Vec<u8>,
    ) -> Result<Vec<u8>, Self::Error> {
        self.asked = true;
        Err(ProbeError)
    }
}

struct Authenticator<'a> {
    handle: &'a mut Handle<SshClientHandler>,
    config: &'a SshHostConfig,
    endpoint: &'a str,
    rsa_hash: Option<SignatureHash>,
    console: &'a NetFsConsoleLog,
}

impl Authenticator<'_> {
    /// The hash to sign with, or `None` when the configuration rules the key type out.
    fn signature_hash(&self, algorithm: &Algorithm) -> Option<SignatureHash> {
        if matches!(algorithm, Algorithm::Rsa { .. }) {
            return self.rsa_hash;
        }
        self.config
            .pubkey_accepted_algorithms
            .iter()
            .any(|name| name == algorithm.as_str())
            .then_some(None)
    }

    /// Tries the agent's keys, those named by `IdentityFile` first. `tried` receives each
    /// key offered, so its file is not offered again.
    async fn agent(&mut self, identities: &[Identity], tried: &mut Vec<PublicKey>) -> bool {
        let agent = match &self.config.identity_agent {
            IdentityAgent::Disabled => return false,
            IdentityAgent::Environment => AgentClient::connect_env().await,
            IdentityAgent::Socket(path) => AgentClient::connect_uds(path).await,
        };
        let Ok(mut agent) = agent else {
            return false;
        };
        let Ok(mut offered) = agent.request_identities().await else {
            return false;
        };
        let rank = |identity: &AgentIdentity| {
            let key = identity_key(identity);
            identities.iter().position(|file| {
                file.public
                    .as_ref()
                    .is_some_and(|public| public.key_data() == key.key_data())
            })
        };
        if self.config.identities_only {
            offered.retain(|identity| rank(identity).is_some());
        }
        offered.sort_by_key(|identity| rank(identity).unwrap_or(usize::MAX));
        for identity in offered {
            let public = identity_key(&identity);
            let Some(hash) = self.signature_hash(&public.algorithm()) else {
                continue;
            };
            tried.push(public);
            let user = self.config.user.as_str();
            let (result, comment) = match identity {
                AgentIdentity::PublicKey { key, comment } => (
                    self.handle
                        .authenticate_publickey_with(user, key, hash, &mut agent)
                        .await,
                    comment,
                ),
                AgentIdentity::Certificate {
                    certificate,
                    comment,
                } => (
                    self.handle
                        .authenticate_certificate_with(user, certificate, hash, &mut agent)
                        .await,
                    comment,
                ),
            };
            if result.is_ok_and(|res| res.success()) {
                self.console
                    .push(format!("SSH authenticated via ssh-agent ({comment})"));
                return true;
            }
        }
        false
    }

    async fn wants(&mut self, public: &PublicKey) -> bool {
        let Some(hash) = self.signature_hash(&public.algorithm()) else {
            return false;
        };
        let mut probe = Probe::default();
        let user = self.config.user.as_str();
        let _ = self
            .handle
            .authenticate_publickey_with(user, public.clone(), hash, &mut probe)
            .await;
        probe.asked
    }

    async fn key(&mut self, key: PrivateKey) -> bool {
        let Some(hash) = self.signature_hash(&key.algorithm()) else {
            return false;
        };
        let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
        self.handle
            .authenticate_publickey(self.config.user.as_str(), key)
            .await
            .is_ok_and(|res| res.success())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jump_hosts_are_split_into_user_host_and_port() {
        assert_eq!(split_hop("box"), (None, "box", None));
        assert_eq!(split_hop("ssh://bob@box:2/"), (Some("bob"), "box", Some(2)));
        assert_eq!(split_hop("a@[::1]:22"), (Some("a"), "::1", Some(22)));
        assert_eq!(split_hop("fe80::2"), (None, "fe80::2", None));
    }
}
