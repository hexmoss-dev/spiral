//! Entries other programs add to Spiral's menus: desktop entry files in
//! `spiral/desktop-menu/` and `spiral/item-menu/` under XDG data directories.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use meridian_desktop::entry::DesktopEntry;
use meridian_desktop::mime::Database;
use meridian_dirs::data_folders;

pub const DESKTOP_MENU: &str = "desktop-menu";
pub const ITEM_MENU: &str = "item-menu";

pub fn menu_entries(menu: &str) -> Vec<DesktopEntry> {
    load(&dirs(menu))
}

pub fn dirs(menu: &str) -> Vec<PathBuf> {
    data_folders()
        .into_iter()
        .map(|dir| dir.join("spiral").join(menu))
        .collect()
}

pub fn takes(app: &DesktopEntry, types: &[String], db: &Database) -> bool {
    let many = app
        .exec()
        .is_some_and(|line| line.contains("%F") || line.contains("%U"));
    if types.is_empty() || (types.len() > 1 && !many) {
        return false;
    }
    let wanted = app.mime_types();
    wanted.is_empty()
        || types.iter().all(|kind| {
            wanted.iter().any(|want| {
                if let Some(prefix) = want.strip_suffix("/*") {
                    kind.starts_with(&format!("{prefix}/"))
                } else {
                    db.is_a(kind, want)
                }
            })
        })
}

pub fn for_selection(mimes: &[String]) -> Vec<DesktopEntry> {
    let db = crate::file_utils::mime_db();
    menu_entries(ITEM_MENU)
        .into_iter()
        .filter(|app| takes(app, mimes, &db))
        .collect()
}

pub fn load(dirs: &[PathBuf]) -> Vec<DesktopEntry> {
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for dir in dirs {
        for path in entries(dir) {
            let Some(name) = path.file_name().map(std::ffi::OsStr::to_owned) else {
                continue;
            };
            if !seen.insert(name.clone()) {
                continue;
            }
            let Some(app) = DesktopEntry::load(name.to_string_lossy().into_owned(), &path) else {
                continue;
            };
            if !app.shows() {
                continue;
            }
            found.push((name, app));
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found.into_iter().map(|(_, app)| app).collect()
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    read.filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "desktop") && p.is_file())
        .collect()
}
