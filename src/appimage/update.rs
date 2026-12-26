//! Pure Rust HTTPS updater for installed Type 2 `AppImage`s with asset selection,
//! ELF architecture and SHA-256 verification, and atomic Trash-backed swaps.

use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use sha2::{Digest, Sha256};
use ureq::Agent;
use url::Url;

use super::config::{AppImageConfig, update_store_unlocked};
use super::elf::{matches_host_arch, read_type2_elf_info};
use super::extract::extract_metadata_sandboxed;
use super::forge::{
    HttpPolicy, MAX_CHECKSUM_BYTES, ReleaseAsset, ReleaseInfo, UpdateSource, build_agent,
    download_to_sibling_temp, enforce_scheme, fetch_bounded, fetch_gitea_release,
    fetch_github_release, fetch_gitlab_release, header_str, normalize_sha256_hex,
    request_with_redirects,
};
use super::integrate::{AppImagePaths, acquire_lock, sync_all_unlocked};

const HASH_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateApplyOutcome {
    Updated,
    Unchanged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub version: String,
    pub download_url: String,
    pub asset_name: String,
    pub expected_sha256: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpToDate { current_version: String },
    Available(AvailableUpdate),
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum UpdateError {
    #[error("update URL must use https://")]
    NonHttpsUrl,
    #[error("invalid update URL: {0}")]
    InvalidUrl(String),
    #[error("too many redirects")]
    TooManyRedirects,
    #[error("HTTP request failed: {0}")]
    Http(String),
    #[error("server returned HTTP {0}")]
    HttpStatus(u16),
    #[error("response exceeded maximum allowed size")]
    ResponseTooLarge,
    #[error("could not parse release metadata: {0}")]
    InvalidMetadata(String),
    #[error("no matching AppImage asset found in the latest release")]
    NoMatchingAsset,
    #[error("downloaded file is not a valid Type 2 AppImage")]
    InvalidAppImage,
    #[error("downloaded AppImage does not match this CPU architecture")]
    WrongArchitecture,
    #[error("SHA-256 checksum mismatch for downloaded AppImage")]
    ChecksumMismatch,
    #[error("could not swap updated AppImage: {0}")]
    Io(String),
}

/// Check whether a newer version is available for `config` over HTTPS.
pub(crate) fn check_for_update(config: &AppImageConfig) -> Result<UpdateCheckOutcome, UpdateError> {
    check_for_update_with(config, HttpPolicy::HttpsOnly, None)
}

pub(crate) fn check_for_update_with(
    config: &AppImageConfig,
    policy: HttpPolicy,
    api_base_override: Option<&str>,
) -> Result<UpdateCheckOutcome, UpdateError> {
    let source = UpdateSource::parse(&config.update_url, policy)?;
    let agent = build_agent(policy);
    match source {
        UpdateSource::GitHub { owner, repo } => {
            let base = api_base_override.unwrap_or("https://api.github.com");
            let api_url = format!("{base}/repos/{owner}/{repo}/releases/latest");
            let release = fetch_github_release(&agent, &api_url, policy)?;
            resolve_forge_update(&agent, &release, config, policy)
        }
        UpdateSource::Codeberg { owner, repo } => {
            let base = api_base_override.unwrap_or("https://codeberg.org");
            let api_url = format!("{base}/api/v1/repos/{owner}/{repo}/releases/latest");
            let release = fetch_gitea_release(&agent, &api_url, policy)?;
            resolve_forge_update(&agent, &release, config, policy)
        }
        UpdateSource::GitLab { host, project_path } => {
            let encoded = utf8_percent_encode(&project_path, NON_ALPHANUMERIC).to_string();
            let base = api_base_override.map_or_else(|| format!("https://{host}"), str::to_owned);
            let api_url = format!("{base}/api/v4/projects/{encoded}/releases/permalink/latest");
            let release = fetch_gitlab_release(&agent, &api_url, policy)?;
            resolve_forge_update(&agent, &release, config, policy)
        }
        UpdateSource::DirectUrl { url } => check_direct_url(&agent, &url, config, policy),
    }
}

/// Download, verify (Type 2 magic, host CPU `e_machine`, SHA-256 when published),
/// move the previous `AppImage` to Trash, atomically swap the verified file into place,
/// update `appimages.toml`, and refresh the managed desktop entry and icon.
pub(crate) fn apply_update(
    installed_path: &Path,
    update: &AvailableUpdate,
    config_override: Option<&AppImageConfig>,
    paths: &AppImagePaths,
) -> Result<UpdateApplyOutcome, UpdateError> {
    apply_update_with(
        installed_path,
        update,
        config_override,
        paths,
        HttpPolicy::HttpsOnly,
    )
}

pub(crate) fn apply_update_with(
    installed_path: &Path,
    update: &AvailableUpdate,
    config_override: Option<&AppImageConfig>,
    paths: &AppImagePaths,
    policy: HttpPolicy,
) -> Result<UpdateApplyOutcome, UpdateError> {
    if installed_path.parent() != Some(paths.applications_dir.as_path()) {
        return Err(UpdateError::Io(
            "AppImage is not installed in Applications".to_owned(),
        ));
    }
    let download_url =
        Url::parse(&update.download_url).map_err(|err| UpdateError::InvalidUrl(err.to_string()))?;
    enforce_scheme(&download_url, policy)?;
    let existing_meta =
        fs::symlink_metadata(installed_path).map_err(|err| UpdateError::Io(err.to_string()))?;
    if !existing_meta.is_file() {
        return Err(UpdateError::Io(
            "target AppImage is not a regular file".to_owned(),
        ));
    }
    let existing_mode = existing_meta.permissions().mode();
    let preserve_mode = (existing_mode & 0o777) | ((existing_mode & 0o444) >> 2) | 0o100;

    let agent = build_agent(policy);
    let (temp, actual_sha256) =
        download_to_sibling_temp(&agent, &download_url, &paths.applications_dir, policy)?;

    verify_downloaded_appimage(temp.path(), &actual_sha256, update)?;

    let installed_sha256 =
        sha256_file(installed_path).map_err(|err| UpdateError::Io(err.to_string()))?;
    if digests_equal_hex(&installed_sha256, &actual_sha256) {
        let file_name = installed_file_name(installed_path)?;
        let _lock =
            acquire_lock(&paths.lock_path).map_err(|err| UpdateError::Io(err.to_string()))?;
        record_update_metadata_unlocked(&paths.config_path, file_name, update, config_override)?;
        if config_override.is_some() {
            sync_all_unlocked(paths, extract_metadata_sandboxed)
                .map_err(|err| UpdateError::Io(err.to_string()))?;
        }
        return Ok(UpdateApplyOutcome::Unchanged);
    }

    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(preserve_mode))
        .map_err(|err| UpdateError::Io(err.to_string()))?;

    let temp_path = temp.into_temp_path();
    swap_verified_appimage(installed_path, &temp_path, update, config_override, paths)?;
    let _ = temp_path.keep();
    Ok(UpdateApplyOutcome::Updated)
}

fn installed_file_name(installed_path: &Path) -> Result<String, UpdateError> {
    installed_path
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .map(str::to_owned)
        .ok_or_else(|| UpdateError::Io("invalid AppImage filename".to_owned()))
}

fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target AppImage is not a regular file",
        ));
    }
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_CHUNK_BYTES];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

fn verify_downloaded_appimage(
    temp_path: &Path,
    actual_sha256: &str,
    update: &AvailableUpdate,
) -> Result<(), UpdateError> {
    let elf = read_type2_elf_info(temp_path).ok_or(UpdateError::InvalidAppImage)?;
    if !matches_host_arch(elf.machine) {
        return Err(UpdateError::WrongArchitecture);
    }
    if let Some(expected) = &update.expected_sha256
        && !digests_equal_hex(expected, actual_sha256)
    {
        return Err(UpdateError::ChecksumMismatch);
    }
    Ok(())
}

pub(crate) fn swap_verified_appimage(
    installed_path: &Path,
    temp_path: &Path,
    update: &AvailableUpdate,
    config_override: Option<&AppImageConfig>,
    paths: &AppImagePaths,
) -> Result<(), UpdateError> {
    let file_name = installed_file_name(installed_path)?;

    let _lock = acquire_lock(&paths.lock_path).map_err(|err| UpdateError::Io(err.to_string()))?;
    let trashed =
        crate::trash::put(installed_path).map_err(|err| UpdateError::Io(err.to_string()))?;
    if let Err(err) = crate::ops::walk::rename_noreplace(temp_path, installed_path) {
        let _ = crate::trash::rollback_put(&trashed, installed_path);
        let _ = fs::remove_file(temp_path);
        return Err(UpdateError::Io(err.to_string()));
    }

    record_update_metadata_unlocked(&paths.config_path, file_name, update, config_override)?;
    sync_all_unlocked(paths, extract_metadata_sandboxed)
        .map_err(|err| UpdateError::Io(err.to_string()))?;
    Ok(())
}

fn record_update_metadata_unlocked(
    config_path: &Path,
    file_name: String,
    update: &AvailableUpdate,
    config_override: Option<&AppImageConfig>,
) -> Result<(), UpdateError> {
    let now = jiff::Timestamp::now().as_second();
    update_store_unlocked(config_path, |store| {
        let entry = store.apps.entry(file_name).or_default();
        if let Some(cfg) = config_override {
            entry.update_url.clone_from(&cfg.update_url);
            entry.asset_pattern.clone_from(&cfg.asset_pattern);
            entry.auto_update = cfg.auto_update;
            entry.launch_args.clone_from(&cfg.launch_args);
            entry.env_vars.clone_from(&cfg.env_vars);
        }
        if !update.version.is_empty() {
            entry.current_version.clone_from(&update.version);
        }
        if let Some(etag) = &update.etag {
            entry.etag.clone_from(etag);
        }
        if let Some(lm) = &update.last_modified {
            entry.last_modified.clone_from(lm);
        }
        entry.last_checked = now;
    })
    .map_err(|err| UpdateError::Io(err.to_string()))
}

fn resolve_forge_update(
    agent: &Agent,
    release: &ReleaseInfo,
    config: &AppImageConfig,
    policy: HttpPolicy,
) -> Result<UpdateCheckOutcome, UpdateError> {
    if !config.current_version.is_empty() && config.current_version == release.version {
        return Ok(UpdateCheckOutcome::UpToDate {
            current_version: config.current_version.clone(),
        });
    }
    let asset = select_release_asset(&release.assets, &config.asset_pattern, host_arch_tokens())
        .ok_or(UpdateError::NoMatchingAsset)?;
    let expected_sha256 = asset
        .sha256
        .clone()
        .or_else(|| fetch_companion_sha256(agent, &release.assets, &asset.name, policy));
    Ok(UpdateCheckOutcome::Available(AvailableUpdate {
        version: release.version.clone(),
        download_url: asset.url.clone(),
        asset_name: asset.name.clone(),
        expected_sha256,
        etag: None,
        last_modified: None,
    }))
}

fn check_direct_url(
    agent: &Agent,
    url: &Url,
    config: &AppImageConfig,
    policy: HttpPolicy,
) -> Result<UpdateCheckOutcome, UpdateError> {
    let mut headers = Vec::new();
    if !config.etag.is_empty() {
        headers.push(("If-None-Match", config.etag.as_str()));
    }
    if !config.last_modified.is_empty() {
        headers.push(("If-Modified-Since", config.last_modified.as_str()));
    }
    let mut response = request_with_redirects(agent, "HEAD", url, &headers, policy)?;
    let mut status = response.status().as_u16();
    if matches!(status, 403 | 405) {
        headers.push(("Range", "bytes=0-0"));
        response = request_with_redirects(agent, "GET", url, &headers, policy)?;
        status = response.status().as_u16();
    }
    if status == 304 {
        return Ok(UpdateCheckOutcome::UpToDate {
            current_version: config.current_version.clone(),
        });
    }
    if !(200..300).contains(&status) {
        return Err(UpdateError::HttpStatus(status));
    }
    let etag = header_str(&response, "etag").map(str::to_owned);
    let last_modified = header_str(&response, "last-modified").map(str::to_owned);
    let same_etag = etag
        .as_deref()
        .is_some_and(|e| e == config.etag && !e.is_empty());
    let same_lm = last_modified
        .as_deref()
        .is_some_and(|lm| lm == config.last_modified && !lm.is_empty());
    if same_etag || (etag.is_none() && same_lm) {
        return Ok(UpdateCheckOutcome::UpToDate {
            current_version: config.current_version.clone(),
        });
    }
    let asset_name = url
        .path_segments()
        .and_then(Iterator::last)
        .filter(|s| !s.is_empty())
        .unwrap_or("AppImage")
        .to_owned();
    let version = etag
        .clone()
        .or_else(|| last_modified.clone())
        .unwrap_or_else(|| "latest".to_owned());
    Ok(UpdateCheckOutcome::Available(AvailableUpdate {
        version,
        download_url: url.as_str().to_owned(),
        asset_name,
        expected_sha256: None,
        etag,
        last_modified,
    }))
}

/// Select the best `.AppImage` asset matching an optional user glob or host CPU arch tokens.
pub(crate) fn select_release_asset<'a>(
    assets: &'a [ReleaseAsset],
    pattern: &str,
    arch_tokens: &[&str],
) -> Option<&'a ReleaseAsset> {
    let candidates: Vec<&ReleaseAsset> = assets
        .iter()
        .filter(|asset| is_appimage_asset_name(&asset.name))
        .collect();
    let trimmed = pattern.trim();
    if !trimmed.is_empty() {
        return candidates
            .into_iter()
            .find(|asset| crate::glob::matches(trimmed, &asset.name));
    }
    if let Some(matched) = candidates.iter().copied().find(|asset| {
        let lower = asset.name.to_ascii_lowercase();
        arch_tokens.iter().any(|token| lower.contains(token))
    }) {
        return Some(matched);
    }
    if candidates.len() == 1 {
        let lower = candidates[0].name.to_ascii_lowercase();
        let other_arch = [
            "x86_64", "amd64", "aarch64", "arm64", "i386", "i686", "armv7", "armhf", "riscv64",
        ]
        .iter()
        .any(|token| !arch_tokens.contains(token) && lower.contains(token));
        if !other_arch {
            return Some(candidates[0]);
        }
    }
    None
}

fn is_appimage_asset_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".appimage")
}

pub(crate) const fn host_arch_tokens() -> &'static [&'static str] {
    #[cfg(target_arch = "x86_64")]
    {
        &["x86_64", "amd64", "x64"]
    }
    #[cfg(target_arch = "aarch64")]
    {
        &["aarch64", "arm64", "armv8"]
    }
    #[cfg(target_arch = "riscv64")]
    {
        &["riscv64"]
    }
    #[cfg(not(any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64"
    )))]
    {
        &[]
    }
}

fn fetch_companion_sha256(
    agent: &Agent,
    assets: &[ReleaseAsset],
    target_name: &str,
    policy: HttpPolicy,
) -> Option<String> {
    let target_lower = target_name.to_ascii_lowercase();
    let checksum_asset = assets.iter().find(|asset| {
        let lower = asset.name.to_ascii_lowercase();
        lower == format!("{target_lower}.sha256")
            || lower == format!("{target_lower}.sha256sum")
            || matches!(
                lower.as_str(),
                "sha256sums" | "sha256sums.txt" | "checksums.txt" | "sha256.txt"
            )
    })?;
    let url = Url::parse(&checksum_asset.url).ok()?;
    let bytes = fetch_bounded(agent, &url, &[], MAX_CHECKSUM_BYTES, policy).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    parse_sha256_for_asset(text, target_name)
}

/// Extract a 64-hex-char SHA-256 digest for `asset_name` from a checksum file.
pub(crate) fn parse_sha256_for_asset(text: &str, asset_name: &str) -> Option<String> {
    let mut single_digest = None;
    let mut non_empty_lines = 0usize;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        non_empty_lines += 1;
        let mut parts = trimmed.split_whitespace();
        let Some(first) = parts.next() else {
            continue;
        };
        let Some(hex) = normalize_sha256_hex(first) else {
            continue;
        };
        if let Some(file_col) = parts.next() {
            let cleaned = file_col.trim_start_matches('*').trim_start_matches("./");
            if cleaned == asset_name
                || Path::new(cleaned)
                    .file_name()
                    .and_then(std::ffi::OsStr::to_str)
                    == Some(asset_name)
            {
                return Some(hex);
            }
        } else {
            single_digest = Some(hex);
        }
    }
    (non_empty_lines == 1).then_some(single_digest).flatten()
}

fn digests_equal_hex(expected: &str, actual: &str) -> bool {
    let a = expected.as_bytes();
    let b = actual.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x.to_ascii_lowercase() ^ y.to_ascii_lowercase();
    }
    diff == 0
}
