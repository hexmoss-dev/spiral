//! Folder loading, directory watching, and thumbnail updates for [`SpiralApp`].

use super::LIST_HANDOVER;
use super::SpiralApp;
use super::views;
use crate::entry;
use crate::entry::FileEntry;
use crate::enums::{SortKey, ViewMode};
use crate::location::Location;
use crate::metadata::Facts;
use crate::sort;
use crate::ui::state::Message;
use crate::ui::state::PaneState;
use crate::ui::state::StripColumn;
use crate::ui::state::WindowDialog;
use crate::ui::state::WindowId;
use crate::ui::state::WindowKind;
use meridian_toolkit::Sender;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::os::fd::AsFd;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Per-directory coalescing window so burst writes emit one leading and one trailing reload.
const WATCH_COALESCE_WINDOW: Duration = Duration::from_millis(100);

struct DirLoadSpec {
    dir: PathBuf,
    show_hidden: bool,
    sort_key: SortKey,
    sort_reversed: bool,
    folders_first: bool,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    streamed: bool,
}

pub(super) struct DirWatcher {
    pub(super) watch: Rc<RefCell<meridian_files::Watch>>,
    pub(super) dirs: BTreeSet<PathBuf>,
    watched: Rc<RefCell<BTreeSet<PathBuf>>>,
    pending: Rc<RefCell<BTreeSet<PathBuf>>>,
    _source: Option<meridian_loop::Source>,
    _coalesce_task: Option<meridian_loop::Task>,
}

impl DirWatcher {
    pub(super) fn new(sender: Option<Sender<Message>>) -> Option<Self> {
        let watch = Rc::new(RefCell::new(meridian_files::Watch::new().ok()?));
        let watched = Rc::new(RefCell::new(BTreeSet::new()));
        let pending = Rc::new(RefCell::new(BTreeSet::new()));
        let (source, coalesce_task) = match sender {
            Some(tx) => {
                let fd = watch.borrow().as_fd().try_clone_to_owned().ok()?;
                let watch_for_cb = Rc::clone(&watch);
                let watched_for_cb = Rc::clone(&watched);
                let pending_for_cb = Rc::clone(&pending);
                let (wake_tx, wake_rx) = async_channel::bounded::<()>(1);
                let source = meridian_loop::readable(fd, move || {
                    let changes = watch_for_cb.borrow_mut().changes();
                    if !changes.is_empty() {
                        let watched_dirs = watched_for_cb.borrow();
                        let mut queued = pending_for_cb.borrow_mut();
                        for changed in changes {
                            queued.insert(watched_dir_for(changed, &watched_dirs));
                        }
                        let _ = wake_tx.try_send(());
                    }
                    true
                })
                .ok()?;
                let pending_for_task = Rc::clone(&pending);
                let task = meridian_loop::Task::start(async move {
                    coalesce_dir_changes(wake_rx, pending_for_task, tx).await;
                });
                (Some(source), Some(task))
            }
            None => (None, None),
        };
        Some(Self {
            watch,
            dirs: BTreeSet::new(),
            watched,
            pending,
            _source: source,
            _coalesce_task: coalesce_task,
        })
    }

    pub(super) fn sync(&mut self, wanted: BTreeSet<PathBuf>) -> (usize, usize) {
        let mut added = 0;
        let mut removed = 0;
        let mut watch = self.watch.borrow_mut();
        for gone in self.dirs.difference(&wanted) {
            watch.forget(gone);
            removed += 1;
        }
        for path in wanted.difference(&self.dirs) {
            let _ = watch.folder(path);
            added += 1;
        }
        self.pending.borrow_mut().retain(|dir| wanted.contains(dir));
        self.watched.borrow_mut().clone_from(&wanted);
        self.dirs = wanted;
        (added, removed)
    }
}

fn watched_dir_for(path: PathBuf, watched: &BTreeSet<PathBuf>) -> PathBuf {
    if watched.contains(&path) {
        return path;
    }
    if let Some(parent) = path.parent()
        && watched.contains(parent)
    {
        return parent.to_path_buf();
    }
    path
}

fn drain_ready_dirs(
    pending: &RefCell<BTreeSet<PathBuf>>,
    last_emitted: &mut HashMap<PathBuf, Instant>,
    now: Instant,
) -> (Vec<PathBuf>, Option<Duration>) {
    last_emitted.retain(|_, sent| now.saturating_duration_since(*sent) < WATCH_COALESCE_WINDOW);
    let mut ready = Vec::new();
    let mut next_wait: Option<Duration> = None;
    let mut queued = pending.borrow_mut();
    for dir in queued.iter() {
        let remaining = last_emitted.get(dir).and_then(|sent| {
            WATCH_COALESCE_WINDOW.checked_sub(now.saturating_duration_since(*sent))
        });
        if let Some(wait) = remaining {
            next_wait = Some(next_wait.map_or(wait, |cur| cur.min(wait)));
        } else {
            ready.push(dir.clone());
        }
    }
    for dir in &ready {
        queued.remove(dir);
        last_emitted.insert(dir.clone(), now);
    }
    (ready, next_wait)
}

async fn coalesce_dir_changes(
    wake_rx: async_channel::Receiver<()>,
    pending: Rc<RefCell<BTreeSet<PathBuf>>>,
    tx: Sender<Message>,
) {
    let mut last_emitted = HashMap::new();
    while wake_rx.recv().await.is_ok() {
        loop {
            let (ready, next_wait) = drain_ready_dirs(&pending, &mut last_emitted, Instant::now());
            for dir in ready {
                tx.send(Message::DirWatchedChanged(dir));
            }
            let Some(wait) = next_wait else {
                break;
            };
            let next = wake_rx.recv();
            let timer = meridian_loop::sleep(wait);
            if let futures_util::future::Either::Left((Err(_), _)) =
                futures_util::future::select(std::pin::pin!(next), std::pin::pin!(timer)).await
            {
                return;
            }
        }
    }
}

impl SpiralApp {
    fn load_computer_pane(&mut self, win_id: WindowId, tab_idx: usize, pane_idx: usize) {
        self.refresh_devices_async();
        let mut should_focus = false;
        if let Some(win) = self.win_mut(win_id) {
            let active = win.active_tab == tab_idx && win.tab().active_pane == pane_idx;
            let can_focus = win.kind == WindowKind::Window
                && win.dialog.is_none()
                && win.context_menu.is_none();
            if let Some(pane) = win
                .tabs
                .get_mut(tab_idx)
                .and_then(|t| t.panes.get_mut(pane_idx))
            {
                let was_navigating = std::mem::take(&mut pane.navigating);
                pane.loading = false;
                Rc::make_mut(&mut pane.entries).clear();
                pane.listed_at = Some(Location::Computer);
                should_focus = active && can_focus && was_navigating;
            }
        }
        if should_focus {
            self.focus_pane_files(win_id, pane_idx);
        }
    }

    fn spawn_pane_dir_loader(
        sender: Sender<Message>,
        win_id: WindowId,
        tab_idx: usize,
        pane_idx: usize,
        generation: u64,
        spec: DirLoadSpec,
    ) {
        let DirLoadSpec {
            dir,
            show_hidden,
            sort_key,
            sort_reversed,
            folders_first,
            cancel,
            streamed,
        } = spec;
        let loaded = move |entries, error, finished| Message::FolderLoaded {
            win: win_id,
            tab: tab_idx,
            pane: pane_idx,
            generation,
            entries,
            error,
            finished,
        };
        let read_tags = crate::prefs::use_tags();
        let count_items = crate::prefs::counts_for(&Location::Path(dir.clone()));
        meridian_loop::Task::start(async move {
            let (found, arrived) = async_channel::bounded::<Vec<FileEntry>>(4);
            let read = blocking::unblock(move || {
                let mut held = Vec::new();
                let mut handed = Instant::now();
                let error = crate::folder::read_directory(
                    &dir,
                    show_hidden,
                    read_tags,
                    count_items,
                    &cancel,
                    |batch| {
                        held.extend(batch);
                        if streamed && handed.elapsed() >= LIST_HANDOVER {
                            let mut chunk = std::mem::take(&mut held);
                            sort::sort_entries(&mut chunk, sort_key, sort_reversed, folders_first);
                            let _ = found.send_blocking(chunk);
                            handed = Instant::now();
                        }
                    },
                );
                sort::sort_entries(&mut held, sort_key, sort_reversed, folders_first);
                (held, error)
            });
            // A folder read at once comes as one; one taking longer shows
            // what has come, or nothing, from the first handover on, never
            // the folder shown before it.
            if streamed {
                let first = match futures_util::future::select(
                    std::pin::pin!(arrived.recv()),
                    std::pin::pin!(meridian_loop::sleep(LIST_HANDOVER)),
                )
                .await
                {
                    futures_util::future::Either::Left((got, _)) => got.ok(),
                    futures_util::future::Either::Right(_) => Some(Vec::new()),
                };
                if let Some(entries) = first {
                    sender.send(loaded(entries, None, false));
                }
            }
            while let Ok(entries) = arrived.recv().await {
                sender.send(loaded(entries, None, false));
            }
            let (rest, error) = read.await;
            sender.send(loaded(rest, error, true));
        })
        .detach();
    }

    pub(super) fn load_pane(&mut self, win_id: WindowId, tab_idx: usize, pane_idx: usize) {
        self.folder_reads += 1;
        let read = self.folder_reads;
        let folders_first = crate::prefs::folders_first();
        let (location, show_hidden, sort_key, sort_reversed, generation, cancel, streamed) = {
            let Some(win) = self.win_mut(win_id) else {
                return;
            };
            let Some(tab) = win.tabs.get_mut(tab_idx) else {
                return;
            };
            let Some(pane) = tab.panes.get_mut(pane_idx) else {
                return;
            };
            pane.load_cancel.cancel();
            pane.load_cancel = crate::search::CancelGuard::new();
            pane.load_gen = read;
            pane.load_sort = (pane.sort_key, pane.sort_reversed, folders_first);
            pane.loading = true;
            pane.listed = false;
            pane.stopped = false;
            pane.stale = false;
            pane.error = None;
            (
                pane.location.clone(),
                pane.show_hidden,
                pane.sort_key,
                pane.sort_reversed,
                pane.load_gen,
                pane.load_cancel.flag(),
                // The folder shown read again stays as it is until it is in.
                pane.listed_at.as_ref() != Some(&pane.location),
            )
        };

        if location == Location::Computer {
            self.load_computer_pane(win_id, tab_idx, pane_idx);
            return;
        }
        if location == Location::Network {
            self.load_network_pane(win_id, tab_idx, pane_idx);
            return;
        }
        if let Location::RemoteHost(host_uri) = location {
            self.load_remote_host_pane(win_id, tab_idx, pane_idx, generation, host_uri);
            return;
        }
        if let Location::Remote(remote_uri) = location {
            self.load_remote_pane(win_id, tab_idx, pane_idx, generation, remote_uri);
            return;
        }

        let sender = self.sender.clone();
        if let Some(dir) = location.as_path().map(Path::to_path_buf) {
            if crate::prefs::manage_appimages() && crate::appimage::is_applications_dir(&dir) {
                Self::sync_appimages_async();
            }
            Self::spawn_pane_dir_loader(
                sender,
                win_id,
                tab_idx,
                pane_idx,
                generation,
                DirLoadSpec {
                    dir,
                    show_hidden,
                    sort_key,
                    sort_reversed,
                    folders_first,
                    cancel,
                    streamed,
                },
            );
            return;
        }
        meridian_loop::Task::start(async move {
            let listing = blocking::unblock(move || {
                crate::folder::load(&location, show_hidden, sort_key, sort_reversed)
            })
            .await;
            sender.send(Message::FolderLoaded {
                win: win_id,
                tab: tab_idx,
                pane: pane_idx,
                generation,
                entries: listing.entries,
                error: listing.error,
                finished: true,
            });
        })
        .detach();
    }

    pub(super) fn has_computer_page_open(&self) -> bool {
        self.windows.iter().any(|w| {
            w.tabs
                .iter()
                .any(|t| t.panes.iter().any(|p| p.location == Location::Computer))
        })
    }

    pub(super) fn refresh_user_dirs_async(&self) {
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let changed = blocking::unblock(entry::refresh_user_dirs).await;
            if changed {
                sender.send(Message::Redraw);
            }
        })
        .detach();
    }

    pub(super) fn refresh_trash_async(&self) {
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let full = blocking::unblock(crate::trash::is_full).await;
            sender.send(Message::TrashFullRefreshed(full));
        })
        .detach();
    }

    pub(super) fn refresh_details_metadata(&mut self, win_id: WindowId) {
        let target = {
            let Some(win) = self.win(win_id) else {
                return;
            };
            if !win.details_visible {
                return;
            }
            let sel = win.pane().selected_entries();
            if sel.len() == 1 {
                Some(sel[0].clone())
            } else {
                None
            }
        };
        let Some(entry) = target else {
            if let Some(w) = self.win_mut(win_id) {
                w.details_path = None;
                w.details_facts = None;
            }
            return;
        };
        if self.win(win_id).and_then(|w| w.details_path.as_ref()) == Some(&entry.path) {
            return;
        }
        if let Some(w) = self.win_mut(win_id) {
            w.details_path = Some(entry.path.clone());
            w.details_facts = None;
        }
        let path = entry.path.clone();
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let facts = crate::metadata::read(&entry).await;
            sender.send(Message::DetailsFactsReady {
                win: win_id,
                path,
                facts,
            });
        })
        .detach();
    }

    fn begin_folder_listing(p: &mut PaneState) -> Vec<PathBuf> {
        if p.listed {
            let mut wanted = p.selected_paths();
            wanted.extend(p.pending_select.iter().cloned());
            return wanted;
        }
        let same_folder = p.listed_at.as_ref() == Some(&p.location);
        p.reload_anchor = same_folder
            .then(|| {
                let anchor = p.cursor.as_ref().or_else(|| p.pending_select.first());
                anchor.and_then(|path| p.entries.iter().position(|e| &e.path == path))
            })
            .flatten();
        p.listed = true;
        p.listed_at = Some(p.location.clone());
        if p.pending_select.is_empty() {
            p.pending_select = p.selected_paths();
        }
        // Files read again as they were keep the thumbnails they showed.
        p.carried = p
            .entries
            .iter()
            .filter(|e| !e.is_dir)
            .filter_map(|e| {
                let thumb = e.thumbnail.as_ref()?;
                Some((
                    e.path.clone(),
                    (crate::thumbnails::mtime_of(e), e.size, thumb.clone()),
                ))
            })
            .collect();
        p.entries = Rc::new(Vec::new());
        p.pending_select.clone()
    }

    fn append_loaded_entries(p: &mut PaneState, mut entries: Vec<FileEntry>) {
        for e in entries.iter_mut().filter(|e| e.thumbnail.is_none()) {
            if let Some((mtime, size, thumb)) = p.carried.get(&e.path)
                && (*mtime, *size) == (crate::thumbnails::mtime_of(e), e.size)
            {
                e.thumbnail = Some(thumb.clone());
            }
        }
        if entries.is_empty() {
            return;
        }
        let pane_entries = Rc::make_mut(&mut p.entries);
        if p.location.as_path().is_some() {
            let current_sort = (p.sort_key, p.sort_reversed, crate::prefs::folders_first());
            if p.load_sort == current_sort {
                sort::merge_sorted_entries(
                    pane_entries,
                    entries,
                    current_sort.0,
                    current_sort.1,
                    current_sort.2,
                );
            } else {
                pane_entries.extend(entries);
                sort::sort_entries(pane_entries, current_sort.0, current_sort.1, current_sort.2);
                p.load_sort = current_sort;
            }
        } else {
            pane_entries.extend(entries);
        }
    }

    /// What a pane's folder read handed over, when it is still the reading
    /// the pane waits for.
    #[expect(clippy::too_many_arguments, reason = "the message's fields")]
    pub(super) fn folder_loaded(
        &mut self,
        win: WindowId,
        tab: usize,
        pane: usize,
        generation: u64,
        entries: Vec<FileEntry>,
        error: Option<String>,
        finished: bool,
    ) {
        let listed = self.win_mut(win).and_then(|w| {
            let p = w.tabs.get_mut(tab)?.panes.get_mut(pane)?;
            if p.load_gen != generation || !p.loading {
                return None;
            }
            let wanted = Self::begin_folder_listing(p);
            Self::append_loaded_entries(p, entries);
            if !finished {
                p.relist_tree();
                p.select_read(&wanted);
                return Some((false, false, false));
            }
            p.loading = false;
            p.error = error;
            p.carried.clear();
            p.pending_select.clear();
            if !crate::prefs::remember_view()
                || crate::prefs::remembered_view(&p.location.to_uri()).is_none()
            {
                p.view_mode = crate::folder::guessed_view(&p.entries, p.view_mode);
            }
            p.relist_tree();
            let revealed = p.select_read(&wanted);
            p.reveal = false;
            if let Some(old_idx) = p.reload_anchor.take()
                && p.search_results.is_none()
                && p.cursor
                    .as_ref()
                    .is_none_or(|c| !p.visible_entries().iter().any(|e| &e.path == c))
            {
                let visible = p.visible_entries();
                p.cursor = if visible.is_empty() {
                    None
                } else {
                    Some(visible[old_idx.min(visible.len() - 1)].path.clone())
                };
            }
            let was_navigating = std::mem::take(&mut p.navigating);
            let again = std::mem::take(&mut p.search_again);
            let search_open = p.search_open;
            let location_editing = p.location_editing;
            let is_columns = p.view_mode == ViewMode::Columns;
            let in_active_tab = w.active_tab == tab;
            let active = in_active_tab && w.tab().active_pane == pane;
            let focus_files = active
                && w.kind == WindowKind::Window
                && w.dialog.is_none()
                && w.context_menu.is_none()
                && !location_editing
                && (revealed || (was_navigating && !search_open));
            Some((again && active, focus_files, in_active_tab && is_columns))
        });
        if let Some((again, focus_files, reveal_strip)) = listed {
            self.refresh_details_metadata(win);
            if reveal_strip {
                self.sender.reveal(views::strip::strip_end(win, pane));
            }
            if focus_files {
                self.focus_pane_files(win, pane);
            }
            if again {
                self.trigger_search(win, true);
            }
        }
    }

    pub(super) fn reload_panes_in(&mut self, dirs: &[PathBuf]) {
        self.refresh_trash_async();
        let _ = self.reload_matching_panes(dirs);
    }

    /// Reloads matching panes in active tabs and marks matching background-tab
    /// panes stale for lazy reload on selection. Returns whether any visible
    /// pane or strip column was reloaded.
    pub(super) fn reload_matching_panes(&mut self, dirs: &[PathBuf]) -> bool {
        let mut to_reload = Vec::new();
        for win in &mut self.windows {
            let active_tab = win.active_tab;
            let is_desktop = win.kind == WindowKind::Desktop;
            for (ti, tab) in win.tabs.iter_mut().enumerate() {
                let tab_active = is_desktop || ti == active_tab;
                for (pi, pane) in tab.panes.iter_mut().enumerate().filter(|(_, p)| !p.stopped) {
                    let hit = match &pane.location {
                        Location::Path(p) => dirs
                            .iter()
                            .any(|d| d == p || d.parent() == Some(p.as_path())),
                        Location::Trash
                        | Location::Favorites
                        | Location::Recent
                        | Location::Tag(_) => true,
                        Location::Computer
                        | Location::Network
                        | Location::RemoteHost(_)
                        | Location::Remote(_) => false,
                    };
                    if hit {
                        if tab_active {
                            to_reload.push((win.id, ti, pi));
                        } else {
                            pane.stale = true;
                        }
                    }
                }
            }
        }
        let mut active_changed = !to_reload.is_empty();
        for (wid, ti, pi) in to_reload {
            self.load_pane(wid, ti, pi);
        }
        let mut rereads = Vec::new();
        for win in &mut self.windows {
            let active_tab = win.active_tab;
            let is_desktop = win.kind == WindowKind::Desktop;
            for (ti, tab) in win.tabs.iter_mut().enumerate() {
                let tab_active = is_desktop || ti == active_tab;
                for pane in &mut tab.panes {
                    let columns = pane.strip.iter_mut().chain(&mut pane.strip_next);
                    let shows = |c: &&mut StripColumn| {
                        (dirs.iter()).any(|d| *d == c.dir || d.parent() == Some(c.dir.as_path()))
                    };
                    for column in columns.filter(|c| shows(c) && c.entries.is_some()) {
                        if tab_active {
                            rereads.push((win.id, column.dir.clone(), pane.show_hidden));
                        } else {
                            pane.stale = true;
                        }
                    }
                }
            }
        }
        if !rereads.is_empty() {
            active_changed = true;
        }
        for (wid, dir, hidden) in rereads {
            self.read_strip_column(wid, dir, hidden);
        }
        active_changed
    }

    pub(super) fn watched_dirs(&self) -> BTreeSet<PathBuf> {
        let mut dirs = BTreeSet::new();
        for win in &self.windows {
            let active_tab = win.active_tab;
            let is_desktop = win.kind == WindowKind::Desktop;
            for (ti, tab) in win.tabs.iter().enumerate() {
                let tab_active = is_desktop || ti == active_tab;
                for pane in &tab.panes {
                    // Stale background panes already reload on tab switch, so
                    // drop their watches to silence background write churn.
                    if !tab_active && pane.stale {
                        continue;
                    }
                    if let Some(p) = pane.location.as_path()
                        && crate::disks::is_local_path(p)
                    {
                        dirs.insert(p.to_path_buf());
                    }
                    let columns = pane.strip.iter().chain(&pane.strip_next);
                    dirs.extend(
                        columns
                            .filter(|column| crate::disks::is_local_path(&column.dir))
                            .map(|column| column.dir.clone()),
                    );
                }
            }
        }
        dirs
    }

    pub(super) fn on_dir_watched_changed(&mut self, dir: PathBuf) -> bool {
        if dir == meridian_dirs::home() {
            self.refresh_user_dirs_async();
        }
        if crate::prefs::manage_appimages() && crate::appimage::is_applications_dir(&dir) {
            Self::sync_appimages_async();
        }
        let active_changed = self.reload_matching_panes(&[dir]);
        if active_changed {
            self.refresh_trash_async();
        }
        active_changed
    }

    pub(super) fn sync_watched_dirs(&mut self) {
        let wanted = self.watched_dirs();
        if wanted.is_empty() && self.dir_watcher.is_none() {
            return;
        }
        if self.dir_watcher.is_none() {
            let sender = self.display.is_some().then(|| self.sender.clone());
            self.dir_watcher = DirWatcher::new(sender);
        }
        if let Some(watcher) = &mut self.dir_watcher {
            watcher.sync(wanted);
        }
    }

    pub(super) fn on_thumbnails_ready(&mut self, batch: &[(PathBuf, u64, PathBuf)]) -> bool {
        if batch.is_empty() {
            return false;
        }
        self.thumbnails.insert_batch(batch);
        let by_path: HashMap<&Path, (u64, &PathBuf)> = batch
            .iter()
            .map(|(path, modified, thumb)| (path.as_path(), (*modified, thumb)))
            .collect();
        let batch_parents: HashSet<&Path> = batch
            .iter()
            .filter_map(|(path, _, _)| path.parent())
            .collect();
        let mut visible_changed = false;
        for w in &mut self.windows {
            match &mut w.dialog {
                Some(WindowDialog::Preview(preview)) => {
                    if let Some(thumb) = entry_matches_thumb(&preview.entry, &by_path) {
                        preview.entry.thumbnail = Some(thumb.clone());
                        visible_changed = true;
                    }
                }
                Some(WindowDialog::Properties { entry, .. }) => {
                    if let Some(thumb) = entry_matches_thumb(entry, &by_path) {
                        entry.thumbnail = Some(thumb.clone());
                        visible_changed = true;
                    }
                }
                _ => {}
            }
            let active_tab = w.active_tab;
            let is_desktop = w.kind == WindowKind::Desktop;
            let narrow = w.narrow;
            for (ti, tab) in w.tabs.iter_mut().enumerate() {
                let tab_visible = is_desktop || ti == active_tab;
                let active_pane = tab.active_pane;
                for (pi, pane) in tab.panes.iter_mut().enumerate() {
                    if pane_matches_thumbnails(pane, &by_path, &batch_parents) {
                        pane.thumb_gen = pane.thumb_gen.wrapping_add(1);
                        if tab_visible && (!narrow || pi == active_pane) {
                            visible_changed = true;
                        }
                    }
                }
            }
        }
        visible_changed
    }

    pub(super) fn on_details_facts_ready(
        &mut self,
        win: WindowId,
        path: &Path,
        facts: Option<Arc<Facts>>,
    ) {
        if let Some(w) = self.win_mut(win) {
            if w.details_path.as_deref() == Some(path) {
                w.details_facts.clone_from(&facts);
            }
            if let Some(WindowDialog::Properties {
                entry, facts: slot, ..
            }) = &mut w.dialog
                && entry.path == path
            {
                *slot = facts;
            }
        }
    }
}

/// Whether the last path segment starts with `.` (hidden on Unix).
pub(super) fn is_hidden_path(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."))
}

fn entry_matches_thumb<'a>(
    entry: &FileEntry,
    by_path: &HashMap<&Path, (u64, &'a PathBuf)>,
) -> Option<&'a PathBuf> {
    if entry.is_dir {
        return None;
    }
    let &(modified, thumb) = by_path.get(entry.path.as_path())?;
    (crate::thumbnails::mtime_of(entry) == modified).then_some(thumb)
}

fn pane_matches_thumbnails(
    pane: &PaneState,
    by_path: &HashMap<&Path, (u64, &PathBuf)>,
    batch_parents: &HashSet<&Path>,
) -> bool {
    let entries_may_match = pane
        .location
        .as_path()
        .is_none_or(|dir| batch_parents.contains(dir));
    if entries_may_match
        && pane
            .entries
            .iter()
            .any(|e| entry_matches_thumb(e, by_path).is_some())
    {
        return true;
    }
    if pane
        .search_results
        .as_deref()
        .is_some_and(|r| r.iter().any(|e| entry_matches_thumb(e, by_path).is_some()))
    {
        return true;
    }
    if !pane.expanded_dirs.is_empty()
        && pane
            .tree_rows
            .iter()
            .any(|e| entry_matches_thumb(e, by_path).is_some())
    {
        return true;
    }
    pane.strip.iter().chain(&pane.strip_next).any(|col| {
        batch_parents.contains(col.dir.as_path())
            && col
                .entries
                .as_deref()
                .is_some_and(|es| es.iter().any(|e| entry_matches_thumb(e, by_path).is_some()))
    })
}
