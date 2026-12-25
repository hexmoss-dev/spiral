//! Recursive filename and text-content search with kind and date filters.

mod matching;
mod rank;
mod walk;

#[cfg(test)]
use std::fs;
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use jiff::{Span, Timestamp, tz::TimeZone};

use crate::entry::FileEntry;
#[cfg(test)]
use crate::enums::SortKey;
#[cfg(test)]
use matching::{READ_CHUNK, content_contains, content_contains_buf};
use matching::{matches_kind, matches_since, name_matches};

pub use rank::{merge_results, sort_results};
pub use walk::run;

#[derive(Debug)]
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Cancellation handle that sets its worker flag when explicitly canceled
/// or when every UI holder is dropped.
#[derive(Debug, Clone)]
pub struct CancelGuard(Arc<CancelOnDrop>);

impl Default for CancelGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelGuard {
    pub fn new() -> Self {
        Self(Arc::new(CancelOnDrop(Arc::new(AtomicBool::new(false)))))
    }

    pub fn cancel(&self) {
        self.0.0.store(true, Ordering::Relaxed);
    }

    pub fn is_canceled(&self) -> bool {
        self.0.0.load(Ordering::Relaxed)
    }

    pub fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0.0)
    }
}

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
    pub(super) fn since(self) -> Option<Timestamp> {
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
            && matches_since(entry.modified, self.date.since())
            && (needle.is_empty() || name_matches(entry, &needle))
    }
}

/// How long typing has to pause before a search starts, so it does not
/// start a walk per key.
pub(crate) const SEARCH_WAIT: Duration = Duration::from_millis(50);
/// How long a search holds what it finds before handing it over, after the
/// first, so a walk finding thousands is not a redraw for each folder.
const SEARCH_HANDOVER: Duration = Duration::from_millis(50);
/// Maximum buffered batches between the walker thread and the main loop.
const CHANNEL_CAPACITY: usize = 8;
/// Maximum hits buffered before forcing an incremental flush.
const MAX_BATCH_HITS: usize = 256;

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
        let (hits, arrived) = async_channel::bounded::<Vec<FileEntry>>(CHANNEL_CAPACITY);
        let walk_cancel = Arc::clone(&cancel);
        let walk = blocking::unblock(move || {
            let mut held = Vec::new();
            let mut handed: Option<Instant> = None;
            run(&root, &query, &walk_cancel, |batch| {
                held.extend(batch);
                if handed.is_none_or(|at| at.elapsed() >= SEARCH_HANDOVER)
                    || held.len() >= MAX_BATCH_HITS
                {
                    let _ = hits.send_blocking(std::mem::take(&mut held));
                    handed = Some(Instant::now());
                }
            });
            if !held.is_empty() && !walk_cancel.load(Ordering::Relaxed) {
                let _ = hits.send_blocking(held);
            }
        });
        while let Ok(entries) = arrived.recv().await {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            found(entries, false);
        }
        walk.await;
        if !cancel.load(Ordering::Relaxed) {
            found(Vec::new(), true);
        }
    })
    .detach();
}

#[cfg(test)]
mod tests;
