use std::cmp::Ordering as CmpOrdering;
use std::collections::HashSet;
use std::path::Path;

use crate::entry::FileEntry;
use crate::enums::SortKey;
use crate::sort;

use super::{SearchMatch, SearchQuery};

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
