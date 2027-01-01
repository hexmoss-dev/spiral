use std::io::Read;

use spiral_vfs_common::{AuthScope, Credentials, PromptReply, PromptRequest};
use spiral_vfs_fuse::{
    ConnectRequest, NodeAttr, NodeKind, RemoteId, SpoolFile, VfsError, VfsResult,
    validate_entry_name,
};
use url::Url;

use super::DavPrompter;
use crate::auth::AuthCredentials;
use crate::client::{DavClient, DavError, RequestBody, map_http_status};
use crate::path::{HrefRelation, classify_href, decode_raw_path_segments};
use crate::tls::{CONNECT_TIMEOUT, PinnedCert, probe_peer_certificate};
use crate::xml::{DavResource, build_propfind_body, parse_multistatus, read_capped_body};

const MAX_UNRANGED_SKIP_BYTES: u64 = 64 * 1024 * 1024;
const TRANSFER_CHUNK_BYTES: usize = 64 * 1024;

pub(super) struct PropfindListing {
    pub(super) self_resource: DavResource,
    pub(super) children: Vec<(String, DavResource)>,
    pub(super) has_non_self: bool,
}

pub(super) struct FetchedRange {
    pub(super) start: u64,
    pub(super) data: Vec<u8>,
    pub(super) total_size: Option<u64>,
    pub(super) eof: bool,
}

pub(super) async fn handle_tls_prompt(
    client: &DavClient,
    uri_text: &str,
    host: &str,
    port: u16,
    detail: &str,
    tls_prompted: &mut bool,
    prompter: &mut impl DavPrompter,
) -> VfsResult<DavClient> {
    let (origin_host, origin_port) = client.base_host_port();
    if *tls_prompted || host != origin_host || port != origin_port {
        return Err(VfsError::Io(format!(
            "TLS certificate verification failed for {host}:{port}: {detail}"
        )));
    }
    *tls_prompted = true;
    let probe_host = host.to_owned();
    let fallback_ips = client.fallback_ips().to_vec();
    let probed = tokio::task::spawn_blocking(move || {
        probe_peer_certificate(&probe_host, port, &fallback_ips, CONNECT_TIMEOUT)
    })
    .await
    .map_err(|err| VfsError::Io(format!("TLS certificate probe failed: {err}")))?;
    let Some(cert) = probed else {
        return Err(VfsError::Io(format!(
            "TLS certificate verification failed for {host}:{port}: {detail}"
        )));
    };
    let reply = prompter
        .prompt(PromptRequest::TlsCertificate {
            uri: uri_text.to_owned(),
            host: host.to_owned(),
            port,
            subject: host.to_owned(),
            issuer: "unverified certificate".to_owned(),
            sha256_fingerprint: cert.fingerprint,
            reason: detail.to_owned(),
        })
        .await?;
    match reply {
        PromptReply::Accept { .. } => client.with_pinned_cert(PinnedCert {
            host: host.to_owned(),
            port,
            sha256: cert.sha256,
        }),
        PromptReply::Retry => Ok(client.clone()),
        PromptReply::Cancel => Err(VfsError::Canceled),
        PromptReply::Credentials { .. } => Err(VfsError::PermissionDenied),
    }
}

pub(super) async fn request_credentials(
    uri_text: &str,
    realm: Option<&str>,
    username: &mut String,
    prompter: &mut impl DavPrompter,
) -> VfsResult<Option<AuthCredentials>> {
    let message = match realm {
        Some(realm) => format!("Authentication required for {realm}"),
        None => "Authentication required".to_owned(),
    };
    let mut reply = prompter
        .prompt(PromptRequest::Credentials {
            uri: uri_text.to_owned(),
            message,
            username: username.clone(),
            domain: String::new(),
            allow_anonymous: true,
            show_domain: false,
            default_scope: AuthScope::Session,
        })
        .await?;
    match &mut reply {
        PromptReply::Credentials {
            username: reply_user,
            password,
            anonymous,
            ..
        } => {
            if !reply_user.is_empty() {
                username.clone_from(reply_user);
            }
            if *anonymous {
                Ok(None)
            } else {
                Ok(Some(AuthCredentials {
                    username: std::mem::take(reply_user),
                    password: std::mem::take(password),
                }))
            }
        }
        PromptReply::Cancel => Err(VfsError::Canceled),
        PromptReply::Retry => Ok(None),
        PromptReply::Accept { .. } => Err(VfsError::PermissionDenied),
    }
}

pub(super) fn initial_username(request: &ConnectRequest) -> String {
    if let Some(creds) = &request.credentials
        && !creds.username.is_empty()
    {
        return creds.username.clone();
    }
    request.uri.username().unwrap_or_default().to_owned()
}

pub(super) fn to_auth_credentials(creds: &Credentials) -> Option<AuthCredentials> {
    if creds.anonymous {
        return None;
    }
    Some(AuthCredentials {
        username: creds.username.clone(),
        password: creds.password.clone(),
    })
}

pub(super) async fn propfind_resource(
    client: &DavClient,
    rel_path: &str,
    depth: u8,
    body_limit: usize,
) -> Result<PropfindListing, DavError> {
    let trailing_slash = rel_path == "/" || depth == 1;
    let url = client.request_url(rel_path, trailing_slash)?;
    let xml_body = build_propfind_body()?;
    let headers = vec![
        ("Depth".to_owned(), depth.to_string()),
        (
            "Content-Type".to_owned(),
            "application/xml; charset=utf-8".to_owned(),
        ),
    ];
    let (final_url, resources) = client
        .run_blocking(move |dav| {
            let mut raw =
                dav.send_blocking("PROPFIND", &url, &headers, RequestBody::Bytes(xml_body))?;
            let status = raw.response.status().as_u16();
            if status != 207 && !(200..300).contains(&status) {
                return Err(DavError::Vfs(map_http_status(status, "PROPFIND")));
            }
            let bytes = read_capped_body(raw.response.body_mut().as_reader(), body_limit)?;
            let parsed = parse_multistatus(&bytes)?;
            Ok((raw.final_url, parsed))
        })
        .await?;
    build_propfind_listing(&final_url, resources).map_err(DavError::Vfs)
}

fn build_propfind_listing(
    final_url: &Url,
    resources: Vec<DavResource>,
) -> VfsResult<PropfindListing> {
    let requested_segments = decode_raw_path_segments(final_url.path())
        .ok_or_else(|| VfsError::Io("invalid canonical WebDAV response path".to_owned()))?;
    let mut self_resource = None;
    let mut children = Vec::new();
    let mut has_non_self = false;
    for resource in resources {
        match classify_href(&resource.href, final_url, &requested_segments) {
            HrefRelation::SelfEntry => {
                if self_resource.is_none() {
                    self_resource = Some(resource);
                }
            }
            HrefRelation::Child(name) => {
                has_non_self = true;
                if validate_entry_name(&name).is_ok() {
                    children.push((name, resource));
                }
            }
            HrefRelation::Other => {
                has_non_self = true;
            }
        }
    }
    let self_resource = self_resource.ok_or(VfsError::NotFound)?;
    Ok(PropfindListing {
        self_resource,
        children,
        has_non_self,
    })
}

pub(super) fn compute_range_end(offset: u64, fetch_len: u64, known_size: Option<u64>) -> u64 {
    let raw_end = offset.saturating_add(fetch_len).saturating_sub(1);
    match known_size {
        Some(total) if offset < total => raw_end.min(total - 1),
        _ => raw_end,
    }
}

fn compute_eof(start: u64, read_len: usize, fetch_len: u64, total_size: Option<u64>) -> bool {
    let received = read_len as u64;
    match total_size {
        Some(total) => start.saturating_add(received) >= total,
        None => received < fetch_len,
    }
}

pub(super) fn fetch_range(
    client: &DavClient,
    url: &Url,
    offset: u64,
    end: u64,
    fetch_len: u64,
) -> Result<FetchedRange, DavError> {
    let headers = vec![
        ("Range".to_owned(), format!("bytes={offset}-{end}")),
        ("Accept-Encoding".to_owned(), "identity".to_owned()),
    ];
    let mut raw = client.send_blocking("GET", url, &headers, RequestBody::Empty)?;
    match raw.response.status().as_u16() {
        416 => Ok(FetchedRange {
            start: offset,
            data: Vec::new(),
            total_size: None,
            eof: true,
        }),
        206 => {
            let header = raw
                .response
                .headers()
                .get("content-range")
                .and_then(|value| value.to_str().ok());
            let (start, total_size) = parse_content_range(header, offset)?;
            read_bounded_window(
                &mut raw.response,
                offset - start,
                offset,
                fetch_len,
                total_size,
            )
        }
        200 => {
            let total_size = raw
                .response
                .headers()
                .get("content-length")
                .and_then(|value| value.to_str().ok())
                .and_then(|text| text.trim().parse::<u64>().ok());
            read_bounded_window(&mut raw.response, offset, offset, fetch_len, total_size)
        }
        status => Err(DavError::Vfs(map_http_status(status, "GET"))),
    }
}

fn read_bounded_window(
    response: &mut ureq::http::Response<ureq::Body>,
    skip: u64,
    offset: u64,
    fetch_len: u64,
    total_size: Option<u64>,
) -> Result<FetchedRange, DavError> {
    let mut reader = response.body_mut().as_reader();
    if !skip_bounded(&mut reader, skip, MAX_UNRANGED_SKIP_BYTES)? {
        return Ok(FetchedRange {
            start: offset,
            data: Vec::new(),
            total_size,
            eof: true,
        });
    }
    let data = read_up_to(reader, fetch_len)?;
    let eof = compute_eof(offset, data.len(), fetch_len, total_size);
    Ok(FetchedRange {
        start: offset,
        data,
        total_size,
        eof,
    })
}

fn parse_content_range(
    header: Option<&str>,
    requested_offset: u64,
) -> Result<(u64, Option<u64>), DavError> {
    let Some(header) = header else {
        return Ok((requested_offset, None));
    };
    let rest = header.trim().strip_prefix("bytes ").ok_or_else(|| {
        DavError::Vfs(VfsError::Io(format!("unsupported Content-Range: {header}")))
    })?;
    let (range_part, total_part) = rest
        .split_once('/')
        .ok_or_else(|| DavError::Vfs(VfsError::Io(format!("malformed Content-Range: {header}"))))?;
    let (start_text, _) = range_part
        .split_once('-')
        .ok_or_else(|| DavError::Vfs(VfsError::Io(format!("malformed Content-Range: {header}"))))?;
    let start = start_text
        .trim()
        .parse::<u64>()
        .map_err(|_| DavError::Vfs(VfsError::Io(format!("malformed Content-Range: {header}"))))?;
    if start > requested_offset {
        return Err(DavError::Vfs(VfsError::Io(format!(
            "Content-Range starts at {start}, past requested offset {requested_offset}"
        ))));
    }
    let total = match total_part.trim() {
        "*" => None,
        digits => digits.parse::<u64>().ok(),
    };
    Ok((start, total))
}

fn skip_bounded(reader: &mut impl Read, mut remaining: u64, limit: u64) -> Result<bool, DavError> {
    if remaining > limit {
        return Err(DavError::Vfs(VfsError::Unsupported));
    }
    let mut discard = [0_u8; 16 * 1024];
    while remaining > 0 {
        let step = usize::try_from(remaining).map_or(discard.len(), |rem| rem.min(discard.len()));
        let count = reader.read(&mut discard[..step]).map_err(|err| {
            DavError::Vfs(VfsError::Io(format!("failed skipping GET response: {err}")))
        })?;
        if count == 0 {
            return Ok(false);
        }
        remaining -= count as u64;
    }
    Ok(true)
}

fn read_up_to(reader: impl Read, limit: u64) -> Result<Vec<u8>, DavError> {
    let mut data = Vec::new();
    reader.take(limit).read_to_end(&mut data).map_err(|err| {
        DavError::Vfs(VfsError::Io(format!("failed reading GET response: {err}")))
    })?;
    Ok(data)
}

pub(super) fn stream_reader_to_spool(
    mut reader: impl Read,
    mut spool: SpoolFile,
) -> VfsResult<SpoolFile> {
    let mut chunk = vec![0_u8; TRANSFER_CHUNK_BYTES];
    let mut offset = 0_u64;
    loop {
        let count = reader
            .read(&mut chunk)
            .map_err(|err| VfsError::Io(format!("failed downloading file to spool: {err}")))?;
        if count == 0 {
            break;
        }
        spool.write_at(offset, &chunk[..count])?;
        offset = offset.checked_add(count as u64).ok_or(VfsError::NoSpace)?;
    }
    Ok(spool)
}

pub(super) fn resource_to_attr(id: RemoteId, resource: &DavResource) -> NodeAttr {
    let (perm, nlink) = match resource.kind {
        NodeKind::Directory => (0o755, 2),
        NodeKind::File | NodeKind::Symlink => (0o644, 1),
    };
    NodeAttr {
        id,
        kind: resource.kind,
        size: resource.size,
        perm,
        nlink,
        uid: 0,
        gid: 0,
        atime: resource.mtime,
        mtime: resource.mtime,
        ctime: resource.ctime,
    }
}
