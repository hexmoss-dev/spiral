use std::env;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use spiral_vfs_common::RemoteUri;
use spiral_vfs_fuse::{VfsError, VfsResult};
use tracing::debug;

use crate::path::{expand_tilde, glob_match};

pub const DEFAULT_SSH_PORT: u16 = 22;
const DEFAULT_IDENTITY_NAMES: &[&str] = &["id_ed25519", "id_ecdsa", "id_rsa"];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum IdentityAgent {
    #[default]
    Default,
    None,
    EnvVar(String),
    Path(PathBuf),
}

impl IdentityAgent {
    fn parse(raw: &str, home: Option<&Path>) -> Self {
        if raw.eq_ignore_ascii_case("none") {
            return Self::None;
        }
        if raw == "SSH_AUTH_SOCK" {
            return Self::EnvVar(raw.to_owned());
        }
        if let Some(name) = raw.strip_prefix('$').filter(|name| !name.is_empty()) {
            return Self::EnvVar(name.to_owned());
        }
        Self::Path(expand_tilde(raw, home))
    }

    pub fn resolve_with(&self, lookup: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
        let var = match self {
            Self::Default => "SSH_AUTH_SOCK",
            Self::None => return None,
            Self::EnvVar(name) => name.as_str(),
            Self::Path(path) => return (!path.as_os_str().is_empty()).then(|| path.clone()),
        };
        lookup(var)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SshHostConfig {
    pub host_name: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_files: Vec<PathBuf>,
    pub identity_agent: Option<IdentityAgent>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTarget {
    pub uri: RemoteUri,
    pub connect_host: String,
    pub port: u16,
    pub fallback_ips: Vec<IpAddr>,
    pub user: Option<String>,
    pub identity_files: Vec<PathBuf>,
    pub agent_socket: Option<PathBuf>,
    pub known_hosts_path: Option<PathBuf>,
}

impl ResolvedTarget {
    pub fn from_uri(uri: RemoteUri, home: Option<&Path>) -> VfsResult<Self> {
        let config = load_ssh_config(uri.host(), home)?;
        Ok(Self::from_config(uri, config, home, |name| {
            env::var_os(name)
        }))
    }

    pub fn from_config(
        uri: RemoteUri,
        config: SshHostConfig,
        home: Option<&Path>,
        env_lookup: impl Fn(&str) -> Option<OsString>,
    ) -> Self {
        let connect_host = config.host_name.unwrap_or_else(|| uri.host().to_owned());
        let port = uri.port().or(config.port).unwrap_or(DEFAULT_SSH_PORT);
        let user = uri
            .username()
            .map(str::to_owned)
            .or(config.user)
            .or_else(|| {
                env_lookup("USER")
                    .and_then(|value| value.into_string().ok())
                    .filter(|value| !value.is_empty())
            });
        let identity_files = if config.identity_files.is_empty() {
            default_identity_files(home)
        } else {
            config.identity_files
        };
        let agent_socket = config
            .identity_agent
            .unwrap_or_default()
            .resolve_with(env_lookup);
        let known_hosts_path = home.map(|base| base.join(".ssh").join("known_hosts"));
        Self {
            uri,
            connect_host,
            port,
            fallback_ips: Vec::new(),
            user,
            identity_files,
            agent_socket,
            known_hosts_path,
        }
    }
}

pub fn default_identity_files(home: Option<&Path>) -> Vec<PathBuf> {
    let Some(base) = home else {
        return Vec::new();
    };
    let ssh_dir = base.join(".ssh");
    DEFAULT_IDENTITY_NAMES
        .iter()
        .map(|name| ssh_dir.join(name))
        .collect()
}

/// Bounds `~/.ssh/config` reads so malformed or huge files cannot exhaust memory.
const MAX_SSH_CONFIG_BYTES: u64 = 1024 * 1024;

pub fn load_ssh_config(host_alias: &str, home: Option<&Path>) -> VfsResult<SshHostConfig> {
    let Some(base) = home else {
        return Ok(SshHostConfig::default());
    };
    let path = base.join(".ssh").join("config");
    let contents = match spiral_vfs_common::read_to_string_bounded(&path, MAX_SSH_CONFIG_BYTES) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(SshHostConfig::default()),
        Err(err) => return Err(VfsError::from_io(&err)),
    };
    Ok(parse_ssh_config(&contents, host_alias, home))
}

pub fn parse_ssh_config(contents: &str, host_alias: &str, home: Option<&Path>) -> SshHostConfig {
    let target = host_alias.to_ascii_lowercase();
    let mut config = SshHostConfig::default();
    let mut active = true;

    for raw_line in contents.lines() {
        let Some((keyword, rest)) = split_directive(raw_line) else {
            continue;
        };
        let lower = keyword.to_ascii_lowercase();
        match lower.as_str() {
            "host" => active = host_patterns_match(rest, &target),
            // Never evaluate `Match` blocks (including `Match exec`).
            "match" => {
                debug!("ignoring unsupported ssh config Match block");
                active = false;
            }
            _ if active => apply_directive(&mut config, &lower, rest, home),
            _ => {}
        }
    }

    config
}

fn apply_directive(config: &mut SshHostConfig, keyword: &str, rest: &str, home: Option<&Path>) {
    let Some(value) = split_tokens(rest).into_iter().next() else {
        return;
    };
    match keyword {
        "hostname" if config.host_name.is_none() => {
            config.host_name = Some(value.to_ascii_lowercase());
        }
        "user" if config.user.is_none() => {
            config.user = Some(value);
        }
        "port" if config.port.is_none() => {
            if let Ok(port) = value.parse::<u16>()
                && port > 0
            {
                config.port = Some(port);
            }
        }
        "identityfile" => {
            let expanded = expand_tilde(&value, home);
            if !config.identity_files.contains(&expanded) {
                config.identity_files.push(expanded);
            }
        }
        "identityagent" if config.identity_agent.is_none() => {
            config.identity_agent = Some(IdentityAgent::parse(&value, home));
        }
        "proxycommand" => {
            debug!("ignoring ProxyCommand directive in sandboxed SFTP worker");
        }
        _ => {}
    }
}

fn host_patterns_match(raw_patterns: &str, target_lower: &str) -> bool {
    let mut matched = false;
    for token in split_tokens(raw_patterns) {
        let lower = token.to_ascii_lowercase();
        if let Some(negated) = lower.strip_prefix('!') {
            if !negated.is_empty() && glob_match(negated, target_lower) {
                return false;
            }
        } else if glob_match(&lower, target_lower) {
            matched = true;
        }
    }
    matched
}

fn split_directive(raw_line: &str) -> Option<(&str, &str)> {
    let trimmed = raw_line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let split_at = trimmed.find(|ch: char| ch.is_ascii_whitespace() || ch == '=')?;
    let keyword = &trimmed[..split_at];
    let mut rest = trimmed[split_at..].trim_start();
    if let Some(after_eq) = rest.strip_prefix('=') {
        rest = after_eq.trim_start();
    }
    if keyword.is_empty() || rest.is_empty() {
        return None;
    }
    Some((keyword, rest))
}

fn split_tokens(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut has_token = false;

    for ch in input.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                has_token = true;
            }
            '#' if !in_quotes && !has_token => break,
            c if c.is_ascii_whitespace() && !in_quotes => {
                if has_token {
                    tokens.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            c => {
                current.push(c);
                has_token = true;
            }
        }
    }
    if has_token {
        tokens.push(current);
    }
    tokens
}
