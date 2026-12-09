//! Recursive filename and text-content search with kind and date filters.

use std::collections::VecDeque;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use jiff::{Span, Timestamp, tz::TimeZone};

use crate::file_utils::{self, FileEntry};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchKind {
    #[default]
    Any,
    Folders,
    Documents,
    Images,
    Audio,
    Videos,
    Pdf,
    Text,
    Spreadsheets,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchDate {
    #[default]
    Any,
    Today,
    Yesterday,
    LastWeek,
    LastMonth,
    LastYear,
}

impl SearchDate {
    /// The start of the first day a file has to be changed on or after.
    fn since(self) -> Option<Timestamp> {
        let days = match self {
            Self::Any => return None,
            Self::Today => 0,
            Self::Yesterday => 1,
            Self::LastWeek => 7,
            Self::LastMonth => 30,
            Self::LastYear => 365,
        };
        let midnight = (Timestamp::now().to_zoned_datetime(TimeZone::system()))
            .start_of_day()
            .ok()?;
        Some(
            midnight
                .checked_sub(Span::new().days(days))
                .ok()?
                .timestamp(),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchMatch {
    #[default]
    Name,
    Both,
    Content,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchQuery {
    pub text: String,
    pub kind: SearchKind,
    pub date: SearchDate,
    pub match_mode: SearchMatch,
    pub show_hidden: bool,
    pub recursive: bool,
}

impl SearchQuery {
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.kind == SearchKind::Any && self.date == SearchDate::Any
    }

    /// Whether `entry` passes the kind and date filters and its name holds
    /// the words, without reading its contents.
    pub fn matches_name(&self, entry: &FileEntry) -> bool {
        let needle = self.text.trim().to_lowercase();
        matches_kind(entry, self.kind)
            && self
                .date
                .since()
                .is_none_or(|since| entry.modified.is_some_and(|m| m >= since))
            && entry.display_name.to_lowercase().contains(&needle)
    }
}

/// How long typing has to pause before a search starts, so it does not
/// start a walk per key.
pub(crate) const SEARCH_WAIT: Duration = Duration::from_millis(150);
/// How long a search holds what it finds before handing it over, after the
/// first, so a walk finding thousands is not a redraw for each folder.
const SEARCH_HANDOVER: Duration = Duration::from_millis(100);

/// Searches `root` for `query` off the main thread once typing has paused,
/// telling `found` on the main loop what it finds in batches, and with
/// `true` once the walk ends; nothing more once `cancel` is set.
pub(crate) fn start(
    root: PathBuf,
    query: SearchQuery,
    cancel: Arc<AtomicBool>,
    found: impl Fn(Vec<FileEntry>, bool) + 'static,
) {
    meridian_loop::Task::start(async move {
        meridian_loop::sleep(SEARCH_WAIT).await;
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let (hits, arrived) = async_channel::bounded::<Vec<FileEntry>>(4);
        let walk = blocking::unblock(move || {
            let mut held = Vec::new();
            let mut handed: Option<Instant> = None;
            run(&root, &query, &cancel, |batch| {
                held.extend(batch);
                if handed.is_none_or(|at| at.elapsed() >= SEARCH_HANDOVER) {
                    let _ = hits.send_blocking(std::mem::take(&mut held));
                    handed = Some(Instant::now());
                }
            });
            if !held.is_empty() {
                let _ = hits.send_blocking(held);
            }
        });
        while let Ok(entries) = arrived.recv().await {
            found(entries, false);
        }
        walk.await;
        found(Vec::new(), true);
    })
    .detach();
}

/// Files bigger than this are not read for content matches.
const CONTENT_LIMIT: u64 = 10 << 20;
/// How many directory entries are looked at between hands-over of what
/// they matched.
const BATCH: usize = 64;

/// Walks `root` breadth-first and hands what matches to `found` in
/// batches, until the walk ends or `cancel` is set. Folders linked to are
/// found but not entered.
pub fn run(
    root: &Path,
    query: &SearchQuery,
    cancel: &AtomicBool,
    mut found: impl FnMut(Vec<FileEntry>),
) {
    let needle = query.text.trim().to_lowercase();
    let since = query.date.since();
    let read_tags = crate::prefs::use_tags();
    let mut queue = VecDeque::from([root.to_path_buf()]);
    while let Some(dir) = queue.pop_front() {
        let Ok(read) = fs::read_dir(&dir) else {
            continue;
        };
        let mut read = read.flatten().peekable();
        while read.peek().is_some() {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let mut hits = Vec::new();
            for item in read.by_ref().take(BATCH) {
                let name = item.file_name().to_string_lossy().into_owned();
                if !query.show_hidden && name.starts_with('.') {
                    continue;
                }
                let path = item.path();
                if query.recursive && item.file_type().is_ok_and(|t| t.is_dir()) {
                    queue.push_back(path.clone());
                }
                if query.match_mode == SearchMatch::Name && !name.to_lowercase().contains(&needle) {
                    continue;
                }
                let Some(entry) = file_utils::inspect_path(&path, read_tags) else {
                    continue;
                };
                if !matches_kind(&entry, query.kind)
                    || since.is_some_and(|since| entry.modified.is_none_or(|m| m < since))
                {
                    continue;
                }
                let by_name = query.match_mode != SearchMatch::Content
                    && entry.display_name.to_lowercase().contains(&needle);
                let hit = by_name
                    || (query.match_mode != SearchMatch::Name
                        && readable(&entry)
                        && content_contains(&path, &needle));
                if hit {
                    hits.push(entry);
                }
            }
            if !hits.is_empty() {
                found(hits);
            }
        }
    }
}

fn matches_kind(entry: &FileEntry, kind: SearchKind) -> bool {
    let db = file_utils::mime_db();
    let is = |of: &str| db.is_a(&entry.mime_type, of);
    match kind {
        SearchKind::Any => true,
        SearchKind::Folders => entry.is_dir,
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

/// Text files of a sane size are worth reading for a content match.
fn readable(entry: &FileEntry) -> bool {
    !entry.is_dir
        && entry.size <= CONTENT_LIMIT
        && file_utils::mime_db().is_a(&entry.mime_type, "text/plain")
}

fn content_contains(path: &Path, needle_lower: &str) -> bool {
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
    let mut buf = Vec::new();
    if file.take(CONTENT_LIMIT).read_to_end(&mut buf).is_err() {
        return false;
    }
    String::from_utf8_lossy(&buf)
        .to_lowercase()
        .contains(needle_lower)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searches_recursively_by_name_and_content() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(dir.path().join("alpha.txt"), "hello world").unwrap();
        fs::write(sub.join("beta.txt"), "secret needle inside").unwrap();

        let cancel = AtomicBool::new(false);
        let q = SearchQuery {
            text: "needle".into(),
            match_mode: SearchMatch::Content,
            recursive: true,
            ..SearchQuery::default()
        };
        let mut found = Vec::new();
        run(dir.path(), &q, &cancel, |hits| found.extend(hits));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "beta.txt");
    }

    /// A link is found as what it points to, and a linked folder is a hit
    /// without what is in it being found a second time.
    #[test]
    fn a_link_is_found_as_what_it_points_to() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("inside")).unwrap();
        fs::write(dir.path().join("inside/note.txt"), "words").unwrap();
        std::os::unix::fs::symlink("inside/note.txt", dir.path().join("note-link.txt")).unwrap();
        std::os::unix::fs::symlink("inside", dir.path().join("note-folder")).unwrap();
        let q = SearchQuery {
            text: "note".into(),
            recursive: true,
            ..SearchQuery::default()
        };
        let mut found = Vec::new();
        run(dir.path(), &q, &AtomicBool::new(false), |hits| {
            found.extend(hits);
        });
        let mut names: Vec<&str> = found.iter().map(|e| e.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["note-folder", "note-link.txt", "note.txt"]);
        let named = |name: &str| found.iter().find(|e| e.name == name).unwrap();
        assert_eq!(
            named("note-link.txt").mime_type,
            named("note.txt").mime_type
        );
        assert!(named("note-folder").is_dir);
    }

    /// Kinds go by what a type is a kind of, and only text is read for
    /// contents.
    #[test]
    fn kinds_and_contents_go_by_the_type() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("table.csv"), "a,b").unwrap();
        fs::write(dir.path().join("notes.txt"), "a,b").unwrap();
        fs::write(
            dir.path().join("blob.bin"),
            [0u8, 159, 146, 150, b'a', b',', b'b'],
        )
        .unwrap();
        let found = |q: SearchQuery| {
            let mut names = Vec::new();
            run(dir.path(), &q, &AtomicBool::new(false), |hits| {
                names.extend(hits.into_iter().map(|e| e.name));
            });
            names.sort();
            names
        };
        let sheets = SearchQuery {
            kind: SearchKind::Spreadsheets,
            ..SearchQuery::default()
        };
        assert_eq!(found(sheets), ["table.csv"]);
        let text = SearchQuery {
            kind: SearchKind::Text,
            ..SearchQuery::default()
        };
        assert_eq!(found(text), ["notes.txt", "table.csv"]);
        let inside = SearchQuery {
            text: "a,b".into(),
            match_mode: SearchMatch::Content,
            ..SearchQuery::default()
        };
        assert_eq!(found(inside), ["notes.txt", "table.csv"]);
    }

    #[test]
    fn content_search_skips_named_pipes_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("stream.txt");
        let cname = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `cname` is a valid NUL-terminated path in our temporary directory.
        assert_eq!(unsafe { libc::mkfifo(cname.as_ptr(), 0o600) }, 0);
        assert!(!content_contains(&fifo, "needle"));
    }
}
