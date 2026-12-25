//! UI state types and messages for the Spiral file manager windows.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use meridian_desktop::DesktopEntry;
use meridian_toolkit::surface::Output;
use meridian_toolkit::video::VideoEvent;
use meridian_toolkit::{Band, Drag, DragPhase, Modifiers, Secret, Selection};

use crate::dbus::file_manager1::FileManager1Request;
use crate::dbus::transfers::TransferEvent;
use crate::disks::{DiskDevice, UnmountError, UnmountOutcome};
use crate::entry::FileEntry;
use crate::enums::{
    Alignment, Arrangement, ClickPolicy, DateFormat, Scope, SizeUnits, SortKey, StartLocation,
    ViewMode,
};
use crate::location::Location;
use crate::metadata::Facts;
use crate::ops::{ErrorChoice, JobEvent, JobId, Resolution};
use crate::search::{CancelGuard, SearchDate, SearchKind, SearchMatch, SearchQuery};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowId(pub u64);

#[derive(Debug, Clone)]
pub enum ContextMenu {
    Item {
        at: (f32, f32),
        paths: Vec<PathBuf>,
        /// A finger held long opened it, which offers selection mode.
        by_finger: bool,
    },
    Background {
        at: (f32, f32),
        /// The folder on screen; none in a list of files from all over.
        dir: Option<PathBuf>,
    },
    SidebarPlace {
        at: (f32, f32),
        key: String,
        location: Option<Location>,
        section: &'static str,
        is_bookmark: bool,
        device_id: Option<String>,
        is_hidden: bool,
    },
    SidebarEmpty {
        at: (f32, f32),
    },
    Tab {
        at: (f32, f32),
        index: usize,
    },
    Crumb {
        at: (f32, f32),
        location: Location,
    },
    ComputerTile {
        at: (f32, f32),
        device: DiskDevice,
        is_hidden: bool,
    },
    /// Home, the trash or a drive on the desktop, chosen alone.
    DesktopPlace {
        at: (f32, f32),
        special: Box<crate::desktop::specials::SpecialItem>,
    },
    /// What to do with `sources` dropped on `dest`.
    Drop {
        at: (f32, f32),
        dest: PathBuf,
        sources: Vec<PathBuf>,
        movable: bool,
        check_gen: u64,
    },
}

/// Files let go of over a view that takes them into `dest`, as `action`
/// says, at `at` on the window.
#[derive(Debug, Clone)]
pub struct Dropped {
    pub win: WindowId,
    pub dest: Location,
    pub uris: Vec<String>,
    pub action: meridian_toolkit::DropAction,
    pub at: (f32, f32),
}

/// What a drop that asked was answered with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropChoice {
    Copy,
    Move,
    Link,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceBusyAction {
    Eject,
    Lock,
}

#[derive(Debug, Clone)]
pub enum WindowDialog {
    Preferences {
        page: usize,
        query: String,
        terminals: Vec<(String, String)>,
        displays: Vec<String>,
    },
    Properties {
        entry: FileEntry,
        page: usize,
        facts: Option<Arc<Facts>>,
        mode: u32,
        dir_summary: Option<(u64, usize)>,
        /// The levels picked for what a folder holds, files then folders,
        /// each class's 0 leaving it unchanged, while they are being picked.
        enclosed: Option<[[usize; 3]; 2]>,
        /// A folder's Disk page; a file has none.
        disk: Option<DiskPage>,
        summary_gen: u64,
    },
    MultiProperties {
        entries: Vec<FileEntry>,
        summary: Option<(u64, usize)>,
        summary_gen: u64,
    },
    Preview(crate::ui::preview::Preview),
    /// Every tab of the window, to go to, close or open another.
    TabOverview,
    /// A folder to make in `dir`, holding `files` when they are given.
    NewFolder {
        dir: PathBuf,
        name: String,
        files: Vec<PathBuf>,
    },
    /// A document to make in `dir`, a copy of `template` or else empty.
    NewFile {
        dir: PathBuf,
        name: String,
        template: Option<PathBuf>,
    },
    Rename {
        entry: FileEntry,
        name: String,
    },
    BatchRename {
        entries: Vec<FileEntry>,
        mode: usize,
        find: String,
        replace: String,
        add_text: String,
        at_end: bool,
        prefix: String,
        start: u32,
        pad: usize,
    },
    Compress {
        sources: Vec<PathBuf>,
        dir: PathBuf,
        name: String,
        format_idx: usize,
    },
    FolderChooser {
        purpose: Choosing,
        sources: Vec<PathBuf>,
        current: PathBuf,
        entries: Vec<FileEntry>,
        selected: Option<usize>,
        loading: bool,
        generation: u64,
    },
    ConfirmDelete {
        paths: Vec<PathBuf>,
    },
    ConfirmEmptyTrash,
    TrustExecutable {
        path: PathBuf,
        name: String,
        /// The command line a launcher starts, shown before it is trusted.
        runs: Option<String>,
    },
    OpenWith {
        paths: Vec<PathBuf>,
        mime: String,
        search: String,
        apps: Vec<DesktopEntry>,
        /// The apps that open the files' type, by id.
        fitting: Vec<String>,
        /// The app that opens the type now, by id.
        default: Option<String>,
        picked: Option<String>,
        show_all: bool,
        set_default: bool,
    },
    UnlockDevice {
        object_path: String,
        name: String,
        passphrase: Secret,
    },
    DeviceBusy {
        device: Box<DiskDevice>,
        holders: Vec<String>,
        action: DeviceBusyAction,
    },
    DeviceTransfers {
        device: Box<DiskDevice>,
        action: DeviceBusyAction,
        jobs: Vec<(JobId, String, bool)>,
    },
    /// Which columns the list shows beside the names.
    VisibleColumns,
    /// What the grid shows under the names.
    Captions,
    SelectPattern {
        pattern: String,
    },
    /// A tag to make: its name and colour, and while a colour of the user's own is being
    /// picked, what is typed for it.
    NewTag {
        name: String,
        color: String,
        custom: Option<String>,
    },
    /// A colour of the user's own for `tag`, what is typed for it.
    TagColour {
        tag: String,
        text: String,
    },
    RenamePlace {
        place: NamedPlace,
        name: String,
    },
    /// A tag to remove, and how many files it would be taken off.
    RemoveTag {
        name: String,
        carriers: usize,
    },
    ConnectServer(crate::ui::vfs_dialogs::ConnectServerState),
    VfsPrompt(crate::ui::vfs_dialogs::VfsPromptState),
}

/// What a folder's Disk page shows: nothing yet, the disk it is on, or
/// nothing at all where the filesystem cannot say how big it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskPage {
    Reading,
    Read(Arc<crate::disks::DiskFacts>),
    Unknown,
}

/// A sidebar row the user names: a tag, or a bookmark, whose name is a label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NamedPlace {
    Tag(String),
    Bookmark(Location),
}

static NEXT_PANE_ID: AtomicU64 = AtomicU64::new(1);

/// Maximum number of history entries in `PaneState.left` that retain cached
/// search result vectors; older entries re-run their query via `search_again`.
const MAX_LEFT_SEARCH_CACHES: usize = 3;

/// Maximum number of entries retained in a single cached `LeftSearch.results`
/// vector; larger result sets re-run when revisiting history.
const MAX_LEFT_SEARCH_ENTRIES: usize = 1000;

#[derive(Debug, Clone)]
pub struct PaneState {
    pub id: u64,
    pub location: Location,
    pub history: Vec<Location>,
    pub history_pos: usize,
    pub entries: Rc<Vec<FileEntry>>,
    pub loading: bool,
    pub error: Option<String>,
    pub view_mode: ViewMode,
    pub sort_key: SortKey,
    pub sort_reversed: bool,
    pub show_hidden: bool,
    pub selection: Rc<Selection>,
    pub selection_mode: bool,
    pub search_open: bool,
    pub search_filters_height: Option<f32>,
    pub search: SearchQuery,
    pub search_results: Option<Rc<Vec<FileEntry>>>,
    pub location_editing: bool,
    pub location_input: String,
    /// What completes `location_input`, as it was when it was typed.
    pub location_completion: Option<String>,
    /// The Columns view's folders from the start of the path to the one
    /// being viewed, which it lists itself.
    pub strip: Vec<StripColumn>,
    /// The Columns view's column after the folder being viewed: what the
    /// one folder chosen there holds.
    pub strip_next: Option<StripColumn>,
    pub expanded_dirs: Rc<HashSet<PathBuf>>,
    pub expanded_children: HashMap<PathBuf, Vec<FileEntry>>,
    /// The list's rows while a folder is unfolded in it: the entries, each
    /// unfolded folder followed by what it holds. Empty while none is.
    pub tree_rows: Rc<Vec<FileEntry>>,
    /// How far into unfolded folders each of `tree_rows` is.
    pub tree_depths: Rc<Vec<usize>>,
    pub grid_zoom: u32,
    pub list_zoom: u32,
    pub computer_list_mode: bool,
    pub computer_show_hidden: bool,
    pub last_click: Option<(usize, Instant)>,
    /// What to select once the folder is read: what an operation just put there.
    pub pending_select: Vec<PathBuf>,
    /// Whether the first of what is selected once the folder is read becomes the
    /// cursor, brought into sight: files that landed here or were asked to be shown.
    pub reveal: bool,
    /// What was chosen as a band began, which it adds to with Ctrl held.
    pub band_base: Option<Rc<Selection>>,
    /// The widths the list's columns were dragged to, by their keys.
    pub column_widths: Rc<HashMap<&'static str, f32>>,
    /// The width the list's column being resized had as its drag began.
    pub resized_from: Option<f32>,
    /// The file the keys move from: the one they or a press came to last.
    pub cursor: Option<PathBuf>,
    /// Bumped each time the keys move, to bring the cursor into sight.
    pub stepped: u64,
    pub list_scroll_y: f32,
    /// Whether the current folder read started from opening or switching folders.
    pub navigating: bool,
    /// Former cursor row index saved across an in-place reload when items move or vanish.
    pub reload_anchor: Option<usize>,
    pub load_gen: u64,
    /// Sort order `(sort_key, sort_reversed, folders_first)` currently held by `entries`.
    pub load_sort: (SortKey, bool, bool),
    /// Whether the folder being read has handed over any of it yet: until
    /// then what it showed before stays.
    pub listed: bool,
    /// The place what `entries` holds was read from.
    pub listed_at: Option<Location>,
    /// Set to stop reading the folder.
    pub load_cancel: CancelGuard,
    /// Its reading was stopped: what it shows is what had been read, and
    /// changes in the folder leave it be until it is read again.
    pub stopped: bool,
    /// A filesystem or tag change occurred while this pane sat in an inactive
    /// tab; reload lazily when the tab becomes active.
    pub stale: bool,
    /// Bumped whenever arriving thumbnails match an entry displayed by this pane.
    pub thumb_gen: u64,
    /// The thumbnails the folder's files showed before it was read again,
    /// by path, with the time and size they were made for, for the same
    /// files as they come in.
    pub carried: HashMap<PathBuf, (u64, u64, PathBuf)>,
    /// A search still bringing results in.
    pub searching: bool,
    pub search_gen: u64,
    /// Set to stop the search running for it.
    pub search_cancel: CancelGuard,
    /// What it showed as it left each place in its history, for Back and
    /// Forward to bring back.
    pub left: HashMap<usize, Left>,
    /// A search to run again once the folder is read, adding what its
    /// results do not hold yet: one brought back before it had finished,
    /// or one asked to search again.
    pub search_again: bool,
}

/// What a pane showed as it left a place.
#[derive(Debug, Clone)]
pub struct Left {
    pub search: Option<LeftSearch>,
    pub selected: Vec<PathBuf>,
}

/// A search a pane showed as it left a place.
#[derive(Debug, Clone)]
pub struct LeftSearch {
    pub query: SearchQuery,
    pub results: Option<Rc<Vec<FileEntry>>>,
    /// Whether it had found all there was, or was stopped.
    pub finished: bool,
}

impl PaneState {
    pub fn new(location: Location) -> Self {
        let is_computer = location == Location::Computer;
        let (
            view_mode,
            computer_list_mode,
            sort_key,
            sort_reversed,
            show_hidden,
            grid_zoom,
            list_zoom,
        ) = crate::prefs::with_views(|v| {
            let remembered = v
                .remember_view
                .then(|| crate::prefs::remembered_view(&location.to_uri()))
                .flatten();
            let computer_list =
                is_computer && remembered.is_some_and(|(m, _, _)| m == ViewMode::List);
            let (vm, sk, sr) = match remembered {
                Some((m, sk, sr)) if !is_computer => (m, sk, sr),
                _ => (v.view_mode, v.sort_key, v.sort_reversed),
            };
            (
                vm,
                computer_list,
                sk,
                sr,
                v.show_hidden,
                v.grid_zoom,
                v.list_zoom,
            )
        });
        Self {
            id: NEXT_PANE_ID.fetch_add(1, Ordering::Relaxed),
            history: vec![location.clone()],
            history_pos: 0,
            location,
            entries: Rc::new(Vec::new()),
            loading: true,
            error: None,
            view_mode,
            sort_key,
            sort_reversed,
            show_hidden,
            selection: Rc::new(Selection::default()),
            selection_mode: false,
            search_open: false,
            search_filters_height: None,
            search: SearchQuery::default(),
            search_results: None,
            location_editing: false,
            location_input: String::new(),
            location_completion: None,
            strip: Vec::new(),
            strip_next: None,
            expanded_dirs: Rc::new(HashSet::new()),
            expanded_children: HashMap::new(),
            tree_rows: Rc::new(Vec::new()),
            tree_depths: Rc::new(Vec::new()),
            grid_zoom,
            list_zoom,
            computer_list_mode,
            computer_show_hidden: false,
            last_click: None,
            pending_select: Vec::new(),
            reveal: false,
            left: HashMap::new(),
            search_again: false,
            band_base: None,
            column_widths: Rc::new(HashMap::new()),
            resized_from: None,
            cursor: None,
            stepped: 0,
            list_scroll_y: 0.0,
            navigating: true,
            reload_anchor: None,
            load_gen: 0,
            load_sort: (sort_key, sort_reversed, crate::prefs::folders_first()),
            listed: false,
            listed_at: None,
            stopped: false,
            stale: false,
            load_cancel: CancelGuard::new(),
            thumb_gen: 0,
            carried: HashMap::new(),
            searching: false,
            search_gen: 0,
            search_cancel: CancelGuard::new(),
        }
    }

    pub fn visible_entries(&self) -> &[FileEntry] {
        match &self.search_results {
            Some(results) => results.as_slice(),
            None if !self.tree_rows.is_empty() => self.tree_rows.as_slice(),
            None => self.entries.as_slice(),
        }
    }

    pub fn visible_entries_rc(&self) -> Rc<Vec<FileEntry>> {
        match &self.search_results {
            Some(results) => Rc::clone(results),
            None if !self.tree_rows.is_empty() => Rc::clone(&self.tree_rows),
            None => Rc::clone(&self.entries),
        }
    }

    /// The folders the Columns view shows before the one being viewed.
    pub fn strip_chain(&self) -> Vec<PathBuf> {
        if self.view_mode != ViewMode::Columns {
            return Vec::new();
        }
        let mut crumbs = self.location.crumbs();
        crumbs.pop();
        crumbs
            .into_iter()
            .filter_map(|(_, _, location)| location.as_path().map(PathBuf::from))
            .collect()
    }

    /// The folder the Columns view lists after the one being viewed: the
    /// one chosen, while nothing else is.
    pub fn strip_next_dir(&self) -> Option<PathBuf> {
        if self.view_mode != ViewMode::Columns {
            return None;
        }
        let mut chosen = self.selection.chosen();
        let (Some(at), None) = (chosen.next(), chosen.next()) else {
            return None;
        };
        let entry = self.visible_entries().get(at)?;
        entry.is_dir.then(|| entry.path.clone())
    }

    /// How far into unfolded folders the visible entry `at` is.
    pub fn depth(&self, at: usize) -> usize {
        if self.search_results.is_some() {
            return 0;
        }
        self.tree_depths.get(at).copied().unwrap_or(0)
    }

    /// Whether folders unfold in place in the pane's list.
    pub fn unfolds(&self) -> bool {
        self.view_mode == ViewMode::List && crate::prefs::tree_view() && self.location.is_local()
    }

    /// Lays out `tree_rows` again from the entries and the folders unfolded.
    pub fn relist_tree(&mut self) {
        let (mut rows, mut depths) = (Vec::new(), Vec::new());
        if self.unfolds() && !self.expanded_dirs.is_empty() {
            for entry in self.entries.iter() {
                self.unfolded(entry, 0, &mut rows, &mut depths);
            }
        }
        self.tree_rows = Rc::new(rows);
        self.tree_depths = Rc::new(depths);
    }

    pub fn selection_mut(&mut self) -> &mut Selection {
        Rc::make_mut(&mut self.selection)
    }

    pub fn clear_selection(&mut self) {
        if !self.selection.is_empty() {
            Rc::make_mut(&mut self.selection).clear();
        }
    }

    /// [`Self::relist_tree`], what was chosen staying chosen.
    pub fn unfold(&mut self) {
        let before: Vec<PathBuf> = self
            .visible_entries()
            .iter()
            .map(|e| e.path.clone())
            .collect();
        self.relist_tree();
        let after: HashMap<&PathBuf, usize> = self
            .visible_entries()
            .iter()
            .enumerate()
            .map(|(at, entry)| (&entry.path, at))
            .collect();
        let moved: Vec<Option<usize>> =
            before.iter().map(|path| after.get(path).copied()).collect();
        self.selection_mut()
            .remap(|at| moved.get(at).copied().flatten());
    }

    fn unfolded(
        &self,
        entry: &FileEntry,
        depth: usize,
        rows: &mut Vec<FileEntry>,
        depths: &mut Vec<usize>,
    ) {
        rows.push(entry.clone());
        depths.push(depth);
        if entry.is_dir
            && self.expanded_dirs.contains(&entry.path)
            && let Some(children) = self.expanded_children.get(&entry.path)
        {
            for child in children {
                self.unfolded(child, depth + 1, rows, depths);
            }
        }
    }

    pub fn supports_selection_mode(&self) -> bool {
        !matches!(
            self.location,
            Location::Computer | Location::Network | Location::RemoteHost(_)
        )
    }

    pub fn selected_entries(&self) -> Vec<&FileEntry> {
        let list = self.visible_entries();
        self.selection
            .chosen()
            .filter_map(|idx| list.get(idx))
            .collect()
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.selected_entries()
            .into_iter()
            .map(|e| e.path.clone())
            .collect()
    }

    /// Selects `paths` once the folder is read, bringing the first of them into sight.
    pub fn show_once_read(&mut self, paths: Vec<PathBuf>) {
        self.pending_select = paths;
        self.reveal = true;
    }

    /// Leaves location-bar editing and drops any unsubmitted text or completion.
    pub fn cancel_location_edit(&mut self) {
        self.location_editing = false;
        self.location_input.clear();
        self.location_completion = None;
    }

    /// Closes search and reveals `files` in the current folder; returns whether
    /// the folder still needs to be read before `files` can be shown.
    pub fn reveal_here(&mut self, files: Vec<PathBuf>, needs_hidden: bool) -> bool {
        self.stop_search();
        self.search_open = false;
        self.search_filters_height = None;
        self.search_results = None;
        self.search = SearchQuery::default();
        self.cancel_location_edit();
        self.selection_mode = false;
        let unhid = needs_hidden && !self.show_hidden;
        if unhid {
            self.show_hidden = true;
            self.strip.clear();
            self.strip_next = None;
        }
        let present = self
            .visible_entries()
            .iter()
            .find(|e| files.contains(&e.path))
            .map(|e| e.path.clone());
        if !unhid
            && self.listed
            && !self.loading
            && let Some(first) = present
        {
            self.select_paths(&files);
            self.cursor = Some(first);
            self.stepped += 1;
            self.reveal = false;
            return false;
        }
        self.show_once_read(files);
        true
    }

    /// Selects `wanted` among what has been read, and when they are to be shown,
    /// moves the cursor to the first of them listed so far. Returns whether an
    /// item was brought into sight.
    pub fn select_read(&mut self, wanted: &[PathBuf]) -> bool {
        self.select_paths(wanted);
        if !self.reveal {
            return false;
        }
        let first = (self.visible_entries().iter()).find(|e| wanted.contains(&e.path));
        if let Some(first) = first.map(|e| e.path.clone()) {
            self.cursor = Some(first);
            self.stepped += 1;
            true
        } else {
            false
        }
    }

    /// Chooses the items at `paths` in place of the rest: the selection follows files, not
    /// the places they had before a reload or a resort.
    pub fn select_paths(&mut self, paths: &[PathBuf]) {
        let at: Vec<usize> = self
            .visible_entries()
            .iter()
            .enumerate()
            .filter(|(_, e)| paths.contains(&e.path))
            .map(|(i, _)| i)
            .collect();
        self.clear_selection();
        if let Some(&first) = at.first() {
            let selection = self.selection_mut();
            selection.press(first, Modifiers::default());
            if at.len() > 1 {
                selection.band(at, Modifiers::default());
            }
        }
    }

    /// Keeps a valid selection and cursor on search results: chooses the first
    /// hit when none is chosen, and realigns the cursor if it left the list.
    pub fn sync_search_cursor(&mut self) {
        if self.selection.is_empty() && !self.visible_entries().is_empty() {
            let first = self.visible_entries()[0].path.clone();
            self.select_paths(std::slice::from_ref(&first));
            self.cursor = Some(first);
        } else if self
            .cursor
            .as_ref()
            .is_none_or(|c| !self.visible_entries().iter().any(|e| &e.path == c))
        {
            self.cursor = self.selected_paths().into_iter().next();
        }
    }

    pub fn can_go_back(&self) -> bool {
        self.history_pos > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.history_pos + 1 < self.history.len()
    }

    pub fn push_location(&mut self, next: Location) {
        if self.location == next {
            return;
        }
        self.leave();
        self.history.truncate(self.history_pos + 1);
        let kept = self.history.len();
        self.left.retain(|&at, _| at < kept);
        self.history.push(next.clone());
        self.history_pos = self.history.len() - 1;
        self.switch_to(next);
    }

    /// Records the active search as a history step before revealing an item
    /// inside the same folder so Back and Backspace return to the search.
    pub fn record_search_step(&mut self) {
        if !self.search_open {
            return;
        }
        self.leave();
        self.history.truncate(self.history_pos + 1);
        let kept = self.history.len();
        self.left.retain(|&at, _| at < kept);
        self.history.push(self.location.clone());
        self.history_pos = self.history.len() - 1;
    }

    /// Keeps what it shows under its place in the history, as it leaves it.
    pub fn leave(&mut self) {
        let search = self.search_open.then(|| {
            let keep_results = self
                .search_results
                .as_ref()
                .is_some_and(|results| results.len() <= MAX_LEFT_SEARCH_ENTRIES);
            LeftSearch {
                query: self.search.clone(),
                results: keep_results.then(|| self.search_results.clone()).flatten(),
                finished: keep_results && !self.searching,
            }
        });
        let selected = self.selected_paths();
        self.left
            .insert(self.history_pos, Left { search, selected });
        self.evict_old_left_searches();
    }

    fn evict_old_left_searches(&mut self) {
        let mut cached_steps: Vec<(usize, usize)> = self
            .left
            .iter()
            .filter_map(|(&step, left)| {
                left.search
                    .as_ref()
                    .is_some_and(|s| s.results.is_some())
                    .then_some((step.abs_diff(self.history_pos), step))
            })
            .collect();
        if cached_steps.len() <= MAX_LEFT_SEARCH_CACHES {
            return;
        }
        cached_steps.sort_unstable_by(|a, b| b.cmp(a));
        let drop_count = cached_steps.len() - MAX_LEFT_SEARCH_CACHES;
        for (_, step) in cached_steps.into_iter().take(drop_count) {
            if let Some(left) = self.left.get_mut(&step)
                && let Some(search) = left.search.as_mut()
            {
                search.results = None;
                search.finished = false;
            }
        }
    }

    /// Brings back what it showed at its place in the history as it left,
    /// falling back to the immediate child folder passed through on `came_from`.
    pub fn come_back(&mut self) {
        self.come_back_from(None);
    }

    pub fn come_back_from(&mut self, came_from: Option<&Location>) {
        let left = self.left.get(&self.history_pos).cloned();
        let mut selected = left
            .as_ref()
            .map(|l| l.selected.clone())
            .unwrap_or_default();
        if let Some(LeftSearch {
            query,
            results,
            finished,
        }) = left.and_then(|l| l.search)
        {
            self.search_open = true;
            self.search_again = !finished && !query.is_empty();
            self.search = query;
            self.search_results = results;
        } else if selected.is_empty()
            && let (Some(anc), Some(from)) = (
                self.location.as_path(),
                came_from.and_then(Location::as_path),
            )
            && let Some(first) = from
                .strip_prefix(anc)
                .ok()
                .and_then(|rel| rel.components().next())
        {
            selected.push(anc.join(first));
        }
        if self.search_results.is_some() && !selected.is_empty() {
            self.select_paths(&selected);
            self.cursor = self
                .visible_entries()
                .iter()
                .find(|e| selected.contains(&e.path))
                .map(|e| e.path.clone());
            if self.cursor.is_some() {
                self.stepped += 1;
            }
        }
        self.reveal = !selected.is_empty();
        self.pending_select = selected;
    }

    /// Whether going back leads to the search this place was opened from.
    pub fn opened_from_search(&self) -> bool {
        self.history_pos
            .checked_sub(1)
            .and_then(|before| self.left.get(&before))
            .is_some_and(|left| left.search.is_some())
    }

    /// Ends the search it shows, choosing in the folder what was chosen
    /// among the results: each result itself, or the folder here that holds
    /// it.
    pub fn end_search(&mut self) {
        self.stop_search();
        let chosen = self.selected_paths();
        if self.search_results.take().is_none() {
            return;
        }
        let mut keep: Vec<PathBuf> = Vec::new();
        if let Some(dir) = self.location.as_path() {
            for path in chosen {
                let toward = path
                    .strip_prefix(dir)
                    .ok()
                    .and_then(|rest| rest.components().next())
                    .map_or(path.clone(), |first| dir.join(first));
                if !keep.contains(&toward) {
                    keep.push(toward);
                }
            }
        } else {
            keep = chosen;
        }
        self.select_paths(&keep);
        if let Some(first) = self
            .visible_entries()
            .iter()
            .find(|e| keep.contains(&e.path))
            .map(|e| e.path.clone())
        {
            self.cursor = Some(first);
            self.stepped += 1;
        } else {
            self.cursor = None;
        }
        if self.loading {
            self.pending_select = keep;
            self.reveal = !self.pending_select.is_empty();
        }
    }

    /// Stops reading the folder, keeping what has come.
    pub fn stop_listing(&mut self) {
        self.stopped = true;
        self.load_cancel.cancel();
        self.load_gen += 1;
        self.loading = false;
        self.carried.clear();
        if !self.listed && self.listed_at.as_ref() != Some(&self.location) {
            Rc::make_mut(&mut self.entries).clear();
            self.relist_tree();
            self.listed_at = Some(self.location.clone());
        }
        self.listed = true;
        let wanted = std::mem::take(&mut self.pending_select);
        if !wanted.is_empty() {
            self.select_read(&wanted);
        }
        self.reveal = false;
    }

    /// Stops the search running, keeping what it found.
    pub fn stop_search(&mut self) {
        self.search_cancel.cancel();
        self.searching = false;
        self.search_gen += 1;
    }

    pub fn switch_to(&mut self, next: Location) {
        self.stop_search();
        self.location = next;
        self.clear_selection();
        self.selection_mode = false;
        self.search_open = false;
        self.search_filters_height = None;
        self.search_results = None;
        self.search = SearchQuery::default();
        self.cursor = None;
        self.list_scroll_y = 0.0;
        self.cancel_location_edit();
        if !self.expanded_dirs.is_empty() {
            self.expanded_dirs = Rc::new(HashSet::new());
        }
        self.expanded_children.clear();
        self.tree_rows = Rc::new(Vec::new());
        self.tree_depths = Rc::new(Vec::new());
        self.strip_next = None;
        self.navigating = true;
        self.reload_anchor = None;
        self.loading = true;
        self.stale = false;
        self.error = None;
        if crate::prefs::remember_view()
            && let Some((mode, sort, rev)) = crate::prefs::remembered_view(&self.location.to_uri())
        {
            if self.location == Location::Computer {
                self.computer_list_mode = mode == ViewMode::List;
            } else {
                self.view_mode = mode;
                self.sort_key = sort;
                self.sort_reversed = rev;
            }
        }
    }
}

/// A folder listed in the Columns view beside the one being viewed.
#[derive(Debug, Clone)]
pub struct StripColumn {
    pub dir: PathBuf,
    /// What it holds, once read.
    pub entries: Option<Rc<Vec<FileEntry>>>,
}

static NEXT_TAB_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct TabState {
    pub id: u64,
    pub active_pane: usize,
    pub panes: Vec<PaneState>,
    pub split_ratio: f32,
    pub split_width: f32,
    pub split_drag_from: Option<f32>,
    pub narrow_restore_pane: Option<usize>,
}

impl TabState {
    pub fn new(location: Location) -> Self {
        Self {
            id: NEXT_TAB_ID.fetch_add(1, Ordering::Relaxed),
            active_pane: 0,
            panes: vec![PaneState::new(location)],
            split_ratio: 0.5,
            split_width: 0.0,
            split_drag_from: None,
            narrow_restore_pane: None,
        }
    }

    pub fn pane(&self) -> &PaneState {
        &self.panes[self.active_pane.min(self.panes.len().saturating_sub(1))]
    }

    pub fn pane_mut(&mut self) -> &mut PaneState {
        let idx = self.active_pane.min(self.panes.len().saturating_sub(1));
        &mut self.panes[idx]
    }

    pub fn title(&self) -> String {
        self.pane().location.display_name()
    }
}

/// A sidebar section whose rows can be reordered by drag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarSection {
    Bookmarks,
    Tags,
}

/// Live drag state while a sidebar bookmark or tag row is being reordered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarDrag {
    pub win: WindowId,
    pub section: SidebarSection,
    /// Stable key of the dragged row: bookmark URI or tag name.
    pub item: String,
    /// Current preview index within the section's visible movable rows.
    pub at: usize,
}

/// A tab dragged, from where its drag began to where it is now.
#[derive(Debug, Clone, Copy)]
pub struct TabDrag {
    pub from: (WindowId, usize),
    /// The tab its window showed as its drag began.
    pub shown: usize,
    pub at: (WindowId, usize),
    /// The window the drag opened for it, once it left every other.
    pub detached: Option<WindowId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BandPick {
    pub cells: Vec<usize>,
    pub keys: Modifiers,
    pub ended: bool,
}

impl From<Band> for BandPick {
    fn from(band: Band) -> Self {
        Self {
            cells: band.cells,
            keys: band.keys,
            ended: band.ended,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DragStep {
    pub phase: DragPhase,
    pub dx: f32,
    pub dy: f32,
    pub x: f32,
    pub y: f32,
    pub keys: Modifiers,
}

impl From<Drag> for DragStep {
    fn from(drag: Drag) -> Self {
        Self {
            phase: drag.phase,
            dx: drag.dx,
            dy: drag.dy,
            x: drag.x,
            y: drag.y,
            keys: drag.keys,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopOutput {
    pub name: String,
    pub description: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl From<Output> for DesktopOutput {
    fn from(output: Output) -> Self {
        Self {
            name: output.name,
            description: output.description,
            x: output.x,
            y: output.y,
            width: output.width,
            height: output.height,
        }
    }
}

pub struct WindowState {
    pub id: WindowId,
    pub kind: WindowKind,
    pub details_visible: bool,
    pub window_size: Option<(f32, f32)>,
    pub narrow: bool,
    pub tabs: Vec<TabState>,
    pub active_tab: usize,
    pub closed_tabs: Vec<Location>,
    pub sidebar_show_hidden: bool,
    pub context_menu: Option<ContextMenu>,
    pub dialog: Option<WindowDialog>,
    pub details_path: Option<PathBuf>,
    pub details_facts: Option<Arc<Facts>>,
    pub toast: Option<ToastNotice>,
    /// The toolbar left out the edit button beside the path for want of
    /// room, and the window menu holds it.
    pub edit_left_out: bool,
    pub maximized: bool,
    pub last_size: Option<(u32, u32)>,
}

#[cfg(test)]
impl WindowState {
    pub(crate) fn test_window(tab: TabState, size: (f32, f32)) -> Self {
        Self {
            id: WindowId(1),
            kind: WindowKind::Window,
            details_visible: false,
            window_size: Some(size),
            narrow: false,
            tabs: vec![tab],
            active_tab: 0,
            closed_tabs: Vec::new(),
            sidebar_show_hidden: false,
            context_menu: None,
            dialog: None,
            details_path: None,
            details_facts: None,
            toast: None,
            edit_left_out: false,
            maximized: false,
            last_size: None,
        }
    }
}

/// A window of the file manager, or the desktop's icons on a layer under
/// every window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowKind {
    Window,
    Desktop,
}

#[derive(Debug, Clone)]
pub struct ToastNotice {
    pub id: u64,
    pub message: String,
    pub action: Option<ToastAction>,
}

/// What a folder is chosen for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choosing {
    CopyTo,
    MoveTo,
    ExtractTo,
}

/// What the files on the clipboard are pasted as, and where.
#[derive(Debug, Clone)]
pub enum Pasting {
    /// Copied or moved, as they were taken, into the folder on screen.
    Here,
    /// The same, into a folder in it.
    Into(PathBuf),
    /// Links to them, in the folder on screen.
    Links,
}

/// What a toast's button does.
#[derive(Debug, Clone)]
pub enum ToastAction {
    Undo,
    /// Goes to the folder and selects the files there.
    Show(PathBuf, Vec<PathBuf>),
    /// Forces unmount of a managed VFS mount `(mount_id, display_name)`.
    ForceDisconnect(String, String),
}

/// An answer to the question a file operation asks.
#[derive(Debug, Clone)]
pub enum Reply {
    Conflict(Resolution),
    Error(ErrorChoice),
    Delete(bool),
    Understood,
    /// Whether the password typed is given, or the asking given up.
    Password(bool),
}

impl WindowState {
    pub fn tab(&self) -> &TabState {
        &self.tabs[self.active_tab.min(self.tabs.len().saturating_sub(1))]
    }

    pub fn tab_mut(&mut self) -> &mut TabState {
        let idx = self.active_tab.min(self.tabs.len().saturating_sub(1));
        &mut self.tabs[idx]
    }

    pub fn pane(&self) -> &PaneState {
        self.tab().pane()
    }

    pub fn pane_mut(&mut self) -> &mut PaneState {
        self.tab_mut().pane_mut()
    }
}

#[derive(Debug, Clone)]
pub struct SidebarMenuTarget {
    pub win: WindowId,
    pub at: (f32, f32),
    pub key: String,
    pub location: Option<Location>,
    pub section: &'static str,
    pub is_bookmark: bool,
    pub device_id: Option<String>,
    pub is_hidden: bool,
}

#[derive(Debug, Clone)]
pub struct StripMenuTarget {
    pub win: WindowId,
    pub pane: usize,
    pub dir: PathBuf,
    pub item: Option<PathBuf>,
    pub at: (f32, f32),
    pub by_finger: bool,
}

#[derive(Debug, Clone)]
pub enum Message {
    // Window chrome and lifecycle
    WindowChanged {
        win: WindowId,
        width: f32,
        height: f32,
        maximized: bool,
        active: bool,
    },
    ClockFormatChanged(bool),
    CornerScaleChanged(f32),
    ToggleDetails(WindowId),
    CloseWindow(WindowId),
    Quit,
    ForceQuit,
    ShowOperations,
    NewWindow(Option<Location>),
    OpenArguments(Vec<String>),
    OpenTargets(Vec<meridian_toolkit::OpenTarget>),

    // Tabs and panes
    NewTab(WindowId, Option<Location>),
    SelectTab(WindowId, usize),
    OpenTabOverview(WindowId),
    CloseTab(WindowId, usize),
    CloseActiveTab(WindowId),
    OpenTabMenu(WindowId, usize, (f32, f32)),
    OpenCrumbMenu(WindowId, Location, (f32, f32)),
    CopyLocation(WindowId, Location),
    MoveTab(WindowId, usize, bool),
    MoveTabToNewWindow(WindowId, usize),
    /// The drag of the tab at an index of a window's bar, on its way.
    DragTab(WindowId, usize, DragPhase),
    /// The tab dragged is over a window's bar, before the tab at an index.
    TabOver(WindowId, usize),
    /// The tab dragged left every window, for one of its own.
    DetachTab,
    CloseOtherTabs(WindowId, usize),
    RestoreClosedTab(WindowId),
    ToggleSplitPane(WindowId),
    FocusPane(WindowId, usize),
    InPane(WindowId, usize, Box<Message>),
    ListScrolled(WindowId, usize, f32),
    SplitSized(WindowId, f32),
    DragSplit(WindowId, DragStep),

    // Navigation and toolbar
    Navigate(WindowId, usize, Location),
    GoBack(WindowId),
    GoForward(WindowId),
    GoUp(WindowId),
    Reload(WindowId),
    StartEditLocation(WindowId),
    EditLocationInput(WindowId, String),
    /// What completes the location typed, the text it completes first.
    LocationCompleted(WindowId, String, String),
    SubmitLocation(WindowId),
    CancelEditLocation(WindowId),
    ToggleSearch(WindowId),
    SearchInput(WindowId, String),
    SearchKindChanged(WindowId, SearchKind),
    SearchDateChanged(WindowId, SearchDate),
    SearchMatchChanged(WindowId, SearchMatch),
    SearchFiltersSized(WindowId, usize, f32),
    ClearSearch(WindowId),
    FocusSearchResults(WindowId),
    /// Back to the search the folder was opened from, else up to its parent.
    BackOrUp(WindowId),

    // Async loading results
    /// What a folder read handed over since it last did, and whether it
    /// has ended.
    FolderLoaded {
        win: WindowId,
        tab: usize,
        pane: usize,
        generation: u64,
        entries: Vec<FileEntry>,
        error: Option<String>,
        finished: bool,
    },
    /// What a search found since it last told, and whether it has ended.
    SearchLoaded {
        win: WindowId,
        tab: usize,
        pane: usize,
        generation: u64,
        entries: Vec<FileEntry>,
        finished: bool,
    },
    /// Files among a pane's search results found gone.
    SearchGone {
        win: WindowId,
        tab: usize,
        pane: usize,
        generation: u64,
        gone: Vec<PathBuf>,
    },
    /// Stop the folder or the search coming in, keeping what has.
    Stop(WindowId),
    /// Thumbnails ready since the last batch: `(path, modified_seconds, thumb)`.
    ThumbnailsReady(Vec<(PathBuf, u64, PathBuf)>),
    DetailsFactsReady {
        win: WindowId,
        path: PathBuf,
        facts: Option<Arc<Facts>>,
    },
    DevicesChanged,
    DevicesRefreshed(u64, Vec<DiskDevice>),
    TrashFullRefreshed(bool),
    DirWatchedChanged(PathBuf),

    // View mode, sorting, zoom
    CycleViewMode(WindowId),
    SetViewMode(WindowId, ViewMode),
    SetSort(WindowId, SortKey, bool),
    ToggleSortColumn(WindowId, SortKey),
    ToggleHidden(WindowId),
    ZoomIn(WindowId),
    ZoomOut(WindowId),
    /// The wheel turned with Ctrl held over a pane, by whole notches
    /// toward zooming in.
    ZoomPane(WindowId, usize, i32),
    ZoomReset(WindowId),
    ToggleTreeDir(WindowId, usize, PathBuf),
    /// The folder at the list's cursor unfolded, or folded; folded already,
    /// the cursor goes to the folder holding it.
    UnfoldAtCursor(WindowId, usize, bool),
    OpenVisibleColumns(WindowId),
    /// Shows the list's column keyed so, or hides it when it shows.
    ToggleColumn(&'static str),
    OpenCaptions(WindowId),
    /// Puts the caption keyed so in the line at the index under the grid's names.
    SetCaption(usize, &'static str),
    /// What an unfolded folder holds, read off the main thread.
    TreeDirLoaded(WindowId, usize, PathBuf, Vec<FileEntry>),
    /// Goes to a folder and chooses the item at the path in it once read.
    NavigateChoosing(WindowId, usize, Location, PathBuf),
    /// What a folder of the Columns view holds, read off the main thread.
    StripLoaded {
        win: WindowId,
        dir: PathBuf,
        entries: Vec<FileEntry>,
    },
    /// A folder chosen in the Columns view stayed chosen long enough to be
    /// read.
    StripNextDue(WindowId, PathBuf),

    // Selection and activation
    ItemClick(WindowId, usize, usize, Modifiers),
    BandSelect(WindowId, usize, BandPick),
    /// The edge of the list's column with this key dragged, the width it
    /// was drawn at, the delta width, and whether the drag ended.
    ColumnResize(WindowId, usize, &'static str, f32, f32, bool),
    Step(WindowId, usize, usize, Modifiers),
    /// Ctrl+Space: the file the keys came to chosen or let go of.
    ToggleCursor(WindowId),
    TypeToSearch(WindowId, String),
    /// Another program's copy took the place of the files cut.
    ClipboardFilesLost,
    ItemActivate(WindowId, usize, usize),
    SelectAll(WindowId),
    InvertSelection(WindowId),
    ClearSelection(WindowId),
    EnterSelectionMode(WindowId),
    ExitSelectionMode(WindowId),
    ToggleSelectionMode(WindowId),
    OpenSelected(WindowId),

    // Context menus
    /// A file's menu at a place, opened by a finger held long or not.
    OpenItemMenu(WindowId, usize, usize, (f32, f32), bool),
    OpenBgMenu(WindowId, usize, (f32, f32)),
    OpenStripMenu(Box<StripMenuTarget>),
    OpenSidebarPlaceMenu(Box<SidebarMenuTarget>),
    OpenSidebarEmptyMenu(WindowId, (f32, f32)),
    OpenComputerTileMenu(WindowId, Box<DiskDevice>, bool, (f32, f32)),
    EditLeftOut(WindowId, bool),
    DismissMenu(WindowId),

    // File actions
    CopySelected(WindowId),
    CutSelected(WindowId),
    Paste(WindowId),
    PasteInto(WindowId, PathBuf),
    PasteLinks(WindowId),
    ClipboardFilesReady(WindowId, Pasting, Option<meridian_toolkit::ClipboardFiles>),
    PropertiesDiskReady(WindowId, PathBuf, Option<crate::disks::DiskFacts>),
    /// The disk tool, opened on a block device.
    OpenInDisks(String),
    /// The picture on the clipboard, read to be saved into the folder.
    ClipboardImageReady(WindowId, PathBuf, Option<meridian_toolkit::ClipboardImage>),
    TransferToOtherPane(WindowId, bool),
    OpenItemLocation(WindowId, bool),
    OpenInNewTabs(WindowId),
    OpenInNewWindows(WindowId),
    RunSelected(WindowId),
    SetStarred(WindowId, Vec<PathBuf>, bool),
    OpenNewFolderWithSelection(WindowId),
    TrashSelected(WindowId),
    RestoreSelected(WindowId),
    AskDeleteSelected(WindowId),
    ConfirmDelete(WindowId),
    AskEmptyTrash(WindowId),
    ConfirmEmptyTrash(WindowId),
    CreateLink(WindowId),
    OpenTerminal(WindowId, Option<PathBuf>),
    ToggleStar(WindowId, PathBuf),
    /// The tag put on the files, or taken off them.
    TagFiles(WindowId, Vec<PathBuf>, String, bool),
    Tagged(WindowId, Box<crate::tags::Tagging>),
    SetTagColour(WindowId, String, String),
    /// A colour of the user's own picked for a tag, or for the one being made.
    OpenTagColour(WindowId, Option<String>),
    TagColourInput(WindowId, String),
    TagColourPicked(WindowId, u32),
    TagColourClosed(WindowId),
    OpenNewTag(WindowId),
    NewTagInput(WindowId, String),
    NewTagColour(WindowId, String),
    ConfirmNewTag(WindowId),
    AskRemoveTag(WindowId, String),
    ConfirmRemoveTag(WindowId),
    /// A tag's files rewritten: renamed to the second, or removed for none.
    Retagged(String, Option<String>),
    OpenRenamePlace(WindowId, NamedPlace),
    RenamePlaceInput(WindowId, String),
    ConfirmRenamePlace(WindowId),
    AddBookmark(WindowId, Location),
    RemoveBookmark(WindowId, Location),
    /// A bookmark dragged before or after another.
    MoveBookmark(Location, Location, bool),
    /// A tag dragged before or after another.
    MoveTag(String, String, bool),
    /// A sidebar bookmark or tag row lifted, moved, dropped, or refused during drag.
    DragSidebarItem(WindowId, SidebarSection, String, usize, DragPhase),
    /// A dragged sidebar row carried over a slot index in its section.
    SidebarItemOver(WindowId, SidebarSection, usize),
    /// A dragged sidebar row dropped onto a slot (or onto its own recessed slot for `None`),
    /// with an optional direct-move fallback when no live drag session was active.
    DropSidebarItem(
        WindowId,
        SidebarSection,
        Option<usize>,
        Option<Box<Message>>,
    ),
    /// Files dropped on the sidebar's room beside its rows: its folders
    /// are bookmarked.
    BookmarkFolders(WindowId, Vec<PathBuf>),
    /// The displays the desktop may be shown on.
    DesktopOutputs(Vec<DesktopOutput>),
    /// Asks the file chooser for a picture to set as a folder's icon.
    PickIcon(WindowId, PathBuf),
    /// Sets a picture as a folder's icon, or with none gives it back the
    /// icon of its type.
    SetIcon(WindowId, PathBuf, Option<PathBuf>),
    /// A folder's icon was set, or could not be.
    IconSet(WindowId, PathBuf, bool),
    /// Captions read off-thread for the desktop's special items.
    DesktopPlaceFacts(HashMap<String, crate::ui::desktop::PlaceFacts>),
    /// What the desktop's surface on this display told.
    DesktopOn(String, Box<Message>),
    /// Home, the trash or a drive opened from the desktop, by its id.
    DesktopOpenSpecial(WindowId, String),
    /// Mount a drive from the desktop (`open`: whether to open it once mounted).
    DesktopMountDevice(WindowId, Box<DiskDevice>, bool),
    /// Home, the trash or a drive on the desktop pressed, by its id.
    DesktopSpecialClick(WindowId, String, Modifiers),
    DesktopSpecialMenu(WindowId, String, (f32, f32)),
    /// Files' icons taken up by a drag, from where it came down on the
    /// surface, with the URIs carried; the menu goes and source items dim.
    DragBegan(WindowId, (f32, f32), Rc<[String]>),
    /// A file drag ended or was refused (`true` on cancel); source dimming clears.
    DragEnded(WindowId, bool),
    /// The pointer dragged over the empty desktop, drawing a band.
    DesktopBand(WindowId, DragStep),
    /// Home, the trash or a drive on the desktop dragged by the pointer.
    DesktopPlaceDrag(WindowId, String, DragStep),
    /// The desktop's places chosen, and its files with them, let go at a
    /// point of the display it was let go on.
    DesktopPlacesDropped(WindowId, (f32, f32)),
    /// An arrow struck on the desktop, as a step on the screen, Shift held
    /// to add the icon it comes to.
    DesktopStep(WindowId, (f64, f64), bool),
    /// The desktop's standalone Space Preview window was resized.
    DesktopPreviewSized(WindowId, (f32, f32)),
    /// Menu or Shift+F10 struck on the desktop.
    DesktopContextMenuKey(WindowId),
    /// Luminance of the wallpaper behind a desktop layer surface, 0..=1.
    DesktopBehind(String, f32),
    /// Letters typed on the desktop, to jump to the name they start.
    DesktopType(WindowId, String),
    SetDesktopArrangement(WindowId, crate::enums::Arrangement),
    SetDesktopSort(WindowId, SortKey),
    ToggleDesktopSortReversed(WindowId),
    /// The desktop's icons lined up once in its sort order, to stay there.
    SortDesktopNow(WindowId),
    ExtractSelected(WindowId),
    RunDropIn(WindowId, Box<DesktopEntry>, Vec<PathBuf>),
    CreateFromTemplate(WindowId, PathBuf),
    DropFiles(Box<Dropped>),
    /// The files a drop asked about, copied, moved or linked into the folder.
    DropAs(WindowId, PathBuf, Vec<PathBuf>, DropChoice),
    Undo(WindowId),

    // Sidebar / Computer actions
    HideSidebarPlace(WindowId, String, bool),
    ToggleSidebarShowHidden(WindowId),
    HideComputerPlace(WindowId, String, bool),
    ToggleComputerShowHidden(WindowId),
    ActivateDevice(WindowId, Box<DiskDevice>),
    EjectDevice(WindowId, Box<DiskDevice>),
    ForceEjectDevice(WindowId, Box<DiskDevice>),
    LockDevice(WindowId, Box<DiskDevice>),
    ForceLockDevice(WindowId, Box<DiskDevice>),
    QueueDeviceAction(WindowId, Box<DiskDevice>, DeviceBusyAction),
    CancelTransfersAndDeviceAction(WindowId, Box<DiskDevice>, DeviceBusyAction),
    DeviceOpSlow(WindowId, String, u64, String),
    DeviceMounted(WindowId, String, Result<PathBuf, crate::disks::MountError>),
    DesktopDeviceMounted(
        WindowId,
        String,
        bool,
        Result<PathBuf, crate::disks::MountError>,
    ),
    DeviceLocked(
        WindowId,
        Box<DiskDevice>,
        bool,
        Result<(), crate::disks::UnmountError>,
    ),
    DeviceUnmounted(
        WindowId,
        Option<String>,
        Option<(String, String)>,
        Option<Box<DiskDevice>>,
        Result<UnmountOutcome, UnmountError>,
    ),
    ForceDisconnect(WindowId, String, String),
    ForgetServer(WindowId, String),
    OpenConnectServer(WindowId),
    ConnectServerAction(WindowId, crate::ui::vfs_dialogs::ConnectAction),
    VfsPromptRequested(
        WindowId,
        Box<spiral_vfs_common::PromptRequest>,
        Arc<
            std::sync::Mutex<
                Option<futures_channel::oneshot::Sender<spiral_vfs_common::PromptReply>>,
            >,
        >,
    ),
    VfsPromptAction(WindowId, crate::ui::vfs_dialogs::PromptAction),
    VfsMounted {
        win: WindowId,
        tab: usize,
        pane: usize,
        generation: u64,
        target: spiral_vfs_common::RemoteUri,
        from_connect: bool,
        outcome: Result<spiral_vfs_common::MountInfo, crate::vfs::VfsError>,
    },
    VfsDiscoveredRefreshed(Vec<spiral_vfs_common::DiscoveredEntry>),
    VfsEventReceived(crate::vfs::VfsEvent),

    // Dialogs
    OpenPreferences(WindowId),
    SetPreferencesPage(WindowId, usize),
    SetPreferencesSearch(WindowId, String),
    /// The preferences opened at the page of this index.
    OpenPreferencesAt(WindowId, usize),
    OpenProperties(WindowId, Option<Box<FileEntry>>),
    OpenPropertiesForPath(WindowId, PathBuf),
    PropertiesTargetLoaded(WindowId, u64, Option<Box<FileEntry>>),
    DropMovableChecked(WindowId, u64, bool),
    ModeApplied(WindowId, PathBuf, u32, bool),
    FolderModeRefreshed(PathBuf, u32),
    ConflictFilesLoaded(JobId, Option<Box<(FileEntry, FileEntry)>>),
    ShowToast(WindowId, String),
    SetPropertiesPage(WindowId, usize),
    PropertiesSummaryReady(WindowId, u64, u64, usize),
    ToggleExecutableBit(WindowId, PathBuf),
    /// The access level of a class of the file in Properties, by its shift.
    SetAccessLevel(WindowId, u32, usize),
    OpenEnclosedAccess(WindowId),
    /// For folders or files, a class, and the level picked for it.
    SetEnclosedAccess(WindowId, bool, usize, usize),
    ConfirmEnclosedAccess(WindowId),
    DismissEnclosedAccess(WindowId),
    OpenPreview(WindowId),
    /// What the preview of the window's `generation`th file shows, once loaded.
    PreviewLoaded {
        win: WindowId,
        generation: u64,
        shown: crate::ui::preview::Shown,
    },
    /// The file before (-1) or after (1) the one previewed, folders passed over.
    PreviewStep(WindowId, isize),
    /// Load the `generation`th file previewed, once it has stayed chosen for a moment.
    PreviewSettled(WindowId, u64),
    /// Show the `generation`th file's preview, whatever has come of loading it.
    PreviewReveal(WindowId, u64),
    /// The picture at the path, which the preview of its `generation`th file shows, is
    /// read and ready to draw.
    PreviewPictureRead {
        win: WindowId,
        generation: u64,
        path: PathBuf,
    },
    PreviewOpen(WindowId),
    PreviewPage(WindowId, isize),
    /// A page of the PDF previewed drawn, for its `generation`th file.
    PreviewPageDrawn {
        win: WindowId,
        generation: u64,
        page: usize,
        drawn: Option<crate::ui::preview::RenderedPage>,
    },
    /// Zoom the picture previewed by a factor, or back to the fit with 0.
    PreviewZoom(WindowId, f32),
    PreviewZoomToggle(WindowId),
    PreviewPinch(WindowId, meridian_toolkit::Pinch),
    PreviewScroll(WindowId, meridian_toolkit::ScrollDelta),
    PreviewPan(WindowId, DragStep),
    PreviewVideo(WindowId, VideoEvent),
    PreviewVideoTick(WindowId, u64),
    OpenNewFolder(WindowId),
    NewFolderInput(WindowId, String),
    ConfirmNewFolder(WindowId),
    OpenNewFile(WindowId),
    NewFileInput(WindowId, String),
    ConfirmNewFile(WindowId),
    OpenRename(WindowId),
    RenameInput(WindowId, String),
    ConfirmRename(WindowId),
    BatchRenameMode(WindowId, usize),
    BatchRenameFind(WindowId, String),
    BatchRenameReplace(WindowId, String),
    BatchRenameAdd(WindowId, String),
    BatchRenameAtEnd(WindowId, bool),
    BatchRenamePrefix(WindowId, String),
    BatchRenameStart(WindowId, f64),
    BatchRenamePad(WindowId, f64),
    ConfirmBatchRename(WindowId),
    OpenCompress(WindowId),
    CompressName(WindowId, String),
    CompressFormat(WindowId, usize),
    ConfirmCompress(WindowId),
    OpenFolderChooser(WindowId, Choosing),
    FolderChooserOpen(WindowId, PathBuf),
    FolderChooserLoaded {
        win: WindowId,
        generation: u64,
        dir: PathBuf,
        entries: Vec<FileEntry>,
    },
    FolderChooserSelect(WindowId, usize),
    ConfirmFolderChooser(WindowId),
    OpenWithDialog(WindowId, Vec<PathBuf>, String),
    OpenWithSearch(WindowId, String),
    OpenWithToggleDefault(WindowId),
    OpenWithToggleAll(WindowId),
    /// An app picked in Open With, by id.
    OpenWithChoose(WindowId, String),
    OpenWithPick(WindowId, Box<DesktopEntry>),
    ConfirmTrustExecutable(WindowId, PathBuf),
    UnlockPassphrase(WindowId, Secret),
    ConfirmUnlock(WindowId),
    OpenSelectPattern(WindowId),
    SelectPatternInput(WindowId, String),
    ConfirmSelectPattern(WindowId),
    PauseJob(JobId),
    ResumeJob(JobId),
    CancelJob(JobId),
    DismissDialog(WindowId),
    DismissToast(WindowId),

    // Preferences changes
    PrefSizeUnits(SizeUnits),
    PrefClickPolicy(ClickPolicy),
    PrefDateFormat(DateFormat),
    PrefFoldersFirst,
    PrefTreeView,
    PrefColumnView,
    PrefRememberView,
    PrefGuessView,
    PrefShowRoot,
    PrefShowFavorites,
    PrefShowComputer,
    PrefShowComputerSummary,
    PrefUseNetwork,
    PrefStartLocation(StartLocation),
    PrefUseTags,
    PrefThumbnails(Scope),
    PrefRecursiveSearch(Scope),
    PrefItemCounts(Scope),
    PrefThumbnailLimit(f64),
    PrefAskOnDrop,
    PrefShowDeletePerm,
    PrefShowCreateLink,
    PrefShowOpenNewTab,
    PrefShowOpenNewWindow,
    PrefShowCopyTo,
    PrefShowMoveTo,
    PrefTerminal(String),
    PrefDesktopArrangement(Arrangement),
    PrefDesktopSortKey(SortKey),
    PrefDesktopSortReversed,
    PrefDesktopAlignment(Alignment),
    PrefDesktopIconSize(f64),
    PrefDesktopIconSpacing(f64),
    PrefDesktopShowHome,
    PrefDesktopShowTrash,
    PrefDesktopShowDrives,
    PrefDesktopEveryDisplay,
    PrefDesktopMainDisplay(String),
    PrefDesktopShowCaptions,
    RevealFromProperties(WindowId, PathBuf, Option<PathBuf>),
    SettingsReloaded,

    // The question a file operation asks
    QuestionName(Option<String>),
    QuestionApplyAll,
    QuestionPassword(Secret),
    Answer(Reply),
    ForgetFinishedJobs,
    Redo(WindowId),
    ShowFiles(WindowId, PathBuf, Vec<PathBuf>),

    // Background job and D-Bus streams
    JobEventReceived(Arc<std::sync::Mutex<Option<JobEvent>>>),
    TransferEvent(TransferEvent),
    TransfersFlushed,
    NotificationAction(meridian_toolkit::notifications::NotificationAction),
    BackgroundNotifyDone,
    FileManager1(FileManager1Request),
    FileManager1PropertiesLoaded {
        entries: Vec<FileEntry>,
    },
    /// Request a UI redraw when an off-thread icon raster or theme change completes.
    Redraw,
    Noop,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_selection_stays_on_its_files_when_they_are_put_in_another_order() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        let mut pane = PaneState::new(Location::Path(dir.path().to_path_buf()));
        pane.entries = Rc::new(
            ["a.txt", "b.txt", "c.txt"]
                .iter()
                .filter_map(|n| crate::entry::inspect_path(&dir.path().join(n), false))
                .collect(),
        );
        pane.selection_mut().press(0, Modifiers::default());
        let chosen = pane.selected_paths();
        Rc::make_mut(&mut pane.entries).reverse();
        pane.select_paths(&chosen);
        assert_eq!(pane.selected_paths(), vec![dir.path().join("a.txt")]);
        assert!(pane.selection.is_chosen(2));
    }

    #[test]
    fn leave_caps_cached_search_results_by_count_and_size() {
        let mut pane = PaneState::new(Location::Path(PathBuf::from("/tmp/root")));
        pane.loading = false;

        // Oversized result set (> MAX_LEFT_SEARCH_ENTRIES) drops cached results
        // while retaining query so revisiting history re-runs via search_again.
        pane.search_open = true;
        pane.search.text = "huge".into();
        pane.search_results = Some(Rc::new(vec![
            FileEntry::default();
            MAX_LEFT_SEARCH_ENTRIES + 1
        ]));
        pane.push_location(Location::Path(PathBuf::from("/tmp/step1")));
        let huge = pane
            .left
            .get(&0)
            .and_then(|l| l.search.as_ref())
            .expect("step 0 search saved");
        assert_eq!(huge.query.text, "huge");
        assert!(huge.results.is_none());
        assert!(!huge.finished);

        // Saving more than MAX_LEFT_SEARCH_CACHES small searches evicts oldest
        // cached result vectors while keeping the 3 most recent ones intact.
        for i in 1..=5 {
            pane.search_open = true;
            pane.search.text = format!("q{i}");
            pane.search_results = Some(Rc::new(vec![FileEntry::default()]));
            pane.searching = false;
            pane.push_location(Location::Path(PathBuf::from(format!("/tmp/next{i}"))));
        }
        let retained: Vec<usize> = pane
            .left
            .iter()
            .filter_map(|(&step, left)| {
                left.search
                    .as_ref()
                    .is_some_and(|s| s.results.is_some())
                    .then_some(step)
            })
            .collect();
        assert_eq!(retained.len(), MAX_LEFT_SEARCH_CACHES);
        assert!(pane.left[&1].search.as_ref().unwrap().results.is_none());
        assert!(pane.left[&2].search.as_ref().unwrap().results.is_none());
        assert!(pane.left[&3].search.as_ref().unwrap().results.is_some());
        assert!(pane.left[&4].search.as_ref().unwrap().results.is_some());
        assert!(pane.left[&5].search.as_ref().unwrap().results.is_some());
    }
}
