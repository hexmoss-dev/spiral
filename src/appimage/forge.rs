//! HTTP transport, redirect safety, and release API parsers for GitHub, GitLab,
//! Codeberg, and direct HTTPS `AppImage` URLs.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use ureq::Agent;
use ureq::config::Config;
use ureq::http::Response;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use url::Url;

use super::update::UpdateError;

/// Upper bound on release API JSON metadata responses.
pub(crate) const MAX_API_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;
/// Upper bound on companion SHA-256 checksum files.
pub(crate) const MAX_CHECKSUM_BYTES: u64 = 256 * 1024;
/// Upper bound on a downloaded `AppImage` binary (4 GiB).
const MAX_DOWNLOAD_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HttpPolicy {
    HttpsOnly,
    #[cfg(test)]
    LoopbackTest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UpdateSource {
    GitHub { owner: String, repo: String },
    GitLab { host: String, project_path: String },
    Codeberg { owner: String, repo: String },
    DirectUrl { url: Url },
}

#[derive(Debug, Clone)]
pub(crate) struct ReleaseAsset {
    pub name: String,
    pub url: String,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct ReleaseInfo {
    pub version: String,
    pub assets: Vec<ReleaseAsset>,
}

impl UpdateSource {
    /// Classify a validated HTTPS update URL into a forge release source or direct download.
    pub(crate) fn parse(raw: &str, policy: HttpPolicy) -> Result<Self, UpdateError> {
        let trimmed = raw.trim();
        let url = Url::parse(trimmed).map_err(|err| UpdateError::InvalidUrl(err.to_string()))?;
        enforce_scheme(&url, policy)?;
        let host = url
            .host_str()
            .ok_or_else(|| UpdateError::InvalidUrl("missing host".to_owned()))?
            .to_ascii_lowercase();
        let segments: Vec<&str> = url
            .path_segments()
            .map(|iter| iter.filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();

        if looks_like_appimage_download(&segments) {
            return Ok(Self::DirectUrl { url });
        }
        if host == "github.com" && segments.len() >= 2 {
            let repo = segments[1].trim_end_matches(".git");
            if !segments[0].is_empty() && !repo.is_empty() {
                return Ok(Self::GitHub {
                    owner: segments[0].to_owned(),
                    repo: repo.to_owned(),
                });
            }
        }
        if host == "codeberg.org" && segments.len() >= 2 {
            let repo = segments[1].trim_end_matches(".git");
            if !segments[0].is_empty() && !repo.is_empty() {
                return Ok(Self::Codeberg {
                    owner: segments[0].to_owned(),
                    repo: repo.to_owned(),
                });
            }
        }
        if let Some(project_path) = parse_gitlab_project(&host, &segments) {
            return Ok(Self::GitLab { host, project_path });
        }
        Ok(Self::DirectUrl { url })
    }
}

fn looks_like_appimage_download(segments: &[&str]) -> bool {
    segments.last().is_some_and(|last| {
        last.len() > ".appimage".len()
            && last[last.len() - ".appimage".len()..].eq_ignore_ascii_case(".appimage")
    })
}

fn parse_gitlab_project(host: &str, segments: &[&str]) -> Option<String> {
    if let Some(dash_idx) = segments.iter().position(|&seg| seg == "-") {
        let prefix = &segments[..dash_idx];
        if prefix.len() >= 2 && segments.get(dash_idx + 1) == Some(&"releases") {
            return Some(prefix.join("/"));
        }
        return None;
    }
    if (host == "gitlab.com" || host.starts_with("gitlab.")) && segments.len() >= 2 {
        let mut parts: Vec<String> = segments.iter().map(|s| (*s).to_owned()).collect();
        if let Some(last) = parts.last_mut() {
            *last = last.trim_end_matches(".git").to_owned();
        }
        if parts.iter().all(|p| !p.is_empty()) {
            return Some(parts.join("/"));
        }
    }
    None
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Deserialize)]
struct GitLabRelease {
    tag_name: String,
    #[serde(default)]
    assets: GitLabAssets,
}

#[derive(Default, Deserialize)]
struct GitLabAssets {
    #[serde(default)]
    links: Vec<GitLabLink>,
}

#[derive(Deserialize)]
struct GitLabLink {
    name: String,
    #[serde(default)]
    direct_asset_url: Option<String>,
    url: String,
}

pub(crate) fn fetch_github_release(
    agent: &Agent,
    api_url: &str,
    policy: HttpPolicy,
) -> Result<ReleaseInfo, UpdateError> {
    let url = Url::parse(api_url).map_err(|err| UpdateError::InvalidUrl(err.to_string()))?;
    let bytes = fetch_bounded(
        agent,
        &url,
        &[("Accept", "application/vnd.github+json")],
        MAX_API_RESPONSE_BYTES,
        policy,
    )?;
    let parsed: GitHubRelease = serde_json::from_slice(&bytes)
        .map_err(|err| UpdateError::InvalidMetadata(err.to_string()))?;
    let assets = parsed
        .assets
        .into_iter()
        .map(|asset| ReleaseAsset {
            name: asset.name,
            url: asset.browser_download_url,
            sha256: asset
                .digest
                .as_deref()
                .and_then(|d| d.strip_prefix("sha256:"))
                .and_then(normalize_sha256_hex),
        })
        .collect();
    Ok(ReleaseInfo {
        version: parsed.tag_name,
        assets,
    })
}

pub(crate) fn fetch_gitea_release(
    agent: &Agent,
    api_url: &str,
    policy: HttpPolicy,
) -> Result<ReleaseInfo, UpdateError> {
    let url = Url::parse(api_url).map_err(|err| UpdateError::InvalidUrl(err.to_string()))?;
    let bytes = fetch_bounded(
        agent,
        &url,
        &[("Accept", "application/json")],
        MAX_API_RESPONSE_BYTES,
        policy,
    )?;
    let parsed: GitHubRelease = serde_json::from_slice(&bytes)
        .map_err(|err| UpdateError::InvalidMetadata(err.to_string()))?;
    let assets = parsed
        .assets
        .into_iter()
        .map(|asset| ReleaseAsset {
            name: asset.name,
            url: asset.browser_download_url,
            sha256: None,
        })
        .collect();
    Ok(ReleaseInfo {
        version: parsed.tag_name,
        assets,
    })
}

pub(crate) fn fetch_gitlab_release(
    agent: &Agent,
    api_url: &str,
    policy: HttpPolicy,
) -> Result<ReleaseInfo, UpdateError> {
    let url = Url::parse(api_url).map_err(|err| UpdateError::InvalidUrl(err.to_string()))?;
    let bytes = fetch_bounded(
        agent,
        &url,
        &[("Accept", "application/json")],
        MAX_API_RESPONSE_BYTES,
        policy,
    )?;
    let parsed: GitLabRelease = serde_json::from_slice(&bytes)
        .map_err(|err| UpdateError::InvalidMetadata(err.to_string()))?;
    let assets = parsed
        .assets
        .links
        .into_iter()
        .map(|link| ReleaseAsset {
            name: link.name,
            url: link.direct_asset_url.unwrap_or(link.url),
            sha256: None,
        })
        .collect();
    Ok(ReleaseInfo {
        version: parsed.tag_name,
        assets,
    })
}

pub(crate) fn normalize_sha256_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(trimmed.to_ascii_lowercase())
    } else {
        None
    }
}

pub(crate) fn enforce_scheme(url: &Url, policy: HttpPolicy) -> Result<(), UpdateError> {
    match policy {
        HttpPolicy::HttpsOnly => {
            if url.scheme() != "https" {
                return Err(UpdateError::NonHttpsUrl);
            }
        }
        #[cfg(test)]
        HttpPolicy::LoopbackTest => {
            if url.scheme() != "https" && url.scheme() != "http" {
                return Err(UpdateError::NonHttpsUrl);
            }
        }
    }
    Ok(())
}

pub(crate) fn resolve_redirect_target(
    current: &Url,
    location: &str,
    policy: HttpPolicy,
) -> Result<Url, UpdateError> {
    let next = current
        .join(location.trim())
        .map_err(|err| UpdateError::InvalidUrl(err.to_string()))?;
    enforce_scheme(&next, policy)?;
    Ok(next)
}

pub(crate) fn build_agent(policy: HttpPolicy) -> Agent {
    #[expect(
        deprecated,
        reason = "workspace rustls uses the ring provider without aws-lc-rs"
    )]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(provider)
        .build();
    let https_only = matches!(policy, HttpPolicy::HttpsOnly);
    let config = Config::builder()
        .tls_config(tls)
        .https_only(https_only)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_resolve(Some(CONNECT_TIMEOUT))
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_recv_response(Some(READ_TIMEOUT))
        .timeout_per_read(Some(READ_TIMEOUT))
        .build();
    Agent::new_with_config(config)
}

pub(crate) fn request_with_redirects(
    agent: &Agent,
    method: &str,
    initial_url: &Url,
    headers: &[(&str, &str)],
    policy: HttpPolicy,
) -> Result<Response<ureq::Body>, UpdateError> {
    let mut current = initial_url.clone();
    let user_agent = format!("spiral/{}", crate::config::VERSION);
    for _ in 0..=MAX_REDIRECTS {
        enforce_scheme(&current, policy)?;
        let mut req = ureq::http::Request::builder()
            .method(method)
            .uri(current.as_str())
            .header("User-Agent", user_agent.as_str());
        for &(name, value) in headers {
            req = req.header(name, value);
        }
        let req = req
            .body(())
            .map_err(|err| UpdateError::Http(err.to_string()))?;
        let response = agent
            .run(req)
            .map_err(|err| UpdateError::Http(err.to_string()))?;
        let status = response.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let loc = header_str(&response, "location")
                .ok_or_else(|| UpdateError::Http("redirect missing Location header".to_owned()))?;
            current = resolve_redirect_target(&current, loc, policy)?;
        } else {
            return Ok(response);
        }
    }
    Err(UpdateError::TooManyRedirects)
}

pub(crate) fn fetch_bounded(
    agent: &Agent,
    url: &Url,
    headers: &[(&str, &str)],
    limit: u64,
    policy: HttpPolicy,
) -> Result<Vec<u8>, UpdateError> {
    let mut response = request_with_redirects(agent, "GET", url, headers, policy)?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(UpdateError::HttpStatus(status));
    }
    let mut out = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(limit.saturating_add(1))
        .read_to_end(&mut out)
        .map_err(|err| UpdateError::Http(err.to_string()))?;
    if out.len() as u64 > limit {
        return Err(UpdateError::ResponseTooLarge);
    }
    Ok(out)
}

pub(crate) fn download_to_sibling_temp(
    agent: &Agent,
    url: &Url,
    applications_dir: &Path,
    policy: HttpPolicy,
) -> Result<(PathBuf, String), UpdateError> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let mut response = request_with_redirects(agent, "GET", url, &[], policy)?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(UpdateError::HttpStatus(status));
    }
    let temp = applications_dir.join(format!(
        ".spiral-update-{}-{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(&temp)
        .map_err(|err| UpdateError::Io(err.to_string()))?;

    let mut reader = response.body_mut().as_reader();
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; DOWNLOAD_CHUNK_BYTES];
    let mut total = 0u64;
    let stream_res = (|| -> Result<(), UpdateError> {
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|err| UpdateError::Http(err.to_string()))?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n as u64);
            if total > MAX_DOWNLOAD_BYTES {
                return Err(UpdateError::ResponseTooLarge);
            }
            hasher.update(&buf[..n]);
            file.write_all(&buf[..n])
                .map_err(|err| UpdateError::Io(err.to_string()))?;
        }
        file.sync_all()
            .map_err(|err| UpdateError::Io(err.to_string()))
    })();
    drop(file);
    if let Err(err) = stream_res {
        let _ = fs::remove_file(&temp);
        return Err(err);
    }

    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    Ok((temp, hex))
}

pub(crate) fn header_str<'a>(response: &'a Response<ureq::Body>, name: &str) -> Option<&'a str> {
    response.headers().get(name)?.to_str().ok()
}
