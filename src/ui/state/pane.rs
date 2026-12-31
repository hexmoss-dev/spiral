use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use meridian_toolkit::{Modifiers, Selection};

use crate::entry::FileEntry;
use crate::enums::{SortKey, ViewMode};
use crate::location::Location;
use crate::search::{CancelGuard, SearchQuery};

static NEXT_PANE_ID: AtomicU64 = AtomicU64::new(1);

/// Maximum number of history entries in `PaneState.left` that retain cached
/// search result vectors; older entries re-run their query via `search_again`.
pub(super) const MAX_LEFT_SEARCH_CACHES: usize = 3;

/// Maximum number of entries retained in a single cached `LeftSearch.results`
/// vector; larger result sets re-run when revisiting history.
pub(super) const MAX_LEFT_SEARCH_ENTRIES: usize = 1000;

/// Threshold above which path membership switches from linear slice scan to a hash set.
const PATH_LOOKUP_SET_THRESHOLD: usize = 8;

/// Zero-clone membership index over a slice of paths.
pub(crate) enum PathLookup<'a> {
    Slice(&'a [PathBuf]),
    Set(HashSet<&'a Path>),
}

impl<'a> PathLookup<'a> {
    pub(crate) fn new(paths: &'a [PathBuf]) -> Self {
        if paths.len() <= PATH_LOOKUP_SET_THRESHOLD {
            Self::Slice(paths)
        } else {
            Self::Set(paths.iter().map(PathBuf::as_path).collect())
        }
    }

    pub(crate) fn contains(&self, path: &Path) -> bool {
        match self {
            Self::Slice(slice) => slice.iter().any(|p| p.as_path() == path),
            Self::Set(set) => set.contains(path),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PaneScroll {
    pub y: f32,
    pub strip_x: f32,
    pub strip_columns: HashMap<PathBuf, f32>,
    pub restore_y: f32,
    pub restore_strip_x: f32,
    pub restore_strip_columns: Rc<HashMap<PathBuf, f32>>,
    pub restore_gen: u64,
    pub suppressed_step: Option<u64>,
}

impl PaneScroll {
    fn sanitize(offset: f32) -> f32 {
        if offset.is_finite() {
            offset.max(0.0)
        } else {
            0.0
        }
    }

    pub fn record_y(&mut self, offset: f32) {
        self.y = Self::sanitize(offset);
    }

    pub fn record_strip_x(&mut self, offset: f32) {
        self.strip_x = Self::sanitize(offset);
    }

    pub fn record_strip_column(&mut self, dir: PathBuf, offset: f32) {
        let clamped = Self::sanitize(offset);
        if clamped <= 0.5 {
            self.strip_columns.remove(&dir);
        } else {
            self.strip_columns.insert(dir, clamped);
        }
    }

    pub fn prepare_restore(&mut self, stepped: u64) {
        self.restore_y = self.y;
        self.restore_strip_x = self.strip_x;
        self.restore_strip_columns = Rc::new(self.strip_columns.clone());
        self.suppressed_step = (self.y > 0.5).then_some(stepped);
        self.restore_gen += 1;
    }

    pub fn reset(&mut self) {
        self.y = 0.0;
        self.strip_x = 0.0;
        self.strip_columns.clear();
        self.restore_y = 0.0;
        self.restore_strip_x = 0.0;
        self.restore_strip_columns = Rc::new(HashMap::new());
        self.suppressed_step = None;
    }

    pub fn suppresses_step(&self, stepped: u64) -> bool {
        self.suppressed_step == Some(stepped)
    }
}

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
    pub scroll: PaneScroll,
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

/// A folder listed in the Columns view beside the one being viewed.
#[derive(Debug, Clone)]
pub struct StripColumn {
    pub dir: PathBuf,
    /// What it holds, once read.
    pub entries: Option<Rc<Vec<FileEntry>>>,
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
            scroll: PaneScroll::default(),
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
        let lookup = PathLookup::new(&files);
        let present = self
            .visible_entries()
            .iter()
            .find(|e| lookup.contains(&e.path))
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
        let lookup = PathLookup::new(wanted);
        let first = (self.visible_entries().iter()).find(|e| lookup.contains(&e.path));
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
        let lookup = PathLookup::new(paths);
        let at: Vec<usize> = self
            .visible_entries()
            .iter()
            .enumerate()
            .filter(|(_, e)| lookup.contains(&e.path))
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
            let lookup = PathLookup::new(&selected);
            self.cursor = self
                .visible_entries()
                .iter()
                .find(|e| lookup.contains(&e.path))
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
        self.scroll.reset();
        let mut keep: Vec<PathBuf> = Vec::new();
        if let Some(dir) = self.location.as_path() {
            let mut seen = HashSet::with_capacity(chosen.len());
            for path in chosen {
                let toward = path
                    .strip_prefix(dir)
                    .ok()
                    .and_then(|rest| rest.components().next())
                    .map_or(path.clone(), |first| dir.join(first));
                if seen.insert(toward.clone()) {
                    keep.push(toward);
                }
            }
        } else {
            keep = chosen;
        }
        self.select_paths(&keep);
        let lookup = PathLookup::new(&keep);
        if let Some(first) = self
            .visible_entries()
            .iter()
            .find(|e| lookup.contains(&e.path))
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
        self.scroll.reset();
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
