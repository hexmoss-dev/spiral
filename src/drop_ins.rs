//! Entries other programs add to Spiral's menus: desktop entry files in
//! `spiral/desktop-menu/` and `spiral/item-menu/` under XDG data directories.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use meridian_desktop::entry::DesktopEntry;
use meridian_desktop::mime::Database;
use meridian_dirs::data_folders;

pub const DESKTOP_MENU: &str = "desktop-menu";
pub const ITEM_MENU: &str = "item-menu";
pub const DEFAULT_DISABLED_KEY: &str = "X-Spiral-DefaultDisabled";
pub const SUBMENU_KEY: &str = "X-Spiral-Submenu";
pub const ORDER_KEY: &str = "X-Spiral-Order";

const DESKTOP_GROUP: &str = "Desktop Entry";
const CACHE_TTL: Duration = Duration::from_secs(5);
const CACHE_LIMIT: usize = 16;

struct CachedMenu {
    dirs: Vec<PathBuf>,
    checked_at: Instant,
    entries: Vec<DesktopEntry>,
}

/// Either a standalone item-menu drop-in or a named submenu grouping drop-ins
/// that share the same `X-Spiral-Submenu` value.
#[derive(Debug, Clone)]
pub enum MenuGroup {
    Item(DesktopEntry),
    Submenu {
        label: String,
        entries: Vec<DesktopEntry>,
    },
}

thread_local! {
    static MENU_CACHE: RefCell<HashMap<String, CachedMenu>> = RefCell::new(HashMap::new());
    #[cfg(test)]
    static TEST_DATA_DIRS: RefCell<Option<Vec<PathBuf>>> = const { RefCell::new(None) };
}

#[cfg(test)]
pub(crate) struct DataFoldersGuard;

#[cfg(test)]
impl Drop for DataFoldersGuard {
    fn drop(&mut self) {
        TEST_DATA_DIRS.with(|slot| *slot.borrow_mut() = None);
        MENU_CACHE.with(|cache| cache.borrow_mut().clear());
    }
}

#[cfg(test)]
pub(crate) fn use_data_folders(folders: Vec<PathBuf>) -> DataFoldersGuard {
    TEST_DATA_DIRS.with(|slot| *slot.borrow_mut() = Some(folders));
    MENU_CACHE.with(|cache| cache.borrow_mut().clear());
    DataFoldersGuard
}

pub fn menu_entries(menu: &str) -> Vec<DesktopEntry> {
    menu_entries_at(menu, dirs(menu), Instant::now(), load)
}

pub fn discover(menu: &str) -> Vec<DesktopEntry> {
    let search_dirs = dirs(menu);
    let entries = load(&search_dirs);
    store_cached_menu(menu, search_dirs, Instant::now(), entries.clone());
    entries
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
    store_cached_menu(menu, dirs, now, entries.clone());
    entries
}

fn store_cached_menu(
    menu: &str,
    dirs: Vec<PathBuf>,
    checked_at: Instant,
    entries: Vec<DesktopEntry>,
) {
    MENU_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= CACHE_LIMIT && !cache.contains_key(menu) {
            cache.clear();
        }
        cache.insert(
            menu.to_owned(),
            CachedMenu {
                dirs,
                checked_at,
                entries,
            },
        );
    });
}

pub fn dirs(menu: &str) -> Vec<PathBuf> {
    #[cfg(test)]
    let roots = TEST_DATA_DIRS
        .with(|slot| slot.borrow().clone())
        .unwrap_or_else(data_folders);
    #[cfg(not(test))]
    let roots = data_folders();

    roots
        .into_iter()
        .map(|dir| dir.join("spiral").join(menu))
        .collect()
}

pub fn is_default_disabled(entry: &DesktopEntry) -> bool {
    entry.boolean(DEFAULT_DISABLED_KEY)
}

pub fn is_enabled(entry: &DesktopEntry, overrides: &BTreeMap<String, bool>) -> bool {
    crate::prefs::item_menu_drop_in_enabled(overrides, entry.id(), is_default_disabled(entry))
}

pub fn order(entry: &DesktopEntry) -> i32 {
    entry.file().integer(DESKTOP_GROUP, ORDER_KEY).unwrap_or(0)
}

/// Returns `(canonical_key, localized_label)` when `entry` specifies a non-empty
/// `X-Spiral-Submenu`.
pub fn submenu(entry: &DesktopEntry) -> Option<(String, String)> {
    submenu_in(entry, None)
}

pub(crate) fn submenu_in(
    entry: &DesktopEntry,
    locales: Option<&[String]>,
) -> Option<(String, String)> {
    let key = entry.string(SUBMENU_KEY)?;
    let key = key.trim();
    if key.is_empty() {
        return None;
    }
    let label = match locales {
        Some(locales) => entry
            .file()
            .locale_string_in(DESKTOP_GROUP, SUBMENU_KEY, locales),
        None => entry.locale_string(SUBMENU_KEY),
    }
    .map(|text| text.trim().to_owned())
    .filter(|text| !text.is_empty())
    .unwrap_or_else(|| key.to_owned());
    Some((key.to_owned(), label))
}

/// Groups ordered drop-ins by their unlocalized `X-Spiral-Submenu` key while
/// preserving first-seen slot order and top-level ungrouped entries.
pub fn group_entries(entries: Vec<DesktopEntry>) -> Vec<MenuGroup> {
    group_entries_in(entries, None)
}

pub(crate) fn group_entries_in(
    entries: Vec<DesktopEntry>,
    locales: Option<&[String]>,
) -> Vec<MenuGroup> {
    let mut grouped: Vec<MenuGroup> = Vec::new();
    let mut submenu_slots: HashMap<String, usize> = HashMap::new();
    for entry in entries {
        if let Some((key, label)) = submenu_in(&entry, locales) {
            if let Some(slot) = submenu_slots.get(&key).copied() {
                if let Some(MenuGroup::Submenu { entries: items, .. }) = grouped.get_mut(slot) {
                    items.push(entry);
                }
            } else {
                let slot = grouped.len();
                submenu_slots.insert(key, slot);
                grouped.push(MenuGroup::Submenu {
                    label,
                    entries: vec![entry],
                });
            }
        } else {
            grouped.push(MenuGroup::Item(entry));
        }
    }
    grouped
}

pub fn takes(app: &DesktopEntry, types: &[String], db: &Database) -> bool {
    let many = app
        .exec()
        .is_some_and(|line| line.contains("%F") || line.contains("%U"));
    if types.is_empty() || (types.len() > 1 && !many) {
        return false;
    }
    let wanted = app.mime_types();
    if wanted.is_empty() {
        return true;
    }
    let mut seen: HashSet<&str> = HashSet::new();
    types.iter().all(|kind| {
        !seen.insert(kind.as_str())
            || wanted.iter().any(|want| {
                if let Some(prefix) = want.strip_suffix("/*") {
                    kind.strip_prefix(prefix)
                        .is_some_and(|rest| rest.starts_with('/'))
                } else {
                    db.is_a(kind, want)
                }
            })
    })
}

pub fn filter_for_selection(
    entries: impl IntoIterator<Item = DesktopEntry>,
    mimes: &[String],
    db: &Database,
    overrides: &BTreeMap<String, bool>,
) -> Vec<DesktopEntry> {
    entries
        .into_iter()
        .filter(|app| is_enabled(app, overrides) && takes(app, mimes, db))
        .collect()
}

pub fn for_selection(mimes: &[String]) -> Vec<DesktopEntry> {
    let db = crate::entry::mime_db();
    let overrides = crate::prefs::with_general(|general| general.item_menu_drop_ins.clone());
    filter_for_selection(menu_entries(ITEM_MENU), mimes, &db, &overrides)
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
    found.sort_by(|a, b| order(&a.1).cmp(&order(&b.1)).then_with(|| a.0.cmp(&b.0)));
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
mod tests;
