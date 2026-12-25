//! User preferences stored in typed TOML groups via `meridian_toolkit::settings`.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use meridian_toolkit::settings::{Group, Keys, Settings};
use serde::{Deserialize, Serialize};

use crate::enums::{
    Alignment, Arrangement, ClickPolicy, DateFormat, Scope, SizeUnits, SortKey, StartLocation,
    ViewMode,
};
use crate::location::Location;

/// General formatting, behaviour and context-menu toggles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Keys)]
#[serde(default, rename_all = "kebab-case")]
pub struct General {
    /// Unit system for file sizes.
    pub size_units: SizeUnits,
    /// Clicks needed to open an item.
    pub click_policy: ClickPolicy,
    /// Sort folders before files.
    pub folders_first: bool,
    /// How dates are shown.
    pub date_format: DateFormat,
    /// Show Delete Permanently in context menus.
    pub show_delete_permanently: bool,
    /// Show Create Link in context menus.
    pub show_create_link: bool,
    /// Show Open in New Tab in context menus.
    pub show_open_new_tab: bool,
    /// Show Open in New Window in context menus.
    pub show_open_new_window: bool,
    /// Show Copy to in context menus.
    pub show_copy_to: bool,
    /// Show Move to in context menus.
    pub show_move_to: bool,
    /// Terminal emulator for Open in Terminal; empty picks the preferred installed one.
    pub terminal: String,
    /// Which files get thumbnails.
    pub thumbnails: Scope,
    /// Where searches look into subfolders.
    pub recursive_search: Scope,
    /// Which folders get their items counted.
    pub item_counts: Scope,
    /// Largest picture to make a thumbnail of, in megabytes.
    pub thumbnail_limit: u32,
    /// Format the Create Archive dialog starts with.
    pub compression_format: String,
    /// Ask whether to copy or move dropped files.
    pub ask_on_drop: bool,
}

impl Default for General {
    fn default() -> Self {
        Self {
            size_units: SizeUnits::Decimal,
            click_policy: ClickPolicy::Double,
            folders_first: true,
            date_format: DateFormat::Relative,
            show_delete_permanently: false,
            show_create_link: false,
            show_open_new_tab: false,
            show_open_new_window: false,
            show_copy_to: false,
            show_move_to: false,
            terminal: String::new(),
            thumbnails: Scope::Local,
            recursive_search: Scope::Local,
            item_counts: Scope::Local,
            thumbnail_limit: 50,
            compression_format: "zip".to_owned(),
            ask_on_drop: true,
        }
    }
}

impl Group for General {
    const NAME: &'static str = "general";
}

/// View mode, sorting, zoom, columns and sidebar toggles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Keys)]
#[serde(default, rename_all = "kebab-case")]
pub struct Views {
    /// Default view mode.
    pub view_mode: ViewMode,
    /// Sort key.
    pub sort_key: SortKey,
    /// Reverse sort order.
    pub sort_reversed: bool,
    /// Show hidden files.
    pub show_hidden: bool,
    /// Expandable folders in list view.
    pub use_tree_view: bool,
    /// Offer the column view.
    pub use_column_view: bool,
    /// Remember the view mode of each folder.
    pub remember_view: bool,
    /// Open folders that are mostly images and videos in grid view.
    pub guess_view: bool,
    /// Icon size in grid view.
    #[key(range = 48..=256)]
    pub grid_zoom: u32,
    /// Icon size in list view.
    #[key(range = 16..=64)]
    pub list_zoom: u32,
    /// Captions under icons in grid view.
    pub captions: Vec<String>,
    /// Columns shown in list view besides the name.
    pub visible_columns: Vec<String>,
    /// Show the root of the filesystem in the sidebar.
    pub show_root: bool,
    /// Show Favorites in the sidebar.
    pub show_favorites: bool,
    /// Show the Computer page.
    pub show_computer: bool,
    /// Show the summary on the Computer page.
    pub show_computer_summary: bool,
    /// Show network browsing, shares, and saved servers.
    pub use_network: bool,
    /// Saved remote server URIs, most recent first.
    pub network_servers: Vec<String>,
    /// Where windows opened without a location start.
    pub start_location: StartLocation,
    /// Offer colour tags.
    pub use_tags: bool,
    /// Defined tags as `"name:color"` entries.
    pub tags: Vec<String>,
    /// Places and sections left out of the sidebar.
    pub hidden_places: Vec<String>,
    /// Disks left out of the Computer page.
    pub computer_hidden_places: Vec<String>,
    /// Per-location remembered view mode and sort order (`uri -> "view|sort|asc"`).
    pub list_views: BTreeMap<String, String>,
    /// View mode of file chooser dialogs.
    pub chooser_view_mode: ViewMode,
    /// Sort key of file chooser dialogs.
    pub chooser_sort_key: SortKey,
    /// Reverse sort order of file chooser dialogs.
    pub chooser_sort_reversed: bool,
    /// Icon size in grid view of file chooser dialogs.
    #[key(range = 48..=256)]
    pub chooser_grid_zoom: u32,
    /// Icon size in list view of file chooser dialogs.
    #[key(range = 16..=64)]
    pub chooser_list_zoom: u32,
}

impl Default for Views {
    fn default() -> Self {
        Self {
            view_mode: ViewMode::Grid,
            sort_key: SortKey::Name,
            sort_reversed: false,
            show_hidden: false,
            use_tree_view: false,
            use_column_view: false,
            remember_view: true,
            guess_view: true,
            grid_zoom: 96,
            list_zoom: 32,
            captions: vec!["none".into(), "none".into(), "none".into()],
            visible_columns: vec![
                "size".into(),
                "type".into(),
                "modified".into(),
                "star".into(),
            ],
            show_root: true,
            show_favorites: true,
            show_computer: false,
            show_computer_summary: true,
            use_network: true,
            network_servers: Vec::new(),
            start_location: StartLocation::Home,
            use_tags: false,
            tags: Vec::new(),
            hidden_places: Vec::new(),
            computer_hidden_places: Vec::new(),
            list_views: BTreeMap::new(),
            chooser_view_mode: ViewMode::List,
            chooser_sort_key: SortKey::Name,
            chooser_sort_reversed: false,
            chooser_grid_zoom: 96,
            chooser_list_zoom: 32,
        }
    }
}

impl Group for Views {
    const NAME: &'static str = "views";
}

/// Desktop icons preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Keys)]
#[serde(default, rename_all = "kebab-case")]
pub struct DesktopPrefs {
    /// How the icons on the desktop are arranged.
    pub arrangement: Arrangement,
    /// Sort order of the icons on the desktop.
    pub sort_key: SortKey,
    /// Reverse the sort order of the icons on the desktop.
    pub sort_reversed: bool,
    /// Size of the icons on the desktop.
    #[key(range = 32..=128)]
    pub icon_size: u32,
    /// Space between the icons on the desktop.
    #[key(range = 0..=64)]
    pub icon_spacing: u32,
    /// Side of the desktop the icons start at.
    pub alignment: Alignment,
    /// Show captions under the names of the icons on the desktop.
    pub show_captions: bool,
    /// Show the home folder on the desktop.
    pub show_home: bool,
    /// Show the trash on the desktop.
    pub show_trash: bool,
    /// Show mounted drives on the desktop.
    pub show_drives: bool,
    /// Show icons on every display.
    pub every_display: bool,
    /// Display new desktop icons go to; empty uses top-left display.
    pub main_display: String,
}

impl Default for DesktopPrefs {
    fn default() -> Self {
        Self {
            arrangement: Arrangement::Grid,
            sort_key: SortKey::Name,
            sort_reversed: false,
            icon_size: 64,
            icon_spacing: 8,
            alignment: Alignment::Right,
            show_captions: false,
            show_home: true,
            show_trash: true,
            show_drives: true,
            every_display: true,
            main_display: String::new(),
        }
    }
}

impl Group for DesktopPrefs {
    const NAME: &'static str = "desktop";
}

/// Persisted window geometry and panel visibility state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Keys)]
#[serde(default, rename_all = "kebab-case")]
pub struct WindowPrefs {
    /// Window width in logical pixels.
    #[key(range = 360..=7680)]
    pub width: u32,
    /// Window height in logical pixels.
    #[key(range = 360..=4320)]
    pub height: u32,
    /// Open the window maximized.
    pub maximized: bool,
    /// Show places sidebar.
    pub sidebar_visible: bool,
    /// Show details panel.
    pub details_visible: bool,
    /// Show two folder panes side by side.
    pub split_view: bool,
}

impl Default for WindowPrefs {
    fn default() -> Self {
        Self {
            width: 1000,
            height: 680,
            maximized: false,
            sidebar_visible: true,
            details_visible: false,
            split_view: false,
        }
    }
}

impl Group for WindowPrefs {
    const NAME: &'static str = "window";
    const STATE: bool = true;
}

static PREFS_GEN: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static SETTINGS: RefCell<Settings> = RefCell::new(new_settings());
    static FOLDER_GEN: Cell<u64> = const { Cell::new(0) };
    static RELOAD_GEN: Cell<u64> = const { Cell::new(0) };
    static GENERAL_CACHE: RefCell<(u64, Option<General>, usize)> = const { RefCell::new((0, None, 0)) };
    static VIEWS_CACHE: RefCell<(u64, Option<Views>, usize)> = const { RefCell::new((0, None, 0)) };
    static DESKTOP_CACHE: RefCell<(u64, Option<DesktopPrefs>, usize)> = const { RefCell::new((0, None, 0)) };
    static WINDOW_CACHE: RefCell<(u64, Option<WindowPrefs>, usize)> = const { RefCell::new((0, None, 0)) };
}

/// Redirects this thread's settings storage to `dir` for isolated tests.
#[doc(hidden)]
pub fn use_folder(dir: &Path) {
    SETTINGS.with(|s| *s.borrow_mut() = Settings::in_folder(dir));
    FOLDER_GEN.with(|g| g.set(g.get().wrapping_add(1)));
    GENERAL_CACHE.with(|c| *c.borrow_mut() = (0, None, 0));
    VIEWS_CACHE.with(|c| *c.borrow_mut() = (0, None, 0));
    DESKTOP_CACHE.with(|c| *c.borrow_mut() = (0, None, 0));
    WINDOW_CACHE.with(|c| *c.borrow_mut() = (0, None, 0));
    invalidate();
}

/// Drops this thread's cached preference snapshots so the next read reloads
/// from disk.
pub fn invalidate() {
    RELOAD_GEN.with(|g| g.set(g.get().wrapping_add(1)));
    PREFS_GEN.fetch_add(1, Ordering::Release);
}

/// Monotonic revision counter bumped whenever preferences are changed or reloaded.
pub fn generation() -> u64 {
    PREFS_GEN.load(Ordering::Acquire)
}

#[cfg(not(test))]
fn new_settings() -> Settings {
    Settings::of(crate::config::APP_ID)
}

#[cfg(test)]
fn new_settings() -> Settings {
    let dir = std::env::temp_dir().join(format!(
        "spiral-test-settings-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    Settings::in_folder(&dir)
}

pub fn settings() -> Settings {
    SETTINGS.with(|s| s.borrow().clone())
}

macro_rules! cached_group {
    ($fn_name:ident, $cell:ident, $ty:ty) => {
        pub fn $fn_name<R>(f: impl FnOnce(&$ty) -> R) -> R {
            $cell.with(|cache| {
                let current = RELOAD_GEN.with(Cell::get);
                let ready = {
                    let c = cache.borrow();
                    c.1.is_some() && (c.0 == current || c.2 > 0)
                };
                if !ready && let Ok(mut c) = cache.try_borrow_mut() {
                    if c.2 == 0 && (c.0 != current || c.1.is_none()) {
                        c.0 = current;
                        c.1 = Some(settings().get());
                    }
                }
                let c = cache.borrow();
                f(c.1.as_ref().expect("cached preference group populated"))
            })
        }
    };
}

cached_group!(with_general, GENERAL_CACHE, General);
cached_group!(with_views, VIEWS_CACHE, Views);
cached_group!(with_desktop, DESKTOP_CACHE, DesktopPrefs);
cached_group!(with_window, WINDOW_CACHE, WindowPrefs);

pub fn general() -> General {
    with_general(Clone::clone)
}

pub fn views() -> Views {
    with_views(Clone::clone)
}

pub fn desktop() -> DesktopPrefs {
    with_desktop(Clone::clone)
}

pub fn window() -> WindowPrefs {
    with_window(Clone::clone)
}

macro_rules! change_cached_group {
    ($fn_name:ident, $cell:ident, $ty:ty) => {
        pub fn $fn_name(f: impl FnOnce(&mut $ty)) {
            let updated = $cell.with(|cache| {
                let current = RELOAD_GEN.with(Cell::get);
                let mut value = {
                    let c = cache.borrow();
                    if c.1.is_some() && (c.0 == current || c.2 > 0) {
                        c.1.clone()
                    } else {
                        None
                    }
                }
                .unwrap_or_else(|| settings().get::<$ty>());
                f(&mut value);
                if let Ok(mut c) = cache.try_borrow_mut() {
                    c.0 = current;
                    c.1 = Some(value.clone());
                }
                value
            });
            PREFS_GEN.fetch_add(1, Ordering::Release);
            let target = settings();
            let folder_gen = FOLDER_GEN.with(Cell::get);
            let to_write = updated.clone();
            let queued = meridian_loop::try_spawn(async move {
                if let Err(err) = target
                    .try_change(move |slot: &mut $ty| *slot = to_write)
                    .await
                {
                    tracing::warn!(
                        "{} was not changed: {err}",
                        <$ty as meridian_config::Group>::NAME
                    );
                }
                if FOLDER_GEN.with(Cell::get) == folder_gen {
                    $cell.with(|cache| {
                        if let Ok(mut c) = cache.try_borrow_mut() {
                            c.2 = c.2.saturating_sub(1);
                        }
                    });
                }
            });
            if queued {
                $cell.with(|cache| {
                    if let Ok(mut c) = cache.try_borrow_mut() {
                        c.2 = c.2.saturating_add(1);
                    }
                });
            } else {
                settings().change(move |slot: &mut $ty| *slot = updated);
            }
        }
    };
}

change_cached_group!(change_general, GENERAL_CACHE, General);
change_cached_group!(change_views, VIEWS_CACHE, Views);
change_cached_group!(change_desktop, DESKTOP_CACHE, DesktopPrefs);
change_cached_group!(change_window, WINDOW_CACHE, WindowPrefs);

/// Human size in the unit system the user chose.
pub fn size(bytes: u64) -> String {
    let units = with_general(|g| g.size_units);
    crate::file_utils::format_size(bytes, units)
}

/// A timestamp formatted in the user's preferred style.
pub fn date(timestamp: &jiff::Timestamp, clock_24h: bool) -> String {
    match with_general(|g| g.date_format) {
        DateFormat::Full => crate::file_utils::full_date(timestamp, clock_24h),
        DateFormat::Relative => crate::file_utils::relative_date(timestamp, clock_24h),
    }
}

pub fn ask_on_drop() -> bool {
    with_general(|g| g.ask_on_drop)
}

pub fn folders_first() -> bool {
    with_general(|g| g.folders_first)
}

pub fn tree_view() -> bool {
    with_views(|v| v.use_tree_view)
}

pub fn show_root() -> bool {
    with_views(|v| v.show_root)
}

pub fn show_favorites() -> bool {
    with_views(|v| v.show_favorites)
}

pub fn show_computer() -> bool {
    with_views(|v| v.show_computer)
}

/// Whether windows opened without a location start at the Computer page.
pub fn start_at_computer() -> bool {
    with_views(|v| v.show_computer && v.start_location == StartLocation::Computer)
}

pub fn hidden_places() -> Vec<String> {
    with_views(|v| v.hidden_places.clone())
}

pub fn set_place_hidden(key: &str, hidden: bool) {
    change_views(|v| {
        v.hidden_places.retain(|k| k != key);
        if hidden {
            v.hidden_places.push(key.to_owned());
        }
    });
}

pub fn hidden_on_computer() -> Vec<String> {
    with_views(|v| v.computer_hidden_places.clone())
}

pub fn set_hidden_on_computer(key: &str, hidden: bool) {
    change_views(|v| {
        v.computer_hidden_places.retain(|k| k != key);
        if hidden {
            v.computer_hidden_places.push(key.to_owned());
        }
    });
}

pub fn move_hidden_place(from: &str, to: Option<&str>) {
    change_views(|v| {
        let Some(at) = v.hidden_places.iter().position(|k| k == from) else {
            return;
        };
        match to {
            Some(to) => to.clone_into(&mut v.hidden_places[at]),
            None => {
                v.hidden_places.remove(at);
            }
        }
    });
}

pub fn relocate_hidden_places(from: &Path, to: &Path) {
    change_views(|v| {
        for key in &mut v.hidden_places {
            let Some(Location::Path(place)) = Location::from_uri(key) else {
                continue;
            };
            if place == from {
                *key = Location::Path(to.to_path_buf()).to_uri();
            } else if let Ok(rest) = place.strip_prefix(from) {
                *key = Location::Path(to.join(rest)).to_uri();
            }
        }
    });
}

pub fn use_tags() -> bool {
    with_views(|v| v.use_tags)
}

pub fn use_network() -> bool {
    with_views(|v| v.use_network)
}

pub fn column_view() -> bool {
    with_views(|v| v.use_column_view)
}

pub fn remember_view() -> bool {
    with_views(|v| v.remember_view)
}

pub fn guess_view() -> bool {
    with_views(|v| v.guess_view)
}

pub fn single_click() -> bool {
    with_general(|g| g.click_policy == ClickPolicy::Single)
}

pub fn thumbnail_limit() -> u64 {
    u64::from(with_general(|g| g.thumbnail_limit)) * 1_000_000
}

pub fn scope_allows(scope: Scope, is_local: bool) -> bool {
    match scope {
        Scope::Local => is_local,
        Scope::Always => true,
        Scope::Never => false,
    }
}

pub fn thumbnails_for(location: &Location) -> bool {
    scope_allows(with_general(|g| g.thumbnails), location.is_local())
}

pub fn counts_for(location: &Location) -> bool {
    scope_allows(with_general(|g| g.item_counts), location.is_local())
}

pub fn recursive_search_for(location: &Location) -> bool {
    scope_allows(with_general(|g| g.recursive_search), location.is_local())
}

/// Remembered view and sort for a location URI.
pub fn remembered_view(uri: &str) -> Option<(ViewMode, SortKey, bool)> {
    with_views(|v| {
        let raw = v.list_views.get(uri)?;
        let mut parts = raw.split('|');
        let mode = ViewMode::from_nick(parts.next()?)?;
        let sort = SortKey::from_nick(parts.next()?)?;
        let reversed = parts.next()? == "desc";
        Some((mode, sort, reversed))
    })
}

pub fn set_remembered_view(uri: &str, mode: ViewMode, sort: SortKey, reversed: bool) {
    let order = if reversed { "desc" } else { "asc" };
    let val = format!("{}|{}|{order}", mode.nick(), sort.nick());
    change_views(|v| {
        v.list_views.insert(uri.to_owned(), val);
    });
}

pub fn move_list_view(from: &str, to: Option<&str>) {
    change_views(|v| {
        if let Some(val) = v.list_views.remove(from)
            && let Some(to) = to
        {
            v.list_views.insert(to.to_owned(), val);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_start_at_the_computer_page_only_while_it_is_shown() {
        assert!(!start_at_computer());
        change_views(|v| v.start_location = StartLocation::Computer);
        assert!(!start_at_computer());
        change_views(|v| v.show_computer = true);
        assert!(start_at_computer());
        change_views(|v| v.start_location = StartLocation::Home);
        assert!(!start_at_computer());
    }

    #[test]
    fn a_hidden_place_follows_its_folder_and_its_tag() {
        set_place_hidden("file:///home/u/Old", true);
        set_place_hidden("file:///home/u/Old/Inner", true);
        set_place_hidden("tag:///Red", true);
        set_place_hidden("uuid:1234", true);
        relocate_hidden_places(Path::new("/home/u/Old"), Path::new("/home/u/New"));
        move_hidden_place("tag:///Red", Some("tag:///Work"));
        assert_eq!(
            hidden_places(),
            [
                "file:///home/u/New",
                "file:///home/u/New/Inner",
                "tag:///Work",
                "uuid:1234"
            ]
        );
        move_hidden_place("tag:///Work", None);
        assert!(!hidden_places().iter().any(|k| k.starts_with("tag:")));
    }

    #[test]
    fn a_disk_hidden_on_the_computer_page_stays_in_the_sidebar() {
        set_hidden_on_computer("uuid:5678", true);
        assert!(hidden_on_computer().contains(&"uuid:5678".to_owned()));
        assert!(!hidden_places().contains(&"uuid:5678".to_owned()));
        set_place_hidden("uuid:9abc", true);
        assert!(!hidden_on_computer().contains(&"uuid:9abc".to_owned()));
        set_hidden_on_computer("uuid:5678", false);
        assert!(!hidden_on_computer().contains(&"uuid:5678".to_owned()));
    }

    #[test]
    fn a_list_view_follows_its_tag() {
        set_remembered_view("tag:///Red", ViewMode::List, SortKey::Size, true);
        move_list_view("tag:///Red", Some("tag:///Work"));
        assert!(remembered_view("tag:///Red").is_none());
        assert_eq!(
            remembered_view("tag:///Work"),
            Some((ViewMode::List, SortKey::Size, true))
        );
        move_list_view("tag:///Work", None);
        assert!(remembered_view("tag:///Work").is_none());
    }

    #[test]
    fn invalidate_keeps_cached_views_while_async_write_is_in_flight() {
        struct Dummy;
        impl meridian_toolkit::surface::Component for Dummy {
            type Message = ();
            fn update(&mut self, (): ()) {}
            fn view(
                &self,
                _: &meridian_toolkit::Context,
            ) -> Vec<meridian_toolkit::surface::Surface<()>> {
                Vec::new()
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let _driver = meridian_toolkit::testing::Driver::new(move |_| {
            use_folder(&root);
            change_views(|v| v.grid_zoom = 64);
            change_views(|v| v.grid_zoom = 48);
            // Simulate a SettingsReloaded inotify event arriving before the queued
            // background write flushes to disk.
            invalidate();
            assert_eq!(views().grid_zoom, 48);
            Dummy
        });
    }
}
