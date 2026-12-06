//! Entries other programs add to Spiral's menus: desktop entry files in
//! `spiral/desktop-menu/` and `spiral/item-menu/` under XDG data directories.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use meridian_desktop::entry::DesktopEntry;
use meridian_desktop::mime::Database;
use meridian_dirs::data_folders;

pub const DESKTOP_MENU: &str = "desktop-menu";
pub const ITEM_MENU: &str = "item-menu";

const CACHE_TTL: Duration = Duration::from_secs(5);
const CACHE_LIMIT: usize = 16;

struct CachedMenu {
    dirs: Vec<PathBuf>,
    checked_at: Instant,
    entries: Vec<DesktopEntry>,
}

thread_local! {
    static MENU_CACHE: RefCell<HashMap<String, CachedMenu>> = RefCell::new(HashMap::new());
}

pub fn menu_entries(menu: &str) -> Vec<DesktopEntry> {
    menu_entries_at(menu, dirs(menu), Instant::now(), load)
}

fn menu_entries_at(
    menu: &str,
    dirs: Vec<PathBuf>,
    now: Instant,
    loader: impl FnOnce(&[PathBuf]) -> Vec<DesktopEntry>,
) -> Vec<DesktopEntry> {
    let cached = MENU_CACHE.with(|cache| {
        cache.borrow().get(menu).and_then(|entry| {
            (entry.dirs == dirs && now.saturating_duration_since(entry.checked_at) < CACHE_TTL)
                .then(|| entry.entries.clone())
        })
    });
    if let Some(entries) = cached {
        return entries;
    }
    let entries = loader(&dirs);
    MENU_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= CACHE_LIMIT && !cache.contains_key(menu) {
            cache.clear();
        }
        cache.insert(
            menu.to_owned(),
            CachedMenu {
                dirs,
                checked_at: now,
                entries: entries.clone(),
            },
        );
    });
    entries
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
    let read = match std::fs::read_dir(dir) {
        Ok(read) => read,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => {
            tracing::warn!(
                "failed to read drop-in menu directory {}: {err}",
                dir.display()
            );
            return Vec::new();
        }
    };
    read.filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "desktop") && p.is_file())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_entry(dir: &Path, filename: &str, name: &str, body: &str) {
        std::fs::write(
            dir.join(filename),
            format!("[Desktop Entry]\nType=Application\nName={name}\n{body}\n"),
        )
        .unwrap();
    }

    #[test]
    fn menu_cache_hits_within_ttl_and_reloads_on_dir_change_or_expiry() {
        MENU_CACHE.with(|cache| cache.borrow_mut().clear());
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        write_entry(dir_a.path(), "a.desktop", "Alpha", "Exec=true");
        write_entry(dir_b.path(), "b.desktop", "Beta", "Exec=true");

        let start = Instant::now();
        let mut loads = 0u32;
        let first = menu_entries_at(
            "test-menu",
            vec![dir_a.path().to_path_buf()],
            start,
            |dirs| {
                loads += 1;
                load(dirs)
            },
        );
        assert_eq!(loads, 1);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].name(), "Alpha");

        let second = menu_entries_at(
            "test-menu",
            vec![dir_a.path().to_path_buf()],
            start + Duration::from_secs(1),
            |dirs| {
                loads += 1;
                load(dirs)
            },
        );
        assert_eq!(loads, 1);
        assert_eq!(second.len(), 1);

        let third = menu_entries_at(
            "test-menu",
            vec![dir_b.path().to_path_buf()],
            start + Duration::from_secs(1),
            |dirs| {
                loads += 1;
                load(dirs)
            },
        );
        assert_eq!(loads, 2);
        assert_eq!(third.len(), 1);
        assert_eq!(third[0].name(), "Beta");

        let fourth = menu_entries_at(
            "test-menu",
            vec![dir_b.path().to_path_buf()],
            start + Duration::from_secs(1) + CACHE_TTL,
            |dirs| {
                loads += 1;
                load(dirs)
            },
        );
        assert_eq!(loads, 3);
        assert_eq!(fourth.len(), 1);
        MENU_CACHE.with(|cache| cache.borrow_mut().clear());
    }

    #[test]
    fn load_deduplicates_skips_hidden_and_sorts_entries() {
        let high = tempfile::tempdir().unwrap();
        let low = tempfile::tempdir().unwrap();
        write_entry(high.path(), "20-second.desktop", "Override", "Exec=true");
        write_entry(
            high.path(),
            "10-hidden.desktop",
            "Hidden",
            "Exec=true\nNoDisplay=true",
        );
        write_entry(low.path(), "20-second.desktop", "Shadowed", "Exec=true");
        write_entry(low.path(), "05-first.desktop", "First", "Exec=true");

        let loaded = load(&[high.path().to_path_buf(), low.path().to_path_buf()]);
        let names: Vec<String> = loaded.into_iter().map(|entry| entry.name()).collect();
        assert_eq!(names, vec!["First", "Override"]);
    }
}
