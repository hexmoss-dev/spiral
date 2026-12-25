//! Natural string comparison and streaming merges for [`FileEntry`] lists.

use std::cmp::Ordering;
use std::collections::HashMap;

use crate::entry::FileEntry;
use crate::enums::SortKey;
use crate::format::mime_description;
use crate::tr;

/// Natural case-insensitive comparison so `file2` comes before `file10`.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0usize, 0usize);
    while i < ab.len() && j < bb.len() {
        let (ac, bc) = (ab[i], bb[j]);
        if ac.is_ascii_digit() && bc.is_ascii_digit() {
            let a0 = i;
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            let b0 = j;
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            let an = &ab[a0..i];
            let bn = &bb[b0..j];
            let at = an
                .iter()
                .position(|&c| c != b'0')
                .map_or(&[][..], |p| &an[p..]);
            let bt = bn
                .iter()
                .position(|&c| c != b'0')
                .map_or(&[][..], |p| &bn[p..]);
            let ord = at
                .len()
                .cmp(&bt.len())
                .then_with(|| at.cmp(bt))
                .then_with(|| an.len().cmp(&bn.len()));
            if ord != Ordering::Equal {
                return ord;
            }
        } else if ac.is_ascii() && bc.is_ascii() {
            let ord = ac.to_ascii_lowercase().cmp(&bc.to_ascii_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
            i += 1;
            j += 1;
        } else {
            let ach = a[i..].chars().next().unwrap_or_default();
            let bch = b[j..].chars().next().unwrap_or_default();
            let ord = ach.to_lowercase().cmp(bch.to_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
            i += ach.len_utf8();
            j += bch.len_utf8();
        }
    }
    if i < ab.len() {
        Ordering::Greater
    } else if j < bb.len() {
        Ordering::Less
    } else {
        a.cmp(b)
    }
}

pub fn cmp_entries(
    a: &FileEntry,
    b: &FileEntry,
    key: SortKey,
    reversed: bool,
    folders_first: bool,
) -> Ordering {
    if folders_first && a.is_dir != b.is_dir {
        return if a.is_dir {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let ord = match key {
        SortKey::Name => natural_cmp(&a.display_name, &b.display_name),
        SortKey::Size => a
            .size
            .cmp(&b.size)
            .then_with(|| natural_cmp(&a.display_name, &b.display_name)),
        SortKey::Type => a
            .type_description()
            .cmp(&b.type_description())
            .then_with(|| natural_cmp(&a.display_name, &b.display_name)),
        SortKey::Modified => a
            .modified
            .cmp(&b.modified)
            .then_with(|| natural_cmp(&a.display_name, &b.display_name)),
        SortKey::Trashed => a
            .trash_deleted
            .cmp(&b.trash_deleted)
            .then_with(|| natural_cmp(&a.display_name, &b.display_name)),
    };
    let ord = if reversed { ord.reverse() } else { ord };
    ord.then_with(|| a.path.cmp(&b.path))
}

pub(crate) fn precompute_type_descriptions(entries: &[FileEntry]) -> Vec<String> {
    let folder = tr!("folder");
    let broken = tr!("broken-link");
    let mut cache: HashMap<&str, String> = HashMap::new();
    entries
        .iter()
        .map(|entry| {
            if entry.is_dir {
                folder.clone()
            } else if entry.is_broken_symlink {
                broken.clone()
            } else {
                cache
                    .entry(entry.mime_type.as_str())
                    .or_insert_with(|| mime_description(&entry.mime_type))
                    .clone()
            }
        })
        .collect()
}

pub(crate) fn apply_permutation<T>(slice: &mut [T], order: &[usize]) {
    let mut placed = vec![false; order.len()];
    for start in 0..order.len() {
        if placed[start] || order[start] == start {
            placed[start] = true;
            continue;
        }
        let mut cur = start;
        while !placed[cur] {
            placed[cur] = true;
            let next = order[cur];
            if !placed[next] {
                slice.swap(cur, next);
            }
            cur = next;
        }
    }
}

fn cmp_type_precomputed(
    a: &FileEntry,
    a_type: &str,
    b: &FileEntry,
    b_type: &str,
    reversed: bool,
    folders_first: bool,
) -> Ordering {
    if folders_first && a.is_dir != b.is_dir {
        return if a.is_dir {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let ord = a_type
        .cmp(b_type)
        .then_with(|| natural_cmp(&a.display_name, &b.display_name));
    let ord = if reversed { ord.reverse() } else { ord };
    ord.then_with(|| a.path.cmp(&b.path))
}

pub fn sort_entries(entries: &mut [FileEntry], key: SortKey, reversed: bool, folders_first: bool) {
    if key != SortKey::Type || entries.len() < 2 {
        entries.sort_unstable_by(|a, b| cmp_entries(a, b, key, reversed, folders_first));
        return;
    }
    let types = precompute_type_descriptions(entries);
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_unstable_by(|&ia, &ib| {
        cmp_type_precomputed(
            &entries[ia],
            &types[ia],
            &entries[ib],
            &types[ib],
            reversed,
            folders_first,
        )
    });
    apply_permutation(entries, &order);
}

/// Merges `incoming` into an already-sorted `target` in `O(N + B)` time,
/// avoiding repeated full-list sorts during streaming directory loads.
pub fn merge_sorted_entries(
    target: &mut Vec<FileEntry>,
    incoming: Vec<FileEntry>,
    key: SortKey,
    reversed: bool,
    folders_first: bool,
) {
    if incoming.is_empty() {
        return;
    }
    if key == SortKey::Type {
        merge_sorted_by_type(target, incoming, reversed, folders_first);
    } else {
        merge_sorted_direct(target, incoming, key, reversed, folders_first);
    }
}

fn merge_two_sorted(
    target: &mut Vec<FileEntry>,
    suffix: Vec<FileEntry>,
    incoming: Vec<FileEntry>,
    mut le: impl FnMut(&FileEntry, usize, &FileEntry, usize) -> bool,
) {
    target.reserve(suffix.len() + incoming.len());
    let (mut si, mut ii) = (0usize, 0usize);
    let mut suffix_iter = suffix.into_iter();
    let mut incoming_iter = incoming.into_iter();
    let mut next_s = suffix_iter.next();
    let mut next_i = incoming_iter.next();
    while let (Some(se), Some(ie)) = (next_s.as_ref(), next_i.as_ref()) {
        if le(se, si, ie, ii) {
            target.push(next_s.take().expect("checked Some"));
            si += 1;
            next_s = suffix_iter.next();
        } else {
            target.push(next_i.take().expect("checked Some"));
            ii += 1;
            next_i = incoming_iter.next();
        }
    }
    if let Some(se) = next_s {
        target.push(se);
        target.extend(suffix_iter);
    }
    if let Some(ie) = next_i {
        target.push(ie);
        target.extend(incoming_iter);
    }
}

fn merge_sorted_direct(
    target: &mut Vec<FileEntry>,
    mut incoming: Vec<FileEntry>,
    key: SortKey,
    reversed: bool,
    folders_first: bool,
) {
    if !incoming
        .windows(2)
        .all(|w| cmp_entries(&w[0], &w[1], key, reversed, folders_first) != Ordering::Greater)
    {
        incoming.sort_unstable_by(|a, b| cmp_entries(a, b, key, reversed, folders_first));
    }
    if target.is_empty() {
        *target = incoming;
        return;
    }
    if let Some(last) = target.last()
        && cmp_entries(last, &incoming[0], key, reversed, folders_first) != Ordering::Greater
    {
        target.extend(incoming);
        return;
    }
    let split = target.partition_point(|e| {
        cmp_entries(e, &incoming[0], key, reversed, folders_first) != Ordering::Greater
    });
    let suffix: Vec<FileEntry> = target.drain(split..).collect();
    merge_two_sorted(target, suffix, incoming, |se, _, ie, _| {
        cmp_entries(se, ie, key, reversed, folders_first) != Ordering::Greater
    });
}

fn merge_sorted_by_type(
    target: &mut Vec<FileEntry>,
    mut incoming: Vec<FileEntry>,
    reversed: bool,
    folders_first: bool,
) {
    let mut incoming_types = precompute_type_descriptions(&incoming);
    let already_sorted = (1..incoming.len()).all(|i| {
        cmp_type_precomputed(
            &incoming[i - 1],
            &incoming_types[i - 1],
            &incoming[i],
            &incoming_types[i],
            reversed,
            folders_first,
        ) != Ordering::Greater
    });
    if !already_sorted {
        let mut order: Vec<usize> = (0..incoming.len()).collect();
        order.sort_unstable_by(|&ia, &ib| {
            cmp_type_precomputed(
                &incoming[ia],
                &incoming_types[ia],
                &incoming[ib],
                &incoming_types[ib],
                reversed,
                folders_first,
            )
        });
        apply_permutation(&mut incoming, &order);
        apply_permutation(&mut incoming_types, &order);
    }
    if target.is_empty() {
        *target = incoming;
        return;
    }
    let first_type = &incoming_types[0];
    if let Some(last) = target.last()
        && cmp_type_precomputed(
            last,
            &last.type_description(),
            &incoming[0],
            first_type,
            reversed,
            folders_first,
        ) != Ordering::Greater
    {
        target.extend(incoming);
        return;
    }
    let split = target.partition_point(|e| {
        cmp_type_precomputed(
            e,
            &e.type_description(),
            &incoming[0],
            first_type,
            reversed,
            folders_first,
        ) != Ordering::Greater
    });
    let suffix: Vec<FileEntry> = target.drain(split..).collect();
    let suffix_types = precompute_type_descriptions(&suffix);
    merge_two_sorted(target, suffix, incoming, |se, si, ie, ii| {
        cmp_type_precomputed(
            se,
            &suffix_types[si],
            ie,
            &incoming_types[ii],
            reversed,
            folders_first,
        ) != Ordering::Greater
    });
}

#[cfg(test)]
mod tests;
