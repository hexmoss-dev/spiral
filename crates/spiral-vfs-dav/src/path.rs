use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use spiral_vfs_common::{RemoteUri, Scheme};
use spiral_vfs_fuse::{VfsError, VfsResult, validate_entry_name};
use url::Url;

const PATH_SEGMENT_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'/')
    .add(b';')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HrefRelation {
    SelfEntry,
    Child(String),
    Other,
}

pub(crate) fn bare_host(host: &str) -> String {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase()
}

pub(crate) fn base_url_from_remote(uri: &RemoteUri) -> VfsResult<(Url, Vec<String>, bool)> {
    let (http_scheme, https_only) = match uri.scheme() {
        Scheme::Dav => ("http", false),
        Scheme::Davs => ("https", true),
        other => {
            return Err(VfsError::InvalidInput(format!(
                "unsupported WebDAV scheme: {other}"
            )));
        }
    };
    let host = uri.host();
    let formatted_host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    let port_suffix = uri
        .port()
        .map_or_else(String::new, |port| format!(":{port}"));
    let segments = split_rel_path(uri.path())?;
    let encoded_path = encode_segments(&segments, true);
    let raw = format!("{http_scheme}://{formatted_host}{port_suffix}{encoded_path}");
    let url = Url::parse(&raw)
        .map_err(|err| VfsError::InvalidInput(format!("invalid WebDAV URL: {err}")))?;
    Ok((url, segments, https_only))
}

pub(crate) fn split_rel_path(path: &str) -> VfsResult<Vec<String>> {
    if path == "/" {
        return Ok(Vec::new());
    }
    let trimmed = path
        .strip_prefix('/')
        .ok_or_else(|| VfsError::InvalidInput(format!("relative WebDAV path: {path:?}")))?;
    let mut segments = Vec::new();
    for segment in trimmed.split('/') {
        validate_entry_name(segment)?;
        segments.push(segment.to_owned());
    }
    Ok(segments)
}

pub(crate) fn join_rel_path(parent: &str, name: &str) -> VfsResult<String> {
    validate_entry_name(name)?;
    if parent == "/" {
        Ok(format!("/{name}"))
    } else {
        Ok(format!("{parent}/{name}"))
    }
}

pub(crate) fn build_request_url(
    base_url: &Url,
    base_segments: &[String],
    rel_path: &str,
    trailing_slash: bool,
) -> VfsResult<Url> {
    let rel_segments = split_rel_path(rel_path)?;
    let mut combined = Vec::with_capacity(base_segments.len() + rel_segments.len());
    combined.extend(base_segments.iter().cloned());
    combined.extend(rel_segments);
    let mut url = base_url.clone();
    url.set_query(None);
    url.set_fragment(None);
    url.set_path(&encode_segments(&combined, trailing_slash));
    Ok(url)
}

pub(crate) fn request_target(url: &Url) -> String {
    match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    }
}

pub(crate) fn decode_raw_path_segments(raw_path: &str) -> Option<Vec<String>> {
    let trimmed = raw_path.strip_prefix('/')?.trim_end_matches('/');
    if trimmed.is_empty() {
        return Some(Vec::new());
    }
    let mut decoded_segments = Vec::new();
    for raw_segment in trimmed.split('/') {
        if raw_segment.is_empty() {
            return None;
        }
        let decoded = percent_decode_str(raw_segment).decode_utf8().ok()?;
        validate_entry_name(decoded.as_ref()).ok()?;
        decoded_segments.push(decoded.into_owned());
    }
    Some(decoded_segments)
}

pub(crate) fn classify_href(
    href: &str,
    request_url: &Url,
    requested_segments: &[String],
) -> HrefRelation {
    let trimmed = href.trim();
    if trimmed.is_empty() {
        return HrefRelation::Other;
    }
    let Some(raw_path) = extract_same_host_raw_path(trimmed, request_url) else {
        return HrefRelation::Other;
    };
    let Some(href_segments) = decode_href_segments(raw_path, requested_segments) else {
        return HrefRelation::Other;
    };
    if href_segments == requested_segments {
        return HrefRelation::SelfEntry;
    }
    if href_segments.len() == requested_segments.len() + 1
        && href_segments[..requested_segments.len()] == *requested_segments
        && let Some(leaf) = href_segments.last()
        && validate_entry_name(leaf).is_ok()
    {
        return HrefRelation::Child(leaf.clone());
    }
    HrefRelation::Other
}

fn decode_href_segments(raw_path: &str, requested_segments: &[String]) -> Option<Vec<String>> {
    if raw_path.starts_with('/') {
        return decode_raw_path_segments(raw_path);
    }
    // Treat non-rooted single-segment hrefs as direct children without collapsing dot segments.
    let single = raw_path.trim_end_matches('/');
    if single.is_empty() || single.contains('/') {
        return None;
    }
    let decoded = percent_decode_str(single).decode_utf8().ok()?;
    validate_entry_name(decoded.as_ref()).ok()?;
    let mut combined = requested_segments.to_vec();
    combined.push(decoded.into_owned());
    Some(combined)
}

fn extract_same_host_raw_path<'a>(href: &'a str, request_url: &Url) -> Option<&'a str> {
    let without_suffix = href.split(['?', '#']).next()?;
    let (href_scheme, rest) =
        if let Some((scheme, after_scheme)) = split_http_scheme(without_suffix) {
            (Some(scheme), after_scheme)
        } else if let Some(after_slashes) = without_suffix.strip_prefix("//") {
            (None, after_slashes)
        } else if without_suffix.contains("://") {
            return None;
        } else {
            return Some(without_suffix);
        };
    let (authority, raw_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if !authority_matches(href_scheme, authority, request_url) {
        return None;
    }
    Some(raw_path)
}

fn split_http_scheme(input: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = input.split_once("://")?;
    if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
        Some((scheme, rest))
    } else {
        None
    }
}

fn authority_matches(href_scheme: Option<&str>, authority: &str, request_url: &Url) -> bool {
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, right)| right);
    let (raw_host, raw_port) = if let Some(after_bracket) = host_port.strip_prefix('[') {
        let Some((ipv6, remainder)) = after_bracket.split_once(']') else {
            return false;
        };
        (ipv6, remainder.strip_prefix(':'))
    } else {
        match host_port.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (host_port, None),
        }
    };
    let host_ok = request_url
        .host_str()
        .is_some_and(|expected| bare_host(raw_host) == bare_host(expected));
    if !host_ok {
        return false;
    }
    let parsed_port = match raw_port {
        Some(text) => match text.parse::<u16>() {
            Ok(port) => Some(port),
            Err(_) => return false,
        },
        None => href_scheme.map(|scheme| {
            if scheme.eq_ignore_ascii_case("https") {
                443
            } else {
                80
            }
        }),
    };
    let same_scheme =
        href_scheme.is_none_or(|scheme| scheme.eq_ignore_ascii_case(request_url.scheme()));
    if same_scheme {
        parsed_port.is_none_or(|port| Some(port) == request_url.port_or_known_default())
    } else {
        raw_port.is_none() || parsed_port == request_url.port_or_known_default()
    }
}

fn encode_segments(segments: &[String], trailing_slash: bool) -> String {
    if segments.is_empty() {
        return "/".to_owned();
    }
    let mut out = String::new();
    for segment in segments {
        out.push('/');
        out.push_str(&utf8_percent_encode(segment, PATH_SEGMENT_ENCODE_SET).to_string());
    }
    if trailing_slash {
        out.push('/');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_self_same_named_child_encoded_and_traversal_hrefs() {
        let base = Url::parse("http://dav.example:8080/root/sub/").expect("valid url");
        let requested = vec!["root".to_owned(), "sub".to_owned()];

        assert_eq!(
            classify_href("/root/sub/", &base, &requested),
            HrefRelation::SelfEntry
        );
        assert_eq!(
            classify_href("/root/sub", &base, &requested),
            HrefRelation::SelfEntry
        );
        assert_eq!(
            classify_href("http://dav.example:8080/root/sub/", &base, &requested),
            HrefRelation::SelfEntry
        );
        assert_eq!(
            classify_href("/root/sub/sub", &base, &requested),
            HrefRelation::Child("sub".to_owned())
        );
        assert_eq!(
            classify_href("/root/sub/sub/", &base, &requested),
            HrefRelation::Child("sub".to_owned())
        );
        assert_eq!(
            classify_href("/root/sub/hello%20world+1%25.txt", &base, &requested),
            HrefRelation::Child("hello world+1%.txt".to_owned())
        );
        assert_eq!(
            classify_href("/root/sub/../evil", &base, &requested),
            HrefRelation::Other
        );
        assert_eq!(
            classify_href("/root/sub/..%2Fevil", &base, &requested),
            HrefRelation::Other
        );
        assert_eq!(
            classify_href("../evil", &base, &requested),
            HrefRelation::Other
        );
        assert_eq!(
            classify_href("http://other.example/root/sub/file.txt", &base, &requested),
            HrefRelation::Other
        );
    }

    #[test]
    fn builds_ipv6_base_url_without_credentials() {
        let uri = RemoteUri::parse("davs://alice@[2001:db8::1]:8443/My%20Files").expect("uri");
        let (url, segments, https_only) = base_url_from_remote(&uri).expect("base url");
        assert!(https_only);
        assert_eq!(segments, vec!["My Files"]);
        assert_eq!(url.as_str(), "https://[2001:db8::1]:8443/My%20Files/");
    }
}
