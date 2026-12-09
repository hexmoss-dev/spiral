use std::io::Read;

use jiff::civil::DateTime;
use jiff::fmt::rfc2822::DateTimeParser;
use jiff::tz::Offset;
use quick_xml::Writer;
use quick_xml::events::{BytesDecl, BytesEnd, BytesStart, Event};
use roxmltree::{Document, Node, ParsingOptions};
use spiral_vfs_fuse::{NodeKind, Timestamp, VfsError, VfsResult};

pub const DAV_NAMESPACE: &str = "DAV:";
pub const MAX_PROPFIND_BYTES: usize = 16 * 1024 * 1024;

const PROPFIND_PROPERTIES: [&str; 8] = [
    "d:displayname",
    "d:resourcetype",
    "d:getcontentlength",
    "d:getlastmodified",
    "d:getetag",
    "d:creationdate",
    "d:quota-available-bytes",
    "d:quota-used-bytes",
];

const OBSOLETE_HTTP_DATE_FORMATS: [&str; 6] = [
    "%A, %d-%b-%y %H:%M:%S GMT",
    "%A, %d-%b-%y %H:%M:%S UTC",
    "%a, %d-%b-%y %H:%M:%S GMT",
    "%a, %d-%b-%y %H:%M:%S UTC",
    "%a %b %e %H:%M:%S %Y",
    "%a %b %d %H:%M:%S %Y",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DavResource {
    pub(crate) href: String,
    pub(crate) kind: NodeKind,
    pub(crate) size: u64,
    pub(crate) mtime: Timestamp,
    pub(crate) ctime: Timestamp,
    pub(crate) quota_available: Option<u64>,
    pub(crate) quota_used: Option<u64>,
}

pub(crate) fn build_propfind_body() -> VfsResult<Vec<u8>> {
    let mut writer = Writer::new(Vec::new());
    let map_err =
        |err: std::io::Error| VfsError::Io(format!("failed to build PROPFIND XML: {err}"));
    writer
        .write_event(Event::Decl(BytesDecl::new("1.0", Some("utf-8"), None)))
        .map_err(map_err)?;
    let mut root = BytesStart::new("d:propfind");
    root.push_attribute(("xmlns:d", DAV_NAMESPACE));
    writer.write_event(Event::Start(root)).map_err(map_err)?;
    writer
        .write_event(Event::Start(BytesStart::new("d:prop")))
        .map_err(map_err)?;
    for property in PROPFIND_PROPERTIES {
        writer
            .write_event(Event::Empty(BytesStart::new(property)))
            .map_err(map_err)?;
    }
    writer
        .write_event(Event::End(BytesEnd::new("d:prop")))
        .map_err(map_err)?;
    writer
        .write_event(Event::End(BytesEnd::new("d:propfind")))
        .map_err(map_err)?;
    Ok(writer.into_inner())
}

pub(crate) fn read_capped_body(reader: impl Read, limit: usize) -> VfsResult<Vec<u8>> {
    let cap = u64::try_from(limit)
        .unwrap_or(u64::MAX - 1)
        .saturating_add(1);
    let mut buffer = Vec::new();
    reader
        .take(cap)
        .read_to_end(&mut buffer)
        .map_err(|err| VfsError::Io(format!("failed reading PROPFIND response body: {err}")))?;
    if buffer.len() > limit {
        return Err(VfsError::Io(format!(
            "PROPFIND response exceeds maximum size of {limit} bytes"
        )));
    }
    Ok(buffer)
}

pub(crate) fn parse_multistatus(bytes: &[u8]) -> VfsResult<Vec<DavResource>> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| VfsError::Io("WebDAV multistatus response is not valid UTF-8".to_owned()))?;
    let options = ParsingOptions {
        allow_dtd: false,
        ..ParsingOptions::default()
    };
    let doc = Document::parse_with_options(text, options)
        .map_err(|err| VfsError::Io(format!("invalid WebDAV multistatus XML: {err}")))?;
    let root = doc.root_element();
    if !is_dav(root, "multistatus") {
        return Err(VfsError::Io(
            "WebDAV XML response root is not DAV:multistatus".to_owned(),
        ));
    }
    Ok(root
        .children()
        .filter(|node| is_dav(*node, "response"))
        .filter_map(parse_response)
        .collect())
}

fn parse_response(node: Node<'_, '_>) -> Option<DavResource> {
    let href = node
        .children()
        .find(|child| is_dav(*child, "href"))?
        .text()?
        .trim();
    if href.is_empty() {
        return None;
    }
    let mut resource = DavResource {
        href: href.to_owned(),
        kind: NodeKind::File,
        size: 0,
        mtime: Timestamp::default(),
        ctime: Timestamp::default(),
        quota_available: None,
        quota_used: None,
    };
    let mut has_ok_propstat = false;
    let mut has_ctime = false;
    for propstat in node.children().filter(|child| is_dav(*child, "propstat")) {
        if !propstat_is_ok(propstat) {
            continue;
        }
        has_ok_propstat = true;
        if let Some(prop) = propstat.children().find(|child| is_dav(*child, "prop")) {
            apply_properties(prop, &mut resource, &mut has_ctime);
        }
    }
    if !has_ok_propstat {
        return None;
    }
    if !has_ctime {
        resource.ctime = resource.mtime;
    }
    Some(resource)
}

fn propstat_is_ok(propstat: Node<'_, '_>) -> bool {
    let Some(status_text) = propstat
        .children()
        .find(|child| is_dav(*child, "status"))
        .and_then(|node| node.text())
    else {
        return false;
    };
    status_text
        .split_ascii_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .is_some_and(|code| (200..300).contains(&code))
}

fn apply_properties(prop: Node<'_, '_>, resource: &mut DavResource, has_ctime: &mut bool) {
    for field in prop.children().filter(Node::is_element) {
        if field.tag_name().namespace() != Some(DAV_NAMESPACE) {
            continue;
        }
        match field.tag_name().name() {
            "resourcetype" => {
                if field.children().any(|child| is_dav(child, "collection")) {
                    resource.kind = NodeKind::Directory;
                }
            }
            "getcontentlength" => {
                if let Some(size) = parse_u64_text(field) {
                    resource.size = size;
                }
            }
            "getlastmodified" => {
                if let Some(ts) = field.text().and_then(parse_http_date) {
                    resource.mtime = ts;
                }
            }
            "creationdate" => {
                if let Some(ts) = field.text().and_then(parse_rfc3339) {
                    resource.ctime = ts;
                    *has_ctime = true;
                }
            }
            "quota-available-bytes" => resource.quota_available = parse_u64_text(field),
            "quota-used-bytes" => resource.quota_used = parse_u64_text(field),
            _ => {}
        }
    }
}

fn parse_u64_text(node: Node<'_, '_>) -> Option<u64> {
    node.text()?.trim().parse::<u64>().ok()
}

fn is_dav(node: Node<'_, '_>, local: &str) -> bool {
    node.is_element()
        && node.tag_name().namespace() == Some(DAV_NAMESPACE)
        && node.tag_name().name() == local
}

fn parse_rfc3339(raw: &str) -> Option<Timestamp> {
    let parsed: jiff::Timestamp = raw.trim().parse().ok()?;
    Some(jiff_to_timestamp(parsed))
}

fn parse_http_date(raw: &str) -> Option<Timestamp> {
    let trimmed = raw.trim();
    if let Ok(parsed) = DateTimeParser::new()
        .relaxed_weekday(true)
        .parse_timestamp(trimmed)
    {
        return Some(jiff_to_timestamp(parsed));
    }
    for pattern in OBSOLETE_HTTP_DATE_FORMATS {
        if let Ok(civil) = DateTime::strptime(pattern, trimmed)
            && let Ok(parsed) = Offset::UTC.to_timestamp(civil)
        {
            return Some(jiff_to_timestamp(parsed));
        }
    }
    None
}

fn jiff_to_timestamp(ts: jiff::Timestamp) -> Timestamp {
    let secs = ts.as_second();
    let subsec = ts.subsec_nanosecond();
    if subsec < 0 {
        Timestamp::new(
            secs.saturating_sub(1),
            (1_000_000_000 + subsec).cast_unsigned(),
        )
    } else {
        Timestamp::new(secs, subsec.cast_unsigned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_dates_and_rfc3339_timestamps() {
        let expected = Timestamp::new(784_111_777, 0);
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(expected)
        );
        assert_eq!(
            parse_http_date("Sunday, 06-Nov-94 08:49:37 GMT"),
            Some(expected)
        );
        assert_eq!(parse_http_date("Sun Nov  6 08:49:37 1994"), Some(expected));
        assert_eq!(parse_rfc3339("1994-11-06T08:49:37Z"), Some(expected));
    }

    #[test]
    fn refuses_dtd_and_ignores_non_2xx_propstats() {
        let with_dtd =
            br#"<?xml version="1.0"?><!DOCTYPE a [<!ENTITY x "boom">]><multistatus xmlns="DAV:"/>"#;
        assert!(parse_multistatus(with_dtd).is_err());

        let xml = br#"<?xml version="1.0"?>
        <x:multistatus xmlns:x="DAV:">
          <x:response>
            <x:href>/file.bin</x:href>
            <x:propstat>
              <x:prop><x:getcontentlength>42</x:getcontentlength></x:prop>
              <x:status>HTTP/1.1 200 OK</x:status>
            </x:propstat>
            <x:propstat>
              <x:prop><x:getcontentlength>9999</x:getcontentlength><x:quota-available-bytes/></x:prop>
              <x:status>HTTP/1.1 404 Not Found</x:status>
            </x:propstat>
          </x:response>
        </x:multistatus>"#;
        let parsed = parse_multistatus(xml).expect("valid multistatus");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].size, 42);
        assert_eq!(parsed[0].quota_available, None);
    }

    #[test]
    fn enforces_propfind_body_cap() {
        let exact = vec![b'a'; 16];
        assert_eq!(
            read_capped_body(exact.as_slice(), 16)
                .expect("within cap")
                .len(),
            16
        );
        let over = vec![b'a'; 17];
        assert!(read_capped_body(over.as_slice(), 16).is_err());
    }
}
