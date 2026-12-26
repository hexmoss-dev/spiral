//! Per-`AppImage` settings persisted atomically in `appimages.toml`, plus validation for
//! update URLs, launch arguments, and environment variables.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use meridian_files::{WriteOptions, write_whole};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use super::integrate::{AppImagePaths, LaunchExec, acquire_lock};

/// Upper bound on `appimages.toml` size read into memory.
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
const MAX_ENV_VARS: usize = 128;
const MAX_LAUNCH_ARGS: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ConfigValidationError {
    #[error("update URL must use https://")]
    NonHttpsUrl,
    #[error("update URL is not valid")]
    InvalidUrl,
    #[error("launch arguments contain an unclosed quote or control character")]
    InvalidLaunchArgs,
    #[error("environment variables must be KEY=value entries with valid names")]
    InvalidEnvVars,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigStoreError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("appimages.toml exceeds {0} bytes")]
    TooLarge(u64),
    #[error(transparent)]
    Decode(#[from] toml::de::Error),
    #[error(transparent)]
    Encode(#[from] toml::ser::Error),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct AppImageConfig {
    pub update_url: String,
    pub asset_pattern: String,
    pub auto_update: bool,
    pub launch_args: String,
    pub env_vars: String,
    pub current_version: String,
    pub etag: String,
    pub last_modified: String,
    pub last_checked: i64,
}

impl AppImageConfig {
    /// Parse validated launch arguments and environment variables into [`LaunchExec`].
    pub(crate) fn launch_exec(&self) -> Result<LaunchExec, ConfigValidationError> {
        let args = parse_launch_args(&self.launch_args)?;
        let env = parse_env_vars(&self.env_vars)?;
        Ok(LaunchExec { args, env })
    }

    /// Validate all user-editable fields together.
    pub(crate) fn validate(&self) -> Result<(), ConfigValidationError> {
        let _ = validate_update_url(&self.update_url)?;
        let _ = self.launch_exec()?;
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppImageConfigStore {
    pub apps: BTreeMap<String, AppImageConfig>,
}

/// Stable short hash over `LaunchExec` so changes to arguments or environment variables
/// trigger a `.desktop` refresh during sync.
pub(crate) fn exec_fingerprint(launch: &LaunchExec) -> String {
    let mut hasher = Sha256::new();
    for (key, value) in &launch.env {
        hasher.update(b"E:");
        hasher.update(key.as_bytes());
        hasher.update(b"=");
        hasher.update(value.as_bytes());
        hasher.update([0]);
    }
    for arg in &launch.args {
        hasher.update(b"A:");
        hasher.update(arg.as_bytes());
        hasher.update([0]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Validate an optional HTTPS update URL.
pub(crate) fn validate_update_url(input: &str) -> Result<Option<Url>, ConfigValidationError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ConfigValidationError::InvalidUrl);
    }
    let parsed = Url::parse(trimmed).map_err(|_| ConfigValidationError::InvalidUrl)?;
    if parsed.scheme() != "https" {
        return Err(ConfigValidationError::NonHttpsUrl);
    }
    if parsed.host_str().is_none() {
        return Err(ConfigValidationError::InvalidUrl);
    }
    Ok(Some(parsed))
}

/// Parse optional shell-quoted launch arguments, rejecting control characters and unclosed quotes.
pub(crate) fn parse_launch_args(input: &str) -> Result<Vec<String>, ConfigValidationError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
        return Err(ConfigValidationError::InvalidLaunchArgs);
    }
    let args =
        meridian_desktop::exec::split(trimmed).ok_or(ConfigValidationError::InvalidLaunchArgs)?;
    if args.len() > MAX_LAUNCH_ARGS {
        return Err(ConfigValidationError::InvalidLaunchArgs);
    }
    Ok(args)
}

/// Parse optional `KEY=value` environment variable assignments (whitespace- or newline-separated,
/// supporting double or single quotes for values containing spaces).
pub(crate) fn parse_env_vars(input: &str) -> Result<Vec<(String, String)>, ConfigValidationError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.contains('\0') {
        return Err(ConfigValidationError::InvalidEnvVars);
    }
    let tokens =
        meridian_desktop::exec::split(trimmed).ok_or(ConfigValidationError::InvalidEnvVars)?;
    if tokens.len() > MAX_ENV_VARS {
        return Err(ConfigValidationError::InvalidEnvVars);
    }
    let mut pairs = Vec::with_capacity(tokens.len());
    for token in tokens {
        let Some((key, value)) = token.split_once('=') else {
            return Err(ConfigValidationError::InvalidEnvVars);
        };
        if !is_valid_env_name(key) || value.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
            return Err(ConfigValidationError::InvalidEnvVars);
        }
        pairs.push((key.to_owned(), value.to_owned()));
    }
    Ok(pairs)
}

fn is_valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Read `appimages.toml` via a single bounded `O_NONBLOCK | O_NOFOLLOW` open.
pub(crate) fn load_store(path: &Path) -> Result<AppImageConfigStore, ConfigStoreError> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(AppImageConfigStore::default());
        }
        Err(err) => return Err(ConfigStoreError::Io(err)),
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(ConfigStoreError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "appimages.toml is not a regular file",
        )));
    }
    if meta.len() > MAX_CONFIG_BYTES {
        return Err(ConfigStoreError::TooLarge(MAX_CONFIG_BYTES));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_CONFIG_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(ConfigStoreError::TooLarge(MAX_CONFIG_BYTES));
    }
    let text = String::from_utf8(bytes)
        .map_err(|err| ConfigStoreError::Io(io::Error::new(io::ErrorKind::InvalidData, err)))?;
    Ok(toml::from_str(&text)?)
}

/// Write `store` atomically with `0600` permissions and `sync_all`.
pub(crate) fn save_store_unlocked(
    path: &Path,
    store: &AppImageConfigStore,
) -> Result<(), ConfigStoreError> {
    let encoded = toml::to_string_pretty(store)?;
    write_whole(path, encoded.as_bytes(), WriteOptions::PRIVATE_SYNCED)?;
    Ok(())
}

/// Load a single app's persisted configuration (or default if not configured yet).
pub(crate) fn load_app_config(paths: &AppImagePaths, file_name: &str) -> AppImageConfig {
    match load_store(&paths.config_path) {
        Ok(mut store) => store.apps.remove(file_name).unwrap_or_default(),
        Err(err) => {
            tracing::warn!("could not read {}: {err}", paths.config_path.display());
            AppImageConfig::default()
        }
    }
}

/// Atomically mutate `appimages.toml` when the shared `AppImage` lockfile is already held.
pub(crate) fn update_store_unlocked(
    config_path: &Path,
    mutate: impl FnOnce(&mut AppImageConfigStore),
) -> Result<(), ConfigStoreError> {
    let mut store = load_store(config_path)?;
    mutate(&mut store);
    save_store_unlocked(config_path, &store)
}

/// Atomically mutate `appimages.toml` under the shared `AppImage` lockfile.
pub(crate) fn update_store(
    paths: &AppImagePaths,
    mutate: impl FnOnce(&mut AppImageConfigStore),
) -> Result<(), ConfigStoreError> {
    let _lock = acquire_lock(&paths.lock_path)?;
    update_store_unlocked(&paths.config_path, mutate)
}

/// Save one app's settings and immediately refresh its managed desktop entry.
pub(crate) fn save_app_config(
    paths: &AppImagePaths,
    file_name: &str,
    config: AppImageConfig,
) -> Result<(), super::AppImageError> {
    update_store(paths, |store| {
        store.apps.insert(file_name.to_owned(), config);
    })
    .map_err(|err| super::AppImageError::Config(err.to_string()))?;
    super::integrate::sync_all(paths)?;
    Ok(())
}

/// Remove one app's entry from `appimages.toml` when the lockfile is already held.
pub(crate) fn remove_app_config_unlocked(config_path: &Path, file_name: &str) {
    let Ok(mut store) = load_store(config_path) else {
        return;
    };
    if store.apps.remove(file_name).is_some()
        && let Err(err) = save_store_unlocked(config_path, &store)
    {
        tracing::warn!("could not update appimages.toml after uninstall: {err}");
    }
}
