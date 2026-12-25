//! Recursive filename and text-content search with kind and date filters.

use std::cmp::Ordering as CmpOrdering;
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use jiff::{Span, Timestamp, tz::TimeZone};
use meridian_desktop::mime::Database as MimeDb;

use crate::entry::{self, FileEntry};
use crate::enums::SortKey;
use crate::sort;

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
            && matches_since(entry.modified, self.date.since())
            && (needle.is_empty() || name_matches(entry, &needle))
    }
}

#[derive(Clone, Copy)]
struct RankOptions {
    sort_key: SortKey,
    sort_reversed: bool,
    folders_first: bool,
}

struct EntryRankKey {
    depth: usize,
    match_rank: u8,
    type_desc: Option<String>,
}

fn build_rank_keys(
    entries: &[FileEntry],
    root: Option<&Path>,
    needle: &str,
    rank_names: bool,
    sort_key: SortKey,
) -> Vec<EntryRankKey> {
    let type_descs =
        (sort_key == SortKey::Type).then(|| sort::precompute_type_descriptions(entries));
    entries
        .iter()
        .enumerate()
        .map(|(idx, entry)| EntryRankKey {
            depth: entry_depth(&entry.path, root),
            match_rank: if rank_names {
                entry_match_rank(entry, needle)
            } else {
                0
            },
            type_desc: type_descs.as_ref().map(|descs| descs[idx].clone()),
        })
        .collect()
}

fn cmp_with_keys(
    a: &FileEntry,
    ka: &EntryRankKey,
    b: &FileEntry,
    kb: &EntryRankKey,
    opts: RankOptions,
) -> CmpOrdering {
    let depth_ord = ka.depth.cmp(&kb.depth);
    if depth_ord != CmpOrdering::Equal {
        return depth_ord;
    }
    let rank_ord = ka.match_rank.cmp(&kb.match_rank);
    if rank_ord != CmpOrdering::Equal {
        return rank_ord;
    }
    if opts.sort_key == SortKey::Type {
        if opts.folders_first && a.is_dir != b.is_dir {
            return if a.is_dir {
                CmpOrdering::Less
            } else {
                CmpOrdering::Greater
            };
        }
        let ord = ka
            .type_desc
            .as_deref()
            .cmp(&kb.type_desc.as_deref())
            .then_with(|| sort::natural_cmp(&a.display_name, &b.display_name));
        let ord = if opts.sort_reversed {
            ord.reverse()
        } else {
            ord
        };
        return ord.then_with(|| a.path.cmp(&b.path));
    }
    sort::cmp_entries(a, b, opts.sort_key, opts.sort_reversed, opts.folders_first)
}

fn cmp_entry_direct(
    a: &FileEntry,
    b: &FileEntry,
    root: Option<&Path>,
    needle: &str,
    rank_names: bool,
    opts: RankOptions,
) -> CmpOrdering {
    let depth_ord = entry_depth(&a.path, root).cmp(&entry_depth(&b.path, root));
    if depth_ord != CmpOrdering::Equal {
        return depth_ord;
    }
    if rank_names {
        let rank_ord = entry_match_rank(a, needle).cmp(&entry_match_rank(b, needle));
        if rank_ord != CmpOrdering::Equal {
            return rank_ord;
        }
    }
    sort::cmp_entries(a, b, opts.sort_key, opts.sort_reversed, opts.folders_first)
}

/// Ranks search results by directory depth relative to `root` first, then
/// filename match quality (`exact`, `stem`, `prefix`, `word-prefix`,
/// `substring`, `content-only`), breaking ties with the active view sort.
pub fn sort_results(
    entries: &mut [FileEntry],
    root: Option<&Path>,
    query: &SearchQuery,
    sort_key: SortKey,
    sort_reversed: bool,
    folders_first: bool,
) {
    if entries.len() < 2 {
        return;
    }
    let needle = query.text.trim().to_lowercase();
    let rank_names = !needle.is_empty() && query.match_mode != SearchMatch::Content;
    let opts = RankOptions {
        sort_key,
        sort_reversed,
        folders_first,
    };
    let keys = build_rank_keys(entries, root, &needle, rank_names, sort_key);
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_unstable_by(|&ia, &ib| {
        cmp_with_keys(&entries[ia], &keys[ia], &entries[ib], &keys[ib], opts)
    });
    sort::apply_permutation(entries, &order);
}

/// Deduplicates `incoming` against `results`, ranks `incoming`, and merges it
/// into already-ranked `results` without re-sorting shallower depths.
pub fn merge_results(
    results: &mut Vec<FileEntry>,
    incoming: Vec<FileEntry>,
    root: Option<&Path>,
    query: &SearchQuery,
    sort_key: SortKey,
    sort_reversed: bool,
    folders_first: bool,
) {
    if incoming.is_empty() {
        return;
    }
    let mut fresh = if results.is_empty() {
        incoming
    } else {
        let existing: HashSet<&Path> = results.iter().map(|e| e.path.as_path()).collect();
        incoming
            .into_iter()
            .filter(|e| !existing.contains(e.path.as_path()))
            .collect()
    };
    if fresh.is_empty() {
        return;
    }
    sort_results(
        &mut fresh,
        root,
        query,
        sort_key,
        sort_reversed,
        folders_first,
    );
    fresh.dedup_by(|a, b| a.path == b.path);
    if results.is_empty() {
        *results = fresh;
        return;
    }
    let needle = query.text.trim().to_lowercase();
    let rank_names = !needle.is_empty() && query.match_mode != SearchMatch::Content;
    let opts = RankOptions {
        sort_key,
        sort_reversed,
        folders_first,
    };
    if let Some(last) = results.last()
        && cmp_entry_direct(last, &fresh[0], root, &needle, rank_names, opts)
            != CmpOrdering::Greater
    {
        results.extend(fresh);
        return;
    }
    let split = results.partition_point(|e| {
        cmp_entry_direct(e, &fresh[0], root, &needle, rank_names, opts) != CmpOrdering::Greater
    });
    let suffix: Vec<FileEntry> = results.drain(split..).collect();
    merge_sorted_into(results, suffix, fresh, root, &needle, rank_names, opts);
}

fn merge_sorted_into(
    results: &mut Vec<FileEntry>,
    suffix: Vec<FileEntry>,
    fresh: Vec<FileEntry>,
    root: Option<&Path>,
    needle: &str,
    rank_names: bool,
    opts: RankOptions,
) {
    let suffix_keys = build_rank_keys(&suffix, root, needle, rank_names, opts.sort_key);
    let fresh_keys = build_rank_keys(&fresh, root, needle, rank_names, opts.sort_key);
    results.reserve(suffix.len() + fresh.len());
    let (mut si, mut fi) = (0usize, 0usize);
    let mut suffix_iter = suffix.into_iter();
    let mut fresh_iter = fresh.into_iter();
    let mut next_s = suffix_iter.next();
    let mut next_f = fresh_iter.next();
    while let (Some(se), Some(fe)) = (next_s.as_ref(), next_f.as_ref()) {
        if cmp_with_keys(se, &suffix_keys[si], fe, &fresh_keys[fi], opts) == CmpOrdering::Greater {
            results.push(next_f.take().expect("checked Some"));
            fi += 1;
            next_f = fresh_iter.next();
        } else {
            results.push(next_s.take().expect("checked Some"));
            si += 1;
            next_s = suffix_iter.next();
        }
    }
    if let Some(se) = next_s {
        results.push(se);
        results.extend(suffix_iter);
    }
    if let Some(fe) = next_f {
        results.push(fe);
        results.extend(fresh_iter);
    }
}

fn entry_depth(path: &Path, root: Option<&Path>) -> usize {
    let Some(root) = root else {
        return 0;
    };
    match path.strip_prefix(root) {
        Ok(rel) => rel.components().count().saturating_sub(1),
        Err(_) => usize::MAX,
    }
}

fn entry_match_rank(entry: &FileEntry, needle_lower: &str) -> u8 {
    let rank = name_match_rank(&entry.display_name, needle_lower);
    if entry.name == entry.display_name {
        rank
    } else {
        rank.min(name_match_rank(&entry.name, needle_lower))
    }
}

fn name_match_rank(name: &str, needle_lower: &str) -> u8 {
    if name.is_ascii() {
        if needle_lower.is_ascii() {
            ascii_name_rank(name, needle_lower)
        } else {
            5
        }
    } else {
        unicode_name_rank(name, needle_lower)
    }
}

fn ascii_name_rank(name: &str, needle_lower: &str) -> u8 {
    if name.eq_ignore_ascii_case(needle_lower) {
        return 0;
    }
    if stem_of(name).is_some_and(|s| s.eq_ignore_ascii_case(needle_lower)) {
        return 1;
    }
    let (nb, qb) = (name.as_bytes(), needle_lower.as_bytes());
    if nb.len() < qb.len() {
        return 5;
    }
    if nb[..qb.len()].eq_ignore_ascii_case(qb) {
        return 2;
    }
    let Some(&first) = qb.first() else {
        return 0;
    };
    let upper = first.to_ascii_uppercase();
    let end = nb.len() - qb.len();
    let mut best = 5;
    for i in 1..=end {
        let b = nb[i];
        if (b == first || b == upper) && nb[i + 1..i + qb.len()].eq_ignore_ascii_case(&qb[1..]) {
            if !nb[i - 1].is_ascii_alphanumeric() {
                return 3;
            }
            best = 4;
        }
    }
    best
}

fn unicode_name_rank(name: &str, needle_lower: &str) -> u8 {
    let folded = name.to_lowercase();
    if folded == needle_lower {
        return 0;
    }
    if stem_of(&folded).is_some_and(|s| s == needle_lower) {
        return 1;
    }
    if folded.starts_with(needle_lower) {
        return 2;
    }
    let mut best = 5;
    for (idx, _) in folded.match_indices(needle_lower) {
        if folded[..idx]
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_alphanumeric())
        {
            return 3;
        }
        best = 4;
    }
    best
}

fn stem_of(name: &str) -> Option<&str> {
    let body = name.strip_prefix('.').unwrap_or(name);
    let (stem, _) = body.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    let stem = stem
        .strip_suffix(".tar")
        .or_else(|| stem.strip_suffix(".TAR"))
        .filter(|s| !s.is_empty())
        .unwrap_or(stem);
    let prefix_len = name.len() - body.len();
    Some(&name[..prefix_len + stem.len()])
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

/// Files bigger than this are not read for content matches.
const CONTENT_LIMIT: u64 = 10 << 20;
/// How many directory entries are matched between flushes below the root folder.
const BATCH: usize = 64;
/// Chunk size for incremental content reads with cancellation checks.
const READ_CHUNK: usize = 64 * 1024;
/// Retained capacity ceiling on the reusable content buffer across files.
const SCRATCH_CAP_LIMIT: usize = 1 << 20;

struct WalkContext<'a> {
    query: &'a SearchQuery,
    needle: String,
    since: Option<Timestamp>,
    read_tags: bool,
    mime_db: Arc<MimeDb>,
    xattrs: crate::disks::XattrScope,
    cancel: &'a AtomicBool,
    queue: VecDeque<(PathBuf, usize)>,
    fold_buf: String,
    scratch: Vec<u8>,
}

/// Walks `root` breadth-first and hands what matches to `found` in
/// batches, until the walk ends or `cancel` is set. Folders linked to are
/// found but not entered.
pub fn run(
    root: &Path,
    query: &SearchQuery,
    cancel: &AtomicBool,
    mut found: impl FnMut(Vec<FileEntry>),
) {
    let mut ctx = WalkContext {
        query,
        needle: query.text.trim().to_lowercase(),
        since: query.date.since(),
        read_tags: crate::prefs::use_tags(),
        mime_db: entry::mime_db(),
        xattrs: crate::disks::XattrScope::new(),
        cancel,
        queue: VecDeque::from([(root.to_path_buf(), 0usize)]),
        fold_buf: String::new(),
        scratch: Vec::new(),
    };
    while let Some((dir, depth)) = ctx.queue.pop_front() {
        if ctx.cancel.load(Ordering::Relaxed) {
            return;
        }
        scan_dir(&dir, depth, &mut ctx, &mut found);
    }
}

fn scan_dir(
    dir: &Path,
    depth: usize,
    ctx: &mut WalkContext<'_>,
    found: &mut impl FnMut(Vec<FileEntry>),
) {
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    let mut dir_access: Option<(bool, bool)> = None;
    let mut hits = Vec::new();
    let flush_limit = if depth == 0 { MAX_BATCH_HITS } else { BATCH };
    for item in read.flatten() {
        if ctx.cancel.load(Ordering::Relaxed) {
            return;
        }
        if let Some(entry) = inspect_hit(dir, depth, &item, &mut dir_access, ctx) {
            hits.push(entry);
            if hits.len() >= flush_limit {
                if ctx.cancel.load(Ordering::Relaxed) {
                    return;
                }
                found(std::mem::take(&mut hits));
            }
        }
    }
    if !hits.is_empty() && !ctx.cancel.load(Ordering::Relaxed) {
        found(hits);
    }
}

enum ExtMime {
    Reject,
    Unknown,
    Known(String),
}

enum HitMeta {
    Reject,
    Deferred,
    Resolved(Box<entry::ResolvedMeta>),
}

fn known_ext_mime(
    name: &str,
    file_type: fs::FileType,
    by_name: bool,
    ctx: &WalkContext<'_>,
) -> ExtMime {
    if !file_type.is_file() || (ctx.query.kind == SearchKind::Any && by_name) {
        return ExtMime::Unknown;
    }
    let mut by_ext = ctx.mime_db.by_name(name);
    if by_ext.len() != 1 {
        return ExtMime::Unknown;
    }
    let mime = by_ext.pop().expect("length checked");
    if !matches_mime_kind(&mime, false, ctx.query.kind, &ctx.mime_db) {
        return ExtMime::Reject;
    }
    if !by_name && !ctx.mime_db.is_a(&mime, "text/plain") {
        return ExtMime::Reject;
    }
    ExtMime::Known(mime)
}

fn check_hit_metadata(
    path: &Path,
    is_real_dir: bool,
    by_name: bool,
    known_mime: &mut Option<String>,
    ctx: &mut WalkContext<'_>,
) -> HitMeta {
    let mut resolved = None;
    if ctx.since.is_some() {
        let Some(pre) = entry::resolve_path_meta(path) else {
            return HitMeta::Reject;
        };
        let modified = pre
            .meta
            .modified()
            .ok()
            .and_then(|t| Timestamp::try_from(t).ok());
        if !matches_since(modified, ctx.since) {
            return HitMeta::Reject;
        }
        resolved = Some(pre);
    }
    if ctx.query.kind != SearchKind::Any && known_mime.is_none() && !is_real_dir {
        let mime = ctx.mime_db.guess_file(path);
        let is_dir_target = mime == meridian_desktop::mime::FOLDER;
        if !matches_mime_kind(&mime, is_dir_target, ctx.query.kind, &ctx.mime_db) {
            return HitMeta::Reject;
        }
        if !by_name && !ctx.mime_db.is_a(&mime, "text/plain") {
            return HitMeta::Reject;
        }
        *known_mime = Some(mime);
    }
    if !by_name
        && !matches_content_candidate(
            path,
            is_real_dir,
            resolved.as_ref(),
            known_mime.as_deref(),
            ctx,
        )
    {
        return HitMeta::Reject;
    }
    resolved.map_or(HitMeta::Deferred, |meta| HitMeta::Resolved(Box::new(meta)))
}

fn hit_dir_xattrs(
    dir: &Path,
    path: &Path,
    is_real_dir: bool,
    resolved: Option<&entry::ResolvedMeta>,
    dir_access: &mut Option<(bool, bool)>,
    ctx: &mut WalkContext<'_>,
) -> (bool, bool, Option<bool>) {
    let &mut (parent_writable, dir_xattrs) = dir_access.get_or_insert_with(|| {
        let writable = rustix::fs::access(dir, rustix::fs::Access::WRITE_OK).is_ok();
        let xattrs = ctx.xattrs.supports_xattrs(dir);
        (writable, xattrs)
    });
    let entry_dir_xattrs = if is_real_dir {
        use std::os::unix::fs::MetadataExt;
        let dev = resolved.map(|pre| pre.meta.dev());
        Some(match dev {
            Some(dev_id) => ctx.xattrs.supports_xattrs_with_dev(path, Some(dev_id)),
            None => ctx.xattrs.supports_xattrs(path),
        })
    } else {
        Some(dir_xattrs)
    };
    (parent_writable, dir_xattrs, entry_dir_xattrs)
}

fn inspect_hit(
    dir: &Path,
    depth: usize,
    item: &fs::DirEntry,
    dir_access: &mut Option<(bool, bool)>,
    ctx: &mut WalkContext<'_>,
) -> Option<FileEntry> {
    let raw_name = item.file_name();
    let name = raw_name.to_string_lossy();
    if (!ctx.query.show_hidden && name.starts_with('.'))
        || crate::ops::archive::is_work_folder_name(&name)
    {
        return None;
    }
    let file_type = item.file_type().ok()?;
    let is_real_dir = file_type.is_dir();
    if ctx.query.recursive && is_real_dir {
        ctx.queue.push_back((item.path(), depth + 1));
    }
    if !passes_early_dir_kind(ctx.query.kind, is_real_dir, file_type.is_symlink()) {
        return None;
    }
    let by_name = ctx.needle.is_empty()
        || (ctx.query.match_mode != SearchMatch::Content
            && contains_folded_buf(&name, &ctx.needle, &mut ctx.fold_buf));
    if ctx.query.match_mode == SearchMatch::Name && !by_name {
        return None;
    }
    let mut known_mime = match known_ext_mime(&name, file_type, by_name, ctx) {
        ExtMime::Reject => return None,
        ExtMime::Unknown => None,
        ExtMime::Known(mime) => Some(mime),
    };
    let path = item.path();
    let resolved = match check_hit_metadata(&path, is_real_dir, by_name, &mut known_mime, ctx) {
        HitMeta::Reject => return None,
        HitMeta::Deferred => None,
        HitMeta::Resolved(meta) => Some(*meta),
    };
    let (parent_writable, dir_xattrs, entry_dir_xattrs) =
        hit_dir_xattrs(dir, &path, is_real_dir, resolved.as_ref(), dir_access, ctx);
    let entry = entry::inspect_dir_entry_prechecked(
        &path,
        parent_writable,
        ctx.read_tags && dir_xattrs,
        entry_dir_xattrs,
        &ctx.mime_db,
        resolved,
        known_mime,
    )?;
    if !matches_kind_with(&entry, ctx.query.kind, &ctx.mime_db)
        || !matches_since(entry.modified, ctx.since)
    {
        return None;
    }
    Some(entry)
}

fn passes_early_dir_kind(kind: SearchKind, is_real_dir: bool, is_symlink: bool) -> bool {
    match kind {
        SearchKind::Any => true,
        SearchKind::Folders => is_real_dir || is_symlink,
        _ => !is_real_dir,
    }
}

fn matches_content_candidate(
    path: &Path,
    is_real_dir: bool,
    resolved: Option<&entry::ResolvedMeta>,
    known_mime: Option<&str>,
    ctx: &mut WalkContext<'_>,
) -> bool {
    if is_real_dir {
        return false;
    }
    let owned_meta;
    let meta = if let Some(pre) = resolved {
        if pre.is_broken_symlink {
            return false;
        }
        &pre.meta
    } else {
        let Ok(m) = fs::metadata(path) else {
            return false;
        };
        owned_meta = m;
        &owned_meta
    };
    if !meta.is_file() || meta.len() == 0 || meta.len() > CONTENT_LIMIT {
        return false;
    }
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| Timestamp::try_from(t).ok());
    if !matches_since(modified, ctx.since) {
        return false;
    }
    let guessed;
    let mime = if let Some(mime) = known_mime {
        mime
    } else {
        guessed = ctx.mime_db.guess_file(path);
        &guessed
    };
    if !matches_mime_kind(mime, false, ctx.query.kind, &ctx.mime_db)
        || !ctx.mime_db.is_a(mime, "text/plain")
    {
        return false;
    }
    content_contains_buf(path, &ctx.needle, ctx.cancel, &mut ctx.scratch)
}

fn matches_since(modified: Option<Timestamp>, since: Option<Timestamp>) -> bool {
    since.is_none_or(|cutoff| modified.is_some_and(|m| m >= cutoff))
}

fn name_matches(entry: &FileEntry, needle_lower: &str) -> bool {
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

fn contains_folded_buf(haystack: &str, needle_lower: &str, fold_buf: &mut String) -> bool {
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

fn matches_kind(entry: &FileEntry, kind: SearchKind) -> bool {
    matches_kind_with(entry, kind, &entry::mime_db())
}

fn matches_kind_with(entry: &FileEntry, kind: SearchKind, db: &MimeDb) -> bool {
    matches_mime_kind(&entry.mime_type, entry.is_dir, kind, db)
}

fn matches_mime_kind(mime_type: &str, is_dir: bool, kind: SearchKind, db: &MimeDb) -> bool {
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
) -> bool {
    let overlap = needle_lower.len().saturating_sub(1);
    let mut chunk = vec![0u8; READ_CHUNK];
    buf.clear();
    let mut matched = false;
    let mut first_chunk = true;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        match limited.read(&mut chunk) {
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
                    if !first_chunk || n == READ_CHUNK {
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

fn content_contains_buf(
    path: &Path,
    needle_lower: &str,
    cancel: &AtomicBool,
    buf: &mut Vec<u8>,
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
        return content_contains_ascii_stream(limited, needle_lower.as_bytes(), cancel, buf);
    }
    buf.clear();
    let mut limited = limited;
    let mut chunk = vec![0u8; READ_CHUNK];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        match limited.read(&mut chunk) {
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
fn content_contains(path: &Path, needle_lower: &str) -> bool {
    let mut buf = Vec::new();
    content_contains_buf(path, needle_lower, &AtomicBool::new(false), &mut buf)
}

#[cfg(test)]
mod tests;
