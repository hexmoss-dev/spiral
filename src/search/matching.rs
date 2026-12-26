use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use jiff::Timestamp;
use meridian_desktop::mime::Database as MimeDb;

use crate::entry::{self, FileEntry};

use super::SearchKind;

/// Files bigger than this are not read for content matches.
pub(super) const CONTENT_LIMIT: u64 = 10 << 20;
/// Chunk size for incremental content reads with cancellation checks.
pub(super) const READ_CHUNK: usize = 64 * 1024;
/// Retained capacity ceiling on the reusable content buffer across files.
const SCRATCH_CAP_LIMIT: usize = 1 << 20;

pub(super) fn matches_since(modified: Option<Timestamp>, since: Option<Timestamp>) -> bool {
    since.is_none_or(|cutoff| modified.is_some_and(|m| m >= cutoff))
}

pub(super) fn name_matches(entry: &FileEntry, needle_lower: &str) -> bool {
    contains_folded(&entry.display_name, needle_lower)
        || (entry.name != entry.display_name && contains_folded(&entry.name, needle_lower))
}

fn contains_folded(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.is_ascii() {
        needle_lower.is_ascii()
            && ascii_contains_folded(haystack.as_bytes(), needle_lower.as_bytes())
    } else {
        haystack.to_lowercase().contains(needle_lower)
    }
}

pub(super) fn contains_folded_buf(
    haystack: &str,
    needle_lower: &str,
    fold_buf: &mut String,
) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.is_ascii() {
        return needle_lower.is_ascii()
            && ascii_contains_folded(haystack.as_bytes(), needle_lower.as_bytes());
    }
    fold_buf.clear();
    for ch in haystack.chars() {
        if ch.is_ascii() {
            fold_buf.push(ch.to_ascii_lowercase());
        } else {
            for lower in ch.to_lowercase() {
                fold_buf.push(lower);
            }
        }
    }
    fold_buf.contains(needle_lower)
}

fn ascii_contains_folded(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let Some(&first) = needle_lower.first() else {
        return true;
    };
    if haystack.len() < needle_lower.len() {
        return false;
    }
    let upper = first.to_ascii_uppercase();
    let end = haystack.len() - needle_lower.len();
    for i in 0..=end {
        let b = haystack[i];
        if (b == first || b == upper)
            && haystack[i + 1..i + needle_lower.len()].eq_ignore_ascii_case(&needle_lower[1..])
        {
            return true;
        }
    }
    false
}

pub(super) fn matches_kind(entry: &FileEntry, kind: SearchKind) -> bool {
    matches_kind_with(entry, kind, &entry::mime_db())
}

pub(super) fn matches_kind_with(entry: &FileEntry, kind: SearchKind, db: &MimeDb) -> bool {
    matches_mime_kind(&entry.mime_type, entry.is_dir, kind, db)
}

pub(super) fn matches_mime_kind(
    mime_type: &str,
    is_dir: bool,
    kind: SearchKind,
    db: &MimeDb,
) -> bool {
    let is = |of: &str| db.is_a(mime_type, of);
    match kind {
        SearchKind::Any => true,
        SearchKind::Folders => is_dir,
        SearchKind::Images => is("image/*"),
        SearchKind::Audio => is("audio/*"),
        SearchKind::Videos => is("video/*"),
        SearchKind::Pdf => is("application/pdf"),
        SearchKind::Text => is("text/plain"),
        SearchKind::Spreadsheets => [
            "application/vnd.ms-excel",
            "application/vnd.oasis.opendocument.spreadsheet",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            "application/x-gnumeric",
            "application/vnd.sun.xml.calc",
            "text/csv",
        ]
        .into_iter()
        .any(is),
        SearchKind::Documents => [
            "application/pdf",
            "application/rtf",
            "application/msword",
            "application/vnd.oasis.opendocument.text",
            "application/vnd.oasis.opendocument.presentation",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            "application/vnd.ms-powerpoint",
            "application/vnd.sun.xml.writer",
            "application/x-abiword",
            "application/epub+zip",
        ]
        .into_iter()
        .any(is),
    }
}

fn content_contains_ascii_stream(
    mut limited: std::io::Take<fs::File>,
    needle_lower: &[u8],
    cancel: &AtomicBool,
    buf: &mut Vec<u8>,
    chunk: &mut [u8],
) -> bool {
    let overlap = needle_lower.len().saturating_sub(1);
    buf.clear();
    let mut matched = false;
    let mut first_chunk = true;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        match limited.read(chunk) {
            Ok(0) => return matched,
            Ok(n) => {
                let data = &chunk[..n];
                if data.contains(&0) {
                    return false;
                }
                buf.extend_from_slice(data);
                if ascii_contains_folded(buf, needle_lower) {
                    matched = true;
                    // Return early once a full 64 KiB sniff chunk has been verified NUL-free.
                    if !first_chunk || n == chunk.len() {
                        return true;
                    }
                }
                first_chunk = false;
                if overlap == 0 {
                    buf.clear();
                } else if buf.len() > overlap {
                    let drop_len = buf.len() - overlap;
                    buf.copy_within(drop_len.., 0);
                    buf.truncate(overlap);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
}

pub(super) fn content_contains_buf(
    path: &Path,
    needle_lower: &str,
    cancel: &AtomicBool,
    buf: &mut Vec<u8>,
    chunk: &mut [u8],
) -> bool {
    use std::os::unix::fs::OpenOptionsExt;

    let Ok(file) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
    else {
        return false;
    };
    if !file.metadata().is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let limited = file.take(CONTENT_LIMIT);
    if needle_lower.is_ascii() {
        return content_contains_ascii_stream(limited, needle_lower.as_bytes(), cancel, buf, chunk);
    }
    buf.clear();
    let mut limited = limited;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        match limited.read(chunk) {
            Ok(0) => break,
            Ok(n) => {
                if chunk[..n].contains(&0) {
                    return false;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
    let matched = String::from_utf8_lossy(buf)
        .to_lowercase()
        .contains(needle_lower);
    if buf.capacity() > SCRATCH_CAP_LIMIT {
        buf.clear();
        buf.shrink_to(SCRATCH_CAP_LIMIT);
    }
    matched
}

#[cfg(test)]
pub(super) fn content_contains(path: &Path, needle_lower: &str) -> bool {
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; READ_CHUNK];
    content_contains_buf(
        path,
        needle_lower,
        &AtomicBool::new(false),
        &mut buf,
        &mut chunk,
    )
}
