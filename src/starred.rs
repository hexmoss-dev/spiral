//! Starred files: one URI per line under the user data dir, kept in [`Lines`].

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use meridian_desktop::exec::{path_of_uri, uri_of_path};
use meridian_files::user;

use crate::lines::Lines;

fn path() -> PathBuf {
    user::data_home().join("spiral").join("starred")
}

thread_local! {
    static LIST: Lines = {
        let text = std::fs::read_to_string(path()).unwrap_or_default();
        Lines::new(text.lines().filter(|l| !l.is_empty()).map(String::from).collect())
    };
    static TRASHED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub fn paths() -> Vec<PathBuf> {
    LIST.with(Lines::to_vec)
        .iter()
        .filter_map(|u| path_of_uri(u))
        .collect()
}

pub fn is_empty() -> bool {
    LIST.with(Lines::is_empty)
}

pub fn is_starred_uri(uri: &str) -> bool {
    LIST.with(|l| l.contains(uri))
}

pub fn is_starred(file: &Path) -> bool {
    is_starred_uri(&uri_of_path(file))
}

pub fn toggle(file: &Path) -> bool {
    let next = !is_starred(file);
    set_starred(file, next);
    next
}

pub fn set_starred(file: &Path, starred: bool) {
    let uri = uri_of_path(file);
    LIST.with(|list| {
        match (list.position(&uri), starred) {
            (None, true) => list.push(uri),
            (None, false) | (Some(_), true) => return,
            (Some(i), false) => list.remove(i),
        }
        save(list);
    });
}

pub fn forget_all(file: &Path) -> Vec<String> {
    let uri = uri_of_path(file);
    let below = format!("{uri}/");
    LIST.with(|list| {
        let (gone, kept): (Vec<String>, Vec<String>) = list
            .to_vec()
            .into_iter()
            .partition(|u| *u == uri || u.starts_with(&below));
        if !gone.is_empty() {
            list.replace(kept);
            save(list);
        }
        gone
    })
}

pub fn trashed(file: &Path) {
    let gone = forget_all(file);
    TRASHED.with(|t| t.borrow_mut().extend(gone));
}

pub fn restored(original: &Path, at: &Path) {
    let (from, to) = (uri_of_path(original), uri_of_path(at));
    let below = format!("{from}/");
    let back: Vec<String> = TRASHED.with(|t| {
        let (back, kept): (Vec<String>, Vec<String>) = t
            .take()
            .into_iter()
            .partition(|u| *u == from || u.starts_with(&below));
        t.replace(kept);
        back
    });
    LIST.with(|list| {
        let lines: Vec<String> = back
            .iter()
            .map(|u| format!("{to}{}", &u[from.len()..]))
            .filter(|u| !list.contains(u))
            .collect();
        if !lines.is_empty() {
            list.extend(lines);
            save(list);
        }
    });
}

pub fn relocate(from: &Path, to: &Path) {
    let (from, to) = (uri_of_path(from), uri_of_path(to));
    let below = format!("{from}/");
    LIST.with(|list| {
        let lines = list.to_vec();
        if !lines.iter().any(|u| *u == from || u.starts_with(&below)) {
            return;
        }
        let moved = lines
            .into_iter()
            .map(|u| match u.strip_prefix(&below) {
                _ if u == from => to.clone(),
                Some(rest) => format!("{to}/{rest}"),
                None => u,
            })
            .collect();
        list.replace(moved);
        save(list);
    });
}

fn save(list: &Lines) {
    let text: String = list.to_vec().iter().map(|s| format!("{s}\n")).collect();
    let p = path();
    let _ = p.parent().map(std::fs::create_dir_all);
    if let Err(e) = std::fs::write(&p, text) {
        tracing::warn!("cannot save starred list: {e}");
    }
}
