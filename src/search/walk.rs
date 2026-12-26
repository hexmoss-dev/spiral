use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use jiff::Timestamp;
use meridian_desktop::mime::Database as MimeDb;

use crate::entry::{self, FileEntry};

use super::matching::{
    CONTENT_LIMIT, READ_CHUNK, contains_folded_buf, content_contains_buf, matches_kind_with,
    matches_mime_kind, matches_since,
};
use super::{MAX_BATCH_HITS, SearchKind, SearchMatch, SearchQuery};

/// How many directory entries are matched between flushes below the root folder.
const BATCH: usize = 64;

struct WalkContext<'a> {
    query: &'a SearchQuery,
    needle: String,
    since: Option<Timestamp>,
    read_tags: bool,
    mime_db: Arc<MimeDb>,
    user_dirs: entry::UserDirsSnapshot,
    xattrs: crate::disks::XattrScope,
    cancel: &'a AtomicBool,
    queue: VecDeque<(PathBuf, usize)>,
    fold_buf: String,
    scratch: Vec<u8>,
    chunk: Vec<u8>,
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
        user_dirs: entry::user_dirs_snapshot(),
        xattrs: crate::disks::XattrScope::new(),
        cancel,
        queue: VecDeque::from([(root.to_path_buf(), 0usize)]),
        fold_buf: String::new(),
        scratch: Vec::new(),
        chunk: Vec::new(),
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
        Some(&ctx.user_dirs),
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
    if ctx.chunk.is_empty() {
        ctx.chunk.resize(READ_CHUNK, 0);
    }
    content_contains_buf(
        path,
        &ctx.needle,
        ctx.cancel,
        &mut ctx.scratch,
        &mut ctx.chunk,
    )
}
