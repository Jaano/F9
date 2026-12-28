//! OpenSSH client settings for a host, as resolved by macOS `ssh -G`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use f9_contracts::{PanelError, PanelResult};

use crate::backend::map_io_err;

const SSH_BINARY: &str = "/usr/bin/ssh";

/// How deep `Include` directives are followed, as OpenSSH does.
const INCLUDE_DEPTH: u8 = 16;

/// Where to find the authentication agent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum IdentityAgent {
    /// The socket named by `SSH_AUTH_SOCK`.
    #[default]
    Environment,
    Disabled,
    Socket(PathBuf),
}

/// The settings that apply to one connection.
#[allow(clippy::struct_excessive_bools)] // Independent `ssh_config` switches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SshHostConfig {
    pub host_name: String,
    pub user: String,
    pub port: u16,
    pub host_key_alias: Option<String>,
    pub host_key_algorithms: Vec<String>,
    pub pubkey_accepted_algorithms: Vec<String>,
    pub kex_algorithms: Vec<String>,
    pub ciphers: Vec<String>,
    pub macs: Vec<String>,
    pub identity_files: Vec<PathBuf>,
    pub identities_only: bool,
    pub identity_agent: IdentityAgent,
    pub user_known_hosts_files: Vec<PathBuf>,
    pub global_known_hosts_files: Vec<PathBuf>,
    pub strict_host_key_checking: bool,
    pub pubkey_authentication: bool,
    pub password_authentication: bool,
    /// The hosts to go through, the first one first, each as `[user@]host[:port]`.
    pub proxy_jump: Vec<String>,
    /// The command whose input and output are the connection, with its tokens expanded.
    pub proxy_command: Option<String>,
    pub connect_timeout: Option<Duration>,
    pub server_alive_interval: Option<Duration>,
    pub server_alive_count_max: Option<usize>,
}

/// Values that `%` tokens in configured paths stand for.
struct Tokens<'a> {
    alias: &'a str,
    home: String,
    local_user: String,
    host_name: String,
    user: String,
    port: u16,
}

impl Tokens<'_> {
    fn expand(&self, value: &str) -> PathBuf {
        let value = match value.strip_prefix("~/") {
            Some(rest) => format!("%d/{rest}"),
            None => value.to_owned(),
        };
        let mut out = String::new();
        let mut rest = value.as_str();
        while let Some(at) = rest.find(['%', '$']) {
            out.push_str(&rest[..at]);
            let tail = &rest[at..];
            if let Some((name, after)) = tail.strip_prefix("${").and_then(|t| t.split_once('}')) {
                out.push_str(&std::env::var(name).unwrap_or_default());
                rest = after;
                continue;
            }
            let mut chars = tail.chars();
            let marker = chars.next();
            let token = if marker == Some('%') {
                chars.next()
            } else {
                None
            };
            match token {
                Some('%') => out.push('%'),
                Some('d') => out.push_str(&self.home),
                Some('h') => out.push_str(&self.host_name),
                Some('n') => out.push_str(self.alias),
                Some('p') => out.push_str(&self.port.to_string()),
                Some('r') => out.push_str(&self.user),
                Some('u') => out.push_str(&self.local_user),
                _ => {
                    out.push_str(&tail[..1]);
                    rest = &tail[1..];
                    continue;
                }
            }
            rest = chars.as_str();
        }
        out.push_str(rest);
        PathBuf::from(out)
    }

    /// `command` with the tokens `ProxyCommand` knows replaced; the shell expands the rest.
    fn expand_command(&self, command: &str) -> String {
        let mut out = String::new();
        let mut chars = command.chars();
        while let Some(ch) = chars.next() {
            if ch != '%' {
                out.push(ch);
                continue;
            }
            match chars.next() {
                Some('h') => out.push_str(&self.host_name),
                Some('n') => out.push_str(self.alias),
                Some('p') => out.push_str(&self.port.to_string()),
                Some('r') => out.push_str(&self.user),
                Some('%') | None => out.push('%'),
                Some(other) => out.extend(['%', other]),
            }
        }
        out
    }
}

fn parse(output: &str, alias: &str) -> SshHostConfig {
    let pairs: Vec<(&str, &str)> = output
        .lines()
        .filter_map(|line| line.split_once(' '))
        .collect();
    let first = |key: &str| pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
    let list =
        |key: &str| first(key).map_or_else(Vec::new, |v| v.split(',').map(str::to_owned).collect());
    let is_on = |key: &str| !matches!(first(key), Some("no" | "false"));
    let set = |key: &str| first(key).filter(|v| *v != "none");
    let seconds = |key: &str| {
        first(key)
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|seconds| *seconds > 0)
            .map(Duration::from_secs)
    };

    let tokens = Tokens {
        alias,
        home: std::env::var("HOME").unwrap_or_default(),
        local_user: std::env::var("USER").unwrap_or_default(),
        host_name: first("hostname").unwrap_or(alias).to_owned(),
        user: first("user").unwrap_or_default().to_owned(),
        port: first("port").and_then(|v| v.parse().ok()).unwrap_or(22),
    };
    let files = |key: &str| {
        first(key).map_or_else(Vec::new, |v| {
            v.split_whitespace().map(|f| tokens.expand(f)).collect()
        })
    };
    let identity_agent = match first("identityagent") {
        None | Some("SSH_AUTH_SOCK") => IdentityAgent::Environment,
        Some("none") => IdentityAgent::Disabled,
        Some(value) => match value.strip_prefix('$') {
            Some(name) if !name.starts_with('{') => std::env::var_os(name)
                .map_or(IdentityAgent::Disabled, |path| {
                    IdentityAgent::Socket(PathBuf::from(path))
                }),
            _ => IdentityAgent::Socket(tokens.expand(value)),
        },
    };

    SshHostConfig {
        host_key_alias: first("hostkeyalias").map(str::to_owned),
        host_key_algorithms: list("hostkeyalgorithms"),
        pubkey_accepted_algorithms: list("pubkeyacceptedalgorithms"),
        kex_algorithms: list("kexalgorithms"),
        ciphers: list("ciphers"),
        macs: list("macs"),
        identity_files: pairs
            .iter()
            .filter(|(k, v)| *k == "identityfile" && *v != "none")
            .map(|(_, v)| tokens.expand(v))
            .collect(),
        identities_only: first("identitiesonly") == Some("yes"),
        identity_agent,
        user_known_hosts_files: files("userknownhostsfile"),
        global_known_hosts_files: files("globalknownhostsfile"),
        strict_host_key_checking: matches!(first("stricthostkeychecking"), Some("yes" | "true")),
        pubkey_authentication: is_on("pubkeyauthentication"),
        password_authentication: is_on("passwordauthentication"),
        proxy_jump: set("proxyjump").map_or_else(Vec::new, |hops| {
            hops.split(',').map(str::to_owned).collect()
        }),
        proxy_command: set("proxycommand").map(|command| tokens.expand_command(command)),
        connect_timeout: seconds("connecttimeout"),
        server_alive_interval: seconds("serveraliveinterval"),
        server_alive_count_max: first("serveralivecountmax").and_then(|v| v.parse().ok()),
        host_name: tokens.host_name,
        user: tokens.user,
        port: tokens.port,
    }
}

/// Resolves the settings for `host`, which may be a `Host` alias. An explicit `user` or `port`
/// wins over the configuration. `config_file` replaces the user and system configuration files.
pub fn resolve_ssh_config(
    host: &str,
    user: Option<&str>,
    port: Option<u16>,
    config_file: Option<&Path>,
) -> PanelResult<SshHostConfig> {
    let mut command = Command::new(SSH_BINARY);
    command.args(["-G", "-T"]).stdin(Stdio::null());
    if let Some(file) = config_file {
        command.arg("-F").arg(file);
    }
    if let Some(user) = user {
        command.args(["-l", user]);
    }
    if let Some(port) = port {
        command.arg("-p").arg(port.to_string());
    }
    let out = command.arg("--").arg(host).output().map_err(map_io_err)?;
    if !out.status.success() {
        return Err(PanelError::Io(format!(
            "SSH configuration for '{host}': {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(parse(&String::from_utf8_lossy(&out.stdout), host))
}

/// The words of one configuration line; double quotes keep spaces.
fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    for ch in line.chars() {
        match ch {
            '"' => quoted = !quoted,
            '#' if !quoted && word.is_empty() => break,
            ch if ch.is_whitespace() && !quoted => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            ch => word.push(ch),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// Whether `name` matches a shell wildcard `pattern` of `*` and `?`.
fn matches_wildcard(pattern: &[char], name: &[char]) -> bool {
    match pattern.split_first() {
        None => name.is_empty(),
        Some(('*', rest)) => (0..=name.len()).any(|skip| matches_wildcard(rest, &name[skip..])),
        Some((&wanted, rest)) => name.split_first().is_some_and(|(&first, tail)| {
            (wanted == '?' || wanted == first) && matches_wildcard(rest, tail)
        }),
    }
}

/// The files an `Include` argument names, in the order OpenSSH reads them.
fn included_files(pattern: &str, base: &Path) -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let path = match (pattern.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => base.join(pattern),
    };
    let mut found = vec![PathBuf::new()];
    for part in path.components() {
        let text = part.as_os_str().to_string_lossy();
        if !text.contains(['*', '?']) {
            for path in &mut found {
                path.push(part);
            }
            continue;
        }
        let wanted: Vec<char> = text.chars().collect();
        found = found
            .iter()
            .flat_map(|folder| {
                let mut names: Vec<PathBuf> = std::fs::read_dir(folder)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter(|entry| {
                        let name: Vec<char> = entry.file_name().to_string_lossy().chars().collect();
                        (name.first() != Some(&'.') || wanted.first() == Some(&'.'))
                            && matches_wildcard(&wanted, &name)
                    })
                    .map(|entry| entry.path())
                    .collect();
                names.sort();
                names
            })
            .collect();
    }
    found.retain(|path| path.is_file());
    found
}

fn collect_aliases(
    file: &Path,
    base: &Path,
    depth: u8,
    seen: &mut HashSet<PathBuf>,
    aliases: &mut Vec<String>,
) {
    if depth > INCLUDE_DEPTH || !seen.insert(file.to_path_buf()) {
        return;
    }
    let Ok(text) = std::fs::read_to_string(file) else {
        return;
    };
    for line in text.lines() {
        let line = line.trim();
        let (keyword, rest) = line
            .split_once(|ch: char| ch.is_whitespace() || ch == '=')
            .unwrap_or((line, ""));
        let rest = rest.trim_start();
        let rest = rest.strip_prefix('=').unwrap_or(rest);
        if keyword.eq_ignore_ascii_case("host") {
            for name in words(rest) {
                if !name.contains(['*', '?', '!']) && !aliases.contains(&name) {
                    aliases.push(name);
                }
            }
        } else if keyword.eq_ignore_ascii_case("include") {
            for pattern in words(rest) {
                for included in included_files(&pattern, base) {
                    collect_aliases(&included, base, depth + 1, seen, aliases);
                }
            }
        }
    }
}

/// The `Host` names of `config_file` and the files it includes, without the patterns. `ssh -G`
/// cannot list them.
#[must_use]
pub fn host_aliases(config_file: &Path) -> Vec<String> {
    let base = config_file.parent().unwrap_or_else(|| Path::new("/"));
    let mut aliases = Vec::new();
    collect_aliases(config_file, base, 0, &mut HashSet::new(), &mut aliases);
    aliases
}

/// The user's SSH configuration file.
#[must_use]
pub fn user_config_file() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".ssh").join("config"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_g_output_is_read_with_path_tokens_expanded() {
        let config = parse(
            "user bob\nhostname real.example\nport 2200\nidentityfile ~/k/%h_%r_%p_%n%%\n\
             identityfile none\nidentityagent none\nproxyjump a@jump:2,next\nproxycommand none\n\
             connecttimeout 7\nserveraliveinterval 0\nserveralivecountmax 4\n\
             userknownhostsfile /a /b_%h\nstricthostkeychecking true\nhostkeyalgorithms x,y\n",
            "box",
        );
        let home = std::env::var("HOME").unwrap_or_default();
        assert_eq!(
            config.identity_files,
            [PathBuf::from(format!(
                "{home}/k/real.example_bob_2200_box%"
            ))]
        );
        assert_eq!(
            config.user_known_hosts_files,
            [PathBuf::from("/a"), PathBuf::from("/b_real.example")]
        );
        assert_eq!(config.host_key_algorithms, ["x", "y"]);
        assert_eq!(config.identity_agent, IdentityAgent::Disabled);
        assert_eq!(config.proxy_jump, ["a@jump:2", "next"]);
        assert_eq!(config.proxy_command, None);
        assert_eq!(config.connect_timeout, Some(Duration::from_secs(7)));
        assert_eq!(config.server_alive_interval, None);
        assert_eq!(config.server_alive_count_max, Some(4));
        let proxied = parse(
            "hostname h\nport 5\nuser u\nproxycommand nc %h %p %r@%n %% %x\n",
            "n",
        );
        assert_eq!(proxied.proxy_command.as_deref(), Some("nc h 5 u@n % %x"));
        assert!(config.strict_host_key_checking && config.pubkey_authentication);
    }

    #[test]
    fn host_aliases_come_from_the_configuration_and_the_files_it_includes() {
        let dir = std::env::temp_dir().join(format!("f9-ssh-aliases-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("conf.d")).unwrap();
        std::fs::write(
            dir.join("config"),
            "# Host no\nInclude conf.d/*.conf missing\nHost box *.lab !bad \"two words\" box\n\
             \tUser x\nhost=eq\nInclude config\nMatch host nomatch\n",
        )
        .unwrap();
        std::fs::write(dir.join("conf.d/b.conf"), "Host second\n").unwrap();
        std::fs::write(dir.join("conf.d/a.conf"), "Host first # not-this\n").unwrap();
        std::fs::write(dir.join("conf.d/.hidden.conf"), "Host hidden\n").unwrap();
        std::fs::write(dir.join("conf.d/other.txt"), "Host other\n").unwrap();
        assert_eq!(
            host_aliases(&dir.join("config")),
            ["first", "second", "box", "two words", "eq"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
