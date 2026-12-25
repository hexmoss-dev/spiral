//! File chooser windows shown for `org.freedesktop.impl.portal.FileChooser` requests.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;
use std::time::{Duration, Instant};

use crate::tr;
use ashpd::PortalError;
use ashpd::desktop::file_chooser::{Choice, FileFilter, SelectedFiles};
use ashpd::{Uri, WindowIdentifierType};
use futures_channel::oneshot;
use meridian_desktop::exec::uri_of_path;
use meridian_style::{DIM, DISABLED};
use meridian_toolkit::surface::WindowOptions;
use meridian_toolkit::{
    Align, Answer, App, Axis, Body, Context, Crumb, Display, ExtraWindow, Font, Insets, Keystroke,
    Keysym, MenuItem, Modifiers, Page, Paint, Program, Secret, Selection, Sender, Sorted, Spring,
    TableColumn, View, Widget, WidgetAccess, WidgetInput, WidgetLayout, WidgetLook, WidgetMotion,
    alert, button, capsule, check, column, combo_row, dropdown, empty, empty_state, entry,
    entry_row, form_dialog, icon_button, label, lazy_grid, memo, overlay, paint, path_bar, row,
    scroll, sidebar, sidebar_item, sidebar_title, spinner, switch_row, table,
};

use crate::config::APP_ID;
use crate::disks::DiskDevice;
use crate::enums::{SortKey, ViewMode};
use crate::file_utils::FileEntry;
use crate::location::Location;
use crate::naming::Verdict;
use crate::ui::state::BandPick;

use super::{Kind, Request};

const DOUBLE_CLICK_MS: u128 = 450;
const CHOOSER_HANDOVER: Duration = Duration::from_millis(100);
const SIDEBAR_SPACING: f32 = 4.0;
const SIDEBAR_SECTIONS: f32 = 11.0;

/// How wide the list's column of where search results are is: the name
/// takes what the columns of a set width leave.
const LOCATION_WIDTH: f32 = 180.0;

/// What a column of the list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shown {
    Name,
    Location,
    Size,
    Modified,
}

enum Mode {
    Open { multiple: bool, directory: bool },
    Save,
    SaveFiles(Vec<PathBuf>),
}

struct ChooserPreview {
    entry: FileEntry,
    shown: crate::ui::preview::Shown,
    text_editor: Option<crate::ui::preview::TextEditor>,
    loading: bool,
    generation: u64,
}

struct UnlockPrompt {
    object_path: String,
    name: String,
    passphrase: Secret,
}

struct ChooserSession {
    id: u64,
    title: String,
    parent: Option<String>,
    modal: bool,
    mode: Mode,
    accept_label: String,
    filters: Vec<FileFilter>,
    active_filter: usize,
    choices: Vec<Choice>,
    choice_values: HashMap<String, String>,
    location: Location,
    history: Vec<Location>,
    history_pos: usize,
    entries: Rc<Vec<FileEntry>>,
    visible: Rc<Vec<FileEntry>>,
    selection: Rc<Selection>,
    selection_mode: bool,
    cursor: Option<PathBuf>,
    stepped: u64,
    band_base: Option<Rc<Selection>>,
    view_mode: ViewMode,
    sort_key: SortKey,
    sort_reversed: bool,
    show_hidden: bool,
    search_open: bool,
    search_text: String,
    /// What a search from the folder shown found so far, while one is typed.
    search_results: Option<Rc<Vec<FileEntry>>>,
    searching: bool,
    search_cancel: crate::search::CancelGuard,
    search_gen: u64,
    save_name: String,
    error: Option<String>,
    last_click: Option<(usize, Instant)>,
    reply: Arc<Mutex<Option<oneshot::Sender<ashpd::backend::Result<SelectedFiles>>>>>,
    cancel_watch: Option<meridian_loop::Task>,
    window_size: Option<(f32, f32)>,
    narrow: bool,
    edit_left_out: bool,
    /// The location typed in place of the path, while it is.
    location_input: Option<String>,
    /// What completes `location_input`, as it was when it was typed.
    location_completion: Option<String>,
    grid_zoom: u32,
    list_zoom: u32,
    /// The name of the folder being made, while it is asked for.
    new_folder: Option<String>,
    /// Files saving would replace, while the user is asked whether to.
    replacing: Option<Vec<PathBuf>>,
    /// Files the user agreed to replace, for the save that asked.
    replace_agreed: Vec<PathBuf>,
    /// The folder just made, chosen once the listing has it.
    select_after: Option<PathBuf>,
    /// Selection preserved across streamed folder chunks during a reload.
    pending_select: Vec<PathBuf>,
    preview: Option<ChooserPreview>,
    preview_gen: u64,
    load_gen: u64,
    load_cancel: crate::search::CancelGuard,
    load_listed: bool,
    load_sort: (SortKey, bool, bool),
    thumb_gen: u64,
    connect_server: Option<crate::ui::vfs_dialogs::ConnectServerState>,
    vfs_prompt: Option<crate::ui::vfs_dialogs::VfsPromptState>,
    unlock: Option<UnlockPrompt>,
}

#[derive(Clone)]
pub enum Message {
    Incoming(Arc<Mutex<Option<Request>>>),
    Navigate(u64, Location),
    GoBack(u64),
    GoForward(u64),
    ToggleView(u64),
    SetViewMode(u64, ViewMode),
    EditLeftOut(u64, bool),
    ToggleHidden(u64),
    SetSort(u64, SortKey, bool),
    ToggleSearch(u64),
    SearchInput(u64, String),
    /// What the search of its generation found, and whether it has ended.
    SearchLoaded(u64, u64, Vec<FileEntry>, bool),
    SaveNameInput(u64, String),
    SelectFilter(u64, usize),
    SetChoice(u64, String, String),
    ItemClick(u64, usize, Modifiers),
    EnterSelectionMode(u64, usize),
    ExitSelectionMode(u64),
    Step(u64, usize, Modifiers),
    BandSelect(u64, BandPick),
    SelectAll(u64),
    ActivateSelection(u64),
    Reload(u64),
    TogglePreview(u64),
    PreviewLoaded(u64, u64, crate::ui::preview::Shown),
    DismissPreview(u64),
    EscapePressed(u64),
    Accept(u64),
    Cancel(u64),
    FolderLoaded(u64, u64, Vec<FileEntry>),
    FolderChunk(u64, u64, Vec<FileEntry>, bool),
    WindowChanged {
        id: u64,
        width: f32,
        height: f32,
    },
    ClockFormatChanged(bool),
    CornerScaleChanged(f32),
    GoUp(u64),
    StartEditLocation(u64),
    EditLocationInput(u64, String),
    /// What completes the location typed, the text it completes first.
    LocationCompleted(u64, String, String),
    SubmitLocation(u64),
    CancelEditLocation(u64),
    Zoom(u64, bool),
    ZoomSteps(u64, i32),
    ZoomReset(u64),
    OpenNewFolder(u64),
    NewFolderInput(u64, String),
    ConfirmNewFolder(u64),
    DismissNewFolder(u64),
    ConfirmReplace(u64),
    DismissReplace(u64),
    Devices(Vec<DiskDevice>),
    DevicesChanged,
    ActivateDevice(u64, Box<DiskDevice>),
    UnlockPassphrase(u64, Secret),
    ConfirmUnlock(u64),
    DismissUnlock(u64),
    DeviceMounted(u64, Result<PathBuf, String>),
    EjectDevice(u64, Box<DiskDevice>),
    DeviceUnmounted(u64, Result<(), String>),
    OpenConnectServer(u64),
    ConnectServerAction(u64, crate::ui::vfs_dialogs::ConnectAction),
    VfsPromptRequested(
        u64,
        Box<spiral_vfs_common::PromptRequest>,
        Arc<Mutex<Option<oneshot::Sender<spiral_vfs_common::PromptReply>>>>,
    ),
    VfsPromptAction(u64, crate::ui::vfs_dialogs::PromptAction),
    VfsExportsLoaded(u64, u64, Result<Vec<FileEntry>, String>),
    VfsMounted(
        u64,
        u64,
        spiral_vfs_common::RemoteUri,
        bool,
        Result<spiral_vfs_common::MountInfo, String>,
    ),
    VfsDiscovered(Vec<spiral_vfs_common::DiscoveredEntry>),
    VfsEvent(crate::vfs::VfsEvent),
    /// The thumbnail of the file at the path, as it was when last written at the time.
    ThumbnailsReady(Vec<(PathBuf, u64, PathBuf)>),
    Redraw,
}

#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct ChooserSnapshot {
    pub id: u64,
    pub location: Location,
    pub raw_entry_count: usize,
    pub visible_entries: Vec<FileEntry>,
    pub selected: Vec<usize>,
    pub active_filter: usize,
    pub save_name: String,
    pub error: Option<String>,
    pub replacing: Option<Vec<PathBuf>>,
    pub chrome_size: Option<(f32, f32)>,
    pub narrow: bool,
}

pub struct PortalApp {
    display: Option<Display>,
    sender: Sender<Message>,
    next_id: u64,
    sessions: Vec<ChooserSession>,
    /// The disks the sidebar lists, as last read.
    devices: Rc<Vec<DiskDevice>>,
    thumbnails: crate::thumbnails::ThumbnailStore,
    clock_24h: bool,
    corner_scale: f32,
    _rx_task: Option<meridian_loop::Task>,
    _theme_watch: Option<meridian_loop::Source>,
    _vfs_watch: Option<meridian_loop::Task>,
    _device_watch: Option<crate::disks::DeviceWatch>,
    discovery_lease: Option<crate::vfs::DiscoveryLease>,
}

pub fn run(rx: async_channel::Receiver<Request>) -> ExitCode {
    let Ok(mut event_loop) = meridian_loop::Loop::new() else {
        eprintln!("xdg-desktop-portal-spiral: cannot create event loop");
        return ExitCode::FAILURE;
    };
    let Ok(display) = Display::connect() else {
        eprintln!("xdg-desktop-portal-spiral: cannot connect to Wayland display");
        return ExitCode::FAILURE;
    };
    let failed = Rc::new(Cell::new(false));
    let failure = Rc::clone(&failed);
    display.on_lost(move || {
        failure.set(true);
        meridian_loop::quit();
    });
    let shown_on = display.clone();
    let _running = Program::new(format!("{APP_ID}.Chooser"))
        .about(crate::ui::SpiralApp::about())
        .keeps_running()
        .show_on(&display, move |sender, _display| {
            let thumbnails = sender.clone();
            crate::thumbnails::serve(Box::new(move |batch| {
                thumbnails.send(Message::ThumbnailsReady(batch));
            }));
            let redraw_icons = sender.clone();
            crate::custom_icon::serve_redraw(Box::new(move || {
                redraw_icons.send(Message::Redraw);
            }));
            let theme_sender = sender.clone();
            let theme_watch = crate::custom_icon::watch_theme(move || {
                theme_sender.send(Message::Redraw);
            });
            let s = sender.clone();
            let rx_task = meridian_loop::Task::start(async move {
                while let Ok(req) = rx.recv().await {
                    s.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
                }
                meridian_loop::quit();
            });
            let vfs_sender = sender.clone();
            let vfs_watch = crate::vfs::watch_signals(move |event| {
                vfs_sender.send(Message::VfsEvent(event));
            });
            let device_sender = sender.clone();
            let device_watch = crate::disks::watch_devices(move || {
                device_sender.send(Message::DevicesChanged);
            });
            PortalApp {
                display: Some(shown_on),
                sender,
                next_id: 1,
                sessions: Vec::new(),
                devices: Rc::new(Vec::new()),
                thumbnails: crate::thumbnails::ThumbnailStore::default(),
                clock_24h: true,
                corner_scale: 1.0,
                _rx_task: Some(rx_task),
                _theme_watch: theme_watch,
                _vfs_watch: Some(vfs_watch),
                _device_watch: Some(device_watch),
                discovery_lease: None,
            }
        });
    let _ = event_loop.run();
    if failed.get() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

impl PortalApp {
    #[doc(hidden)]
    pub fn headless(sender: Sender<Message>, rx: Option<async_channel::Receiver<Request>>) -> Self {
        let rx_task = rx.map(|rx| {
            let s = sender.clone();
            meridian_loop::Task::start(async move {
                while let Ok(req) = rx.recv().await {
                    s.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
                }
            })
        });
        Self {
            display: None,
            sender,
            next_id: 1,
            sessions: Vec::new(),
            devices: Rc::new(Vec::new()),
            thumbnails: crate::thumbnails::ThumbnailStore::default(),
            clock_24h: true,
            corner_scale: 1.0,
            _rx_task: rx_task,
            _theme_watch: None,
            _vfs_watch: None,
            _device_watch: None,
            discovery_lease: None,
        }
    }

    #[doc(hidden)]
    pub fn session_ids(&self) -> Vec<u64> {
        self.sessions.iter().map(|s| s.id).collect()
    }

    #[doc(hidden)]
    pub fn session_snapshot(&self, id: u64) -> Option<ChooserSnapshot> {
        let s = self.sessions.iter().find(|s| s.id == id)?;
        Some(ChooserSnapshot {
            id: s.id,
            location: s.location.clone(),
            raw_entry_count: s.entries.len(),
            visible_entries: s.visible_entries().to_vec(),
            selected: s.selection.chosen().collect(),
            active_filter: s.active_filter,
            save_name: s.save_name.clone(),
            error: s.error.clone(),
            replacing: s.replacing.clone(),
            chrome_size: s.window_size,
            narrow: s.narrow,
        })
    }

    fn step_history(&mut self, id: u64, forward: bool) {
        let params = self.session_mut(id).and_then(|s| {
            if forward {
                if s.history_pos + 1 >= s.history.len() {
                    return None;
                }
                s.history_pos += 1;
            } else {
                if s.history_pos == 0 {
                    return None;
                }
                s.history_pos -= 1;
            }
            s.location = s.history[s.history_pos].clone();
            s.reset_for_navigation();
            Some((
                s.location.clone(),
                s.show_hidden,
                s.sort_key,
                s.sort_reversed,
            ))
        });
        if let Some((loc, h, k, r)) = params {
            self.load_session(id, loc, h, k, r);
        }
    }

    fn zoom_session(&mut self, id: u64, steps: i32) {
        if let Some(s) = self.session_mut(id) {
            if s.view_mode == ViewMode::Grid {
                let next = crate::ui::zoom_steps(&crate::ui::GRID_ZOOM_SIZES, s.grid_zoom, steps);
                if next != s.grid_zoom {
                    s.grid_zoom = next;
                    crate::prefs::change_views(|v| v.chooser_grid_zoom = next);
                }
            } else {
                let next = crate::ui::zoom_steps(&crate::ui::LIST_ZOOM_SIZES, s.list_zoom, steps);
                if next != s.list_zoom {
                    s.list_zoom = next;
                    crate::prefs::change_views(|v| v.chooser_list_zoom = next);
                }
            }
        }
    }

    fn session_mut(&mut self, id: u64) -> Option<&mut ChooserSession> {
        self.sessions.iter_mut().find(|s| s.id == id)
    }

    /// Preloads a local directory synchronously on initial session open within
    /// the startup budget so the first frame populates before falling back to
    /// async streaming.
    fn try_preload_session(&mut self, id: u64) -> bool {
        let folders_first = crate::prefs::folders_first();
        let Some((dir, show_hidden, sort, rev, generation)) = self.session_mut(id).and_then(|s| {
            let dir = s.location.as_path()?.to_path_buf();
            s.load_cancel.cancel();
            s.load_cancel = crate::search::CancelGuard::new();
            s.load_gen += 1;
            s.load_listed = false;
            s.load_sort = (s.sort_key, s.sort_reversed, folders_first);
            Some((dir, s.show_hidden, s.sort_key, s.sort_reversed, s.load_gen))
        }) else {
            return false;
        };
        let read_tags = crate::prefs::use_tags();
        let count_items = crate::prefs::counts_for(&Location::Path(dir.clone()));
        let crate::folder::PreloadOutcome::Complete(mut entries, _) =
            crate::folder::preload_directory(
                &dir,
                show_hidden,
                read_tags,
                count_items,
                crate::folder::STARTUP_PRELOAD_BUDGET,
                crate::folder::STARTUP_PRELOAD_LIMIT,
            )
        else {
            return false;
        };
        crate::file_utils::sort_entries(&mut entries, sort, rev, folders_first);
        self.apply_folder_loaded(id, generation, entries);
        true
    }

    fn load_session(
        &mut self,
        id: u64,
        loc: Location,
        show_hidden: bool,
        sort: SortKey,
        rev: bool,
    ) {
        let folders_first = crate::prefs::folders_first();
        let Some((generation, cancel)) = self.session_mut(id).map(|s| {
            s.load_cancel.cancel();
            s.load_cancel = crate::search::CancelGuard::new();
            s.load_gen += 1;
            s.load_listed = false;
            s.load_sort = (sort, rev, folders_first);
            (s.load_gen, s.load_cancel.flag())
        }) else {
            return;
        };
        let sender = self.sender.clone();
        match loc {
            Location::Computer => {
                if let Some(s) = self.session_mut(id) {
                    s.entries = Rc::new(Vec::new());
                    s.refresh_visible();
                }
                self.read_devices();
            }
            Location::Network => {
                let cached = crate::vfs::discovered_file_entries(&crate::vfs::cached_discovered());
                if let Some(s) = self.session_mut(id) {
                    s.entries = Rc::new(cached);
                    s.refresh_visible();
                }
                if self.display.is_some() {
                    meridian_loop::Task::start(async move {
                        if let Ok(entries) = crate::vfs::list_discovered().await {
                            sender.send(Message::VfsDiscovered(entries));
                        }
                    })
                    .detach();
                }
            }
            Location::RemoteHost(host_uri) => {
                let handler = self.vfs_prompt_handler(id);
                meridian_loop::Task::start(async move {
                    let res = crate::vfs::list_exports(host_uri.as_str(), handler)
                        .await
                        .map(|exports| crate::vfs::export_file_entries(&exports));
                    sender.send(Message::VfsExportsLoaded(id, generation, res));
                })
                .detach();
            }
            Location::Remote(remote_uri) => {
                if let Some((_, mounted)) = crate::vfs::cached_mount_for_uri(&remote_uri) {
                    self.replace_session_location(id, Location::Path(mounted.clone()));
                    self.load_session(id, Location::Path(mounted), show_hidden, sort, rev);
                    return;
                }
                self.start_remote_mount(id, generation, remote_uri, false);
            }
            Location::Path(dir) => {
                spawn_path_loader(
                    sender,
                    id,
                    generation,
                    dir,
                    show_hidden,
                    sort,
                    rev,
                    folders_first,
                    cancel,
                );
            }
            other => {
                meridian_loop::Task::start(async move {
                    let listing = blocking::unblock(move || {
                        crate::folder::load(&other, show_hidden, sort, rev)
                    })
                    .await;
                    sender.send(Message::FolderLoaded(id, generation, listing.entries));
                })
                .detach();
            }
        }
    }

    /// Searches for what is typed from the folder shown, and in what is in
    /// it, as the window's search does; a list is searched among what it
    /// lists.
    fn search(&mut self, id: u64) {
        let sender = self.sender.clone();
        let Some(s) = self.session_mut(id) else {
            return;
        };
        s.search_cancel.cancel();
        s.search_cancel = crate::search::CancelGuard::new();
        s.search_gen += 1;
        s.clear_selection();
        let query = s.search_query();
        if query.is_empty() {
            s.search_results = None;
            s.searching = false;
            s.refresh_visible();
            return;
        }
        let Some(root) = s.location.as_path().map(Path::to_path_buf) else {
            let mut hits: Vec<FileEntry> = s
                .entries
                .iter()
                .filter(|e| query.matches_name(e))
                .cloned()
                .collect();
            crate::search::sort_results(
                &mut hits,
                None,
                &query,
                s.sort_key,
                s.sort_reversed,
                crate::prefs::folders_first(),
            );
            s.search_results = Some(Rc::new(hits));
            s.searching = false;
            s.refresh_visible();
            return;
        };
        s.search_results = Some(Rc::new(Vec::new()));
        s.searching = true;
        s.refresh_visible();
        let generation = s.search_gen;
        let cancel = s.search_cancel.flag();
        crate::search::start(root, query, cancel, move |entries, finished| {
            sender.send(Message::SearchLoaded(id, generation, entries, finished));
        });
    }

    /// Reads hardware mounts, managed VFS mounts, lazy MTP devices, and saved servers.
    fn read_devices(&self) {
        let read_remote_space = self
            .sessions
            .iter()
            .any(|s| s.location == Location::Computer);
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let devices = crate::disks::list_devices_async(read_remote_space).await;
            sender.send(Message::Devices(devices));
        })
        .detach();
    }

    fn finish_session(&mut self, id: u64, res: ashpd::backend::Result<SelectedFiles>) {
        if let Some(pos) = self.sessions.iter().position(|s| s.id == id) {
            let mut sess = self.sessions.remove(pos);
            sess.load_cancel.cancel();
            sess.search_cancel.cancel();
            if let Some(prompt) = sess.vfs_prompt.take() {
                prompt.cancel();
            }
            if let Some(reply) = sess
                .reply
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
            {
                let _ = reply.send(res);
            }
        }
    }

    fn accept_incoming(&mut self, slot: &Arc<Mutex<Option<Request>>>) {
        let Some(req) = slot.lock().ok().and_then(|mut g| g.take()) else {
            return;
        };
        crate::prefs::invalidate();
        let id = self.next_id;
        self.next_id += 1;
        let mut sess = build_session(id, req);
        sess.cancel_watch = Some(watch_reply_cancellation(
            id,
            Arc::clone(&sess.reply),
            self.sender.clone(),
        ));
        let (loc, show_hidden, sort, rev) = (
            sess.location.clone(),
            sess.show_hidden,
            sess.sort_key,
            sess.sort_reversed,
        );
        self.sessions.push(sess);
        let is_computer = loc == Location::Computer;
        if !self.try_preload_session(id) {
            self.load_session(id, loc, show_hidden, sort, rev);
        }
        if !is_computer {
            self.read_devices();
        }
    }

    fn apply_thumbnails_ready(&mut self, batch: &[(PathBuf, u64, PathBuf)]) -> bool {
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
        let lookup = |e: &FileEntry| -> Option<&PathBuf> {
            if e.is_dir {
                return None;
            }
            let &(modified, thumb) = by_path.get(e.path.as_path())?;
            (crate::thumbnails::mtime_of(e) == modified).then_some(thumb)
        };
        let mut changed = false;
        for s in &mut self.sessions {
            if let Some(preview) = &mut s.preview
                && let Some(thumb) = lookup(&preview.entry)
            {
                preview.entry.thumbnail = Some(thumb.clone());
                changed = true;
            }
            let entries_may_match = s
                .location
                .as_path()
                .is_none_or(|dir| batch_parents.contains(dir));
            let matched = (entries_may_match && s.entries.iter().any(|e| lookup(e).is_some()))
                || s.search_results
                    .as_deref()
                    .is_some_and(|r| r.iter().any(|e| lookup(e).is_some()));
            if matched {
                s.thumb_gen = s.thumb_gen.wrapping_add(1);
                changed = true;
            }
        }
        changed
    }

    fn vfs_prompt_handler(&self, id: u64) -> crate::vfs::PromptHandler {
        let sender = self.sender.clone();
        Rc::new(move |request| {
            let (tx, rx) = oneshot::channel();
            sender.send(Message::VfsPromptRequested(
                id,
                Box::new(request),
                Arc::new(Mutex::new(Some(tx))),
            ));
            rx
        })
    }

    fn start_remote_mount(
        &self,
        id: u64,
        generation: u64,
        target: spiral_vfs_common::RemoteUri,
        from_connect: bool,
    ) {
        let handler = self.vfs_prompt_handler(id);
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let outcome = crate::vfs::mount(target.as_str(), handler).await;
            sender.send(Message::VfsMounted(
                id,
                generation,
                target,
                from_connect,
                outcome,
            ));
        })
        .detach();
    }

    fn replace_session_location(&mut self, id: u64, loc: Location) {
        if let Some(s) = self.session_mut(id) {
            let pos = s.history_pos;
            s.location = loc.clone();
            if let Some(slot) = s.history.get_mut(pos) {
                *slot = loc;
            }
        }
    }

    fn sync_discovery_lease(&mut self) {
        if self.display.is_none() {
            self.discovery_lease = None;
            return;
        }
        let wanted = self
            .sessions
            .iter()
            .any(|s| s.location == Location::Network || s.connect_server.is_some());
        match (wanted, self.discovery_lease.is_some()) {
            (true, false) => self.discovery_lease = Some(crate::vfs::DiscoveryLease::acquire()),
            (false, true) => self.discovery_lease = None,
            _ => {}
        }
    }

    fn activate_device(&mut self, id: u64, dev: DiskDevice) {
        if let Some(mount_point) = dev.mount_point {
            self.update(Message::Navigate(id, Location::Path(mount_point)));
        } else if dev.is_encrypted
            && let Some(object_path) = dev.object_path
        {
            if let Some(s) = self.session_mut(id) {
                s.error = None;
                s.unlock = Some(UnlockPrompt {
                    object_path,
                    name: dev.name,
                    passphrase: Secret::default(),
                });
            }
        } else if !dev.is_encrypted
            && let Some(object_path) = dev.object_path
        {
            let sender = self.sender.clone();
            meridian_loop::Task::start(async move {
                let mounted = crate::disks::mount_device(&object_path).await;
                sender.send(Message::DeviceMounted(id, mounted));
            })
            .detach();
        } else if let Some(remote_uri) = dev.remote_uri
            && let Some(target) = Location::from_uri(&remote_uri)
        {
            self.update(Message::Navigate(id, target));
        }
    }

    fn confirm_unlock(&mut self, id: u64) {
        let prompt = self.session_mut(id).and_then(|s| s.unlock.take());
        let Some(prompt) = prompt else {
            return;
        };
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let res = crate::disks::unlock_and_mount_device(
                &prompt.object_path,
                prompt.passphrase.as_str(),
            )
            .await;
            sender.send(Message::DeviceMounted(id, res));
        })
        .detach();
    }

    fn update_unlock(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::UnlockPassphrase(id, secret) => {
                if let Some(s) = self.session_mut(id)
                    && let Some(prompt) = &mut s.unlock
                {
                    prompt.passphrase = secret;
                }
            }
            Message::ConfirmUnlock(id) => self.confirm_unlock(id),
            Message::DismissUnlock(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.unlock = None;
                }
            }
            other => return Some(other),
        }
        None
    }

    fn finish_device_mount(&mut self, id: u64, mounted: Result<PathBuf, String>) {
        self.read_devices();
        match mounted {
            Ok(mount_point) => self.update(Message::Navigate(id, Location::Path(mount_point))),
            Err(error) => {
                if let Some(s) = self.session_mut(id) {
                    s.error = Some(error);
                }
            }
        }
    }

    fn navigate_session(&mut self, id: u64, loc: Location) {
        let params = self.session_mut(id).map(|s| {
            s.history.truncate(s.history_pos + 1);
            s.history.push(loc.clone());
            s.history_pos = s.history.len() - 1;
            s.location = loc.clone();
            s.reset_for_navigation();
            s.error = None;
            (s.show_hidden, s.sort_key, s.sort_reversed)
        });
        if let Some((h, k, r)) = params {
            self.load_session(id, loc, h, k, r);
        }
    }

    fn set_view_mode(&mut self, id: u64, mode: ViewMode) {
        if let Some(s) = self.session_mut(id)
            && s.view_mode != mode
        {
            s.view_mode = mode;
            crate::prefs::change_views(|v| v.chooser_view_mode = mode);
        }
    }

    fn toggle_view(&mut self, id: u64) {
        if let Some(s) = self.session_mut(id) {
            s.view_mode = match s.view_mode {
                ViewMode::Grid => ViewMode::List,
                _ => ViewMode::Grid,
            };
            let mode = s.view_mode;
            crate::prefs::change_views(|v| v.chooser_view_mode = mode);
        }
    }

    fn toggle_hidden(&mut self, id: u64) {
        let params = self.session_mut(id).map(|s| {
            s.show_hidden = !s.show_hidden;
            (
                s.location.clone(),
                s.show_hidden,
                s.sort_key,
                s.sort_reversed,
                s.searched(),
            )
        });
        if let Some((loc, h, k, r, searched)) = params {
            let is_path = loc.as_path().is_some();
            self.load_session(id, loc, h, k, r);
            if searched && is_path {
                self.search(id);
            }
        }
    }

    fn set_sort(&mut self, id: u64, key: SortKey, rev: bool) {
        crate::prefs::change_views(|v| {
            v.chooser_sort_key = key;
            v.chooser_sort_reversed = rev;
        });
        if let Some(s) = self.session_mut(id) {
            let kept = s.selected_paths();
            let query = s.search_query();
            let root = s.location.as_path().map(Path::to_path_buf);
            s.sort_key = key;
            s.sort_reversed = rev;
            let folders_first = crate::prefs::folders_first();
            crate::file_utils::sort_entries(
                Rc::make_mut(&mut s.entries).as_mut_slice(),
                key,
                rev,
                folders_first,
            );
            s.load_sort = (key, rev, folders_first);
            if let Some(results) = &mut s.search_results {
                crate::search::sort_results(
                    Rc::make_mut(results).as_mut_slice(),
                    root.as_deref(),
                    &query,
                    key,
                    rev,
                    folders_first,
                );
            }
            s.refresh_visible();
            s.select_paths(&kept);
        }
    }

    fn toggle_search(&mut self, id: u64) {
        let opened = self.session_mut(id).is_some_and(|s| {
            if s.search_open {
                s.end_search();
            } else {
                s.search_open = true;
                s.location_input = None;
            }
            s.search_open
        });
        if opened {
            self.sender.focus(("search-bar", id));
        }
    }

    fn apply_search_loaded(
        &mut self,
        id: u64,
        generation: u64,
        entries: Vec<FileEntry>,
        finished: bool,
    ) {
        if let Some(s) = self.session_mut(id)
            && s.search_gen == generation
        {
            let kept = s.selected_paths();
            let query = s.search_query();
            let root = s.location.as_path().map(Path::to_path_buf);
            let (sort_key, sort_reversed) = (s.sort_key, s.sort_reversed);
            let results = Rc::make_mut(s.search_results.get_or_insert_with(|| Rc::new(Vec::new())));
            crate::search::merge_results(
                results,
                entries,
                root.as_deref(),
                &query,
                sort_key,
                sort_reversed,
                crate::prefs::folders_first(),
            );
            s.refresh_visible();
            s.select_paths(&kept);
            if finished {
                s.searching = false;
            }
        }
    }

    fn click_item(&mut self, id: u64, idx: usize, keys: Modifiers) {
        let mut open_dir = None;
        let mut accept_now = false;
        if let Some(s) = self.session_mut(id)
            && let Some(entry) = s.visible_entries().get(idx).cloned()
        {
            let now = Instant::now();
            let is_double = s.last_click.is_some_and(|(li, at)| {
                li == idx && now.duration_since(at).as_millis() <= DOUBLE_CLICK_MS
            });
            s.last_click = Some((idx, now));
            s.cursor = Some(entry.path.clone());
            let multiple = matches!(s.mode, Mode::Open { multiple: true, .. });
            let click_keys = if multiple && s.selection_mode {
                Modifiers {
                    control: true,
                    ..Modifiers::default()
                }
            } else if multiple && !is_double {
                keys
            } else {
                Modifiers::default()
            };
            s.selection_mut().press(idx, click_keys);
            if matches!(s.mode, Mode::Save) && !entry.is_dir {
                s.save_name.clone_from(&entry.display_name);
            }
            if is_double && !s.selection_mode {
                if let Some(target) = entry.target_location() {
                    open_dir = Some(target);
                } else {
                    accept_now = true;
                }
            }
        }
        if let Some(loc) = open_dir {
            self.update(Message::Navigate(id, loc));
        } else if accept_now {
            self.update(Message::Accept(id));
        }
    }

    fn enter_selection_mode(&mut self, id: u64, idx: usize) {
        if let Some(s) = self.session_mut(id)
            && matches!(s.mode, Mode::Open { multiple: true, .. })
        {
            s.selection_mode = true;
            if !s.selection.is_chosen(idx) {
                s.selection_mut().press(
                    idx,
                    Modifiers {
                        control: true,
                        ..Modifiers::default()
                    },
                );
            }
        }
    }

    fn step_selection(&mut self, id: u64, to: usize, keys: Modifiers) {
        let Some(s) = self.session_mut(id) else {
            return;
        };
        let visible = s.visible_entries();
        let entry = visible.get(to).cloned();
        let Some(entry) = entry else {
            return;
        };
        s.cursor = Some(entry.path.clone());
        s.stepped += 1;
        let multiple = matches!(s.mode, Mode::Open { multiple: true, .. });
        let step_keys = if multiple { keys } else { Modifiers::default() };
        if !step_keys.control {
            s.selection_mut().press(to, step_keys);
        }
        if matches!(s.mode, Mode::Save) && !entry.is_dir {
            s.save_name.clone_from(&entry.display_name);
        }
    }

    fn band_select(&mut self, id: u64, band: BandPick) -> bool {
        let Some(s) = self.session_mut(id) else {
            return false;
        };
        if matches!(s.mode, Mode::Open { multiple: true, .. }) {
            let base = s.band_base.get_or_insert_with(|| Rc::clone(&s.selection));
            let mut selection = (**base).clone();
            selection.band(band.cells, band.keys);
            let changed = selection != *s.selection;
            if changed {
                s.selection = Rc::new(selection);
            }
            if band.ended {
                s.band_base = None;
            }
            changed
        } else if let Some(&first) = band.cells.first() {
            let mut next = (*s.selection).clone();
            next.press(first, Modifiers::default());
            if next == *s.selection {
                false
            } else {
                s.selection = Rc::new(next);
                true
            }
        } else {
            false
        }
    }

    fn activate_selection(&mut self, id: u64) {
        let target = self.session_mut(id).and_then(|s| {
            let visible = s.visible_entries();
            let chosen: Vec<&FileEntry> = s
                .selection
                .chosen()
                .filter_map(|i| visible.get(i))
                .collect();
            match chosen.as_slice() {
                [only] => only.target_location(),
                _ => None,
            }
        });
        if let Some(loc) = target {
            self.update(Message::Navigate(id, loc));
        } else {
            self.update(Message::Accept(id));
        }
    }

    fn reload_session(&mut self, id: u64) {
        let params = self.session_mut(id).map(|s| {
            (
                s.location.clone(),
                s.show_hidden,
                s.sort_key,
                s.sort_reversed,
                s.searched() && s.location.as_path().is_some(),
            )
        });
        if let Some((loc, h, k, r, searched)) = params {
            self.load_session(id, loc, h, k, r);
            if searched {
                self.search(id);
            }
        }
    }

    fn toggle_preview(&mut self, id: u64) {
        let thumbnails = self.thumbnails.clone();
        let to_load = self.session_mut(id).and_then(|s| {
            if s.preview.is_some() {
                s.preview = None;
                return None;
            }
            let visible = s.visible_entries();
            let mut entry = s
                .selection
                .chosen()
                .next()
                .and_then(|i| visible.get(i))
                .cloned()?;
            if entry.is_dir {
                return None;
            }
            thumbnails.attach_to(&mut entry);
            s.preview_gen += 1;
            let generation = s.preview_gen;
            s.preview = Some(ChooserPreview {
                entry: entry.clone(),
                shown: crate::ui::preview::Shown::Nothing,
                text_editor: None,
                loading: true,
                generation,
            });
            Some((entry, generation))
        });
        if let Some((entry, generation)) = to_load {
            let sender = self.sender.clone();
            meridian_loop::Task::start(async move {
                let shown = blocking::unblock(move || crate::ui::preview::load(&entry)).await;
                sender.send(Message::PreviewLoaded(id, generation, shown));
            })
            .detach();
        }
    }

    fn dismiss_on_escape(&mut self, id: u64) {
        let dismissed = self.session_mut(id).is_some_and(|s| {
            if let Some(prompt) = s.vfs_prompt.take() {
                prompt.cancel();
                true
            } else if s.unlock.is_some() {
                s.unlock = None;
                true
            } else if s.connect_server.is_some() {
                s.connect_server = None;
                true
            } else if s.preview.is_some() {
                s.preview = None;
                true
            } else if s.new_folder.is_some() {
                s.new_folder = None;
                true
            } else if s.replacing.is_some() {
                s.replacing = None;
                true
            } else if s.location_input.is_some() {
                s.location_input = None;
                s.location_completion = None;
                true
            } else if s.search_open {
                s.end_search();
                true
            } else if s.selection_mode {
                s.selection_mode = false;
                s.clear_selection();
                true
            } else {
                false
            }
        });
        if !dismissed {
            self.update(Message::Cancel(id));
        }
    }

    fn apply_folder_loaded(&mut self, id: u64, generation: u64, entries: Vec<FileEntry>) {
        if let Some(s) = self.session_mut(id)
            && s.load_gen == generation
        {
            s.load_listed = true;
            s.pending_select.clear();
            s.entries = Rc::new(entries);
            if s.searched() && s.location.as_path().is_none() {
                let kept = s.selected_paths();
                let query = s.search_query();
                let mut hits: Vec<FileEntry> = s
                    .entries
                    .iter()
                    .filter(|e| query.matches_name(e))
                    .cloned()
                    .collect();
                crate::search::sort_results(
                    &mut hits,
                    None,
                    &query,
                    s.sort_key,
                    s.sort_reversed,
                    crate::prefs::folders_first(),
                );
                s.search_results = Some(Rc::new(hits));
                s.refresh_visible();
                s.select_paths(&kept);
            } else {
                s.refresh_visible();
            }
            if let Some(made) = s.select_after.take()
                && let Some(at) = s.visible_entries().iter().position(|e| e.path == made)
            {
                s.clear_selection();
                s.selection_mut().press(at, Modifiers::default());
                s.cursor = Some(made);
            }
        }
    }

    fn apply_folder_chunk(
        &mut self,
        id: u64,
        generation: u64,
        chunk: Vec<FileEntry>,
        finished: bool,
    ) {
        if let Some(s) = self.session_mut(id)
            && s.load_gen == generation
        {
            if !s.load_listed {
                s.load_listed = true;
                if s.pending_select.is_empty() {
                    s.pending_select = s.selected_paths();
                }
                s.entries = Rc::new(Vec::new());
            }
            let mut wanted = s.selected_paths();
            for path in &s.pending_select {
                if !wanted.contains(path) {
                    wanted.push(path.clone());
                }
            }
            if !chunk.is_empty() {
                let current_sort = (s.sort_key, s.sort_reversed, crate::prefs::folders_first());
                let target = Rc::make_mut(&mut s.entries);
                if s.load_sort == current_sort {
                    crate::file_utils::merge_sorted_entries(
                        target,
                        chunk,
                        current_sort.0,
                        current_sort.1,
                        current_sort.2,
                    );
                } else {
                    target.extend(chunk);
                    crate::file_utils::sort_entries(
                        target,
                        current_sort.0,
                        current_sort.1,
                        current_sort.2,
                    );
                    s.load_sort = current_sort;
                }
            }
            s.refresh_visible();
            if !wanted.is_empty() {
                s.select_paths(&wanted);
            }
            if finished {
                s.pending_select.clear();
                if let Some(made) = s.select_after.take()
                    && let Some(at) = s.visible_entries().iter().position(|e| e.path == made)
                {
                    s.clear_selection();
                    s.selection_mut().press(at, Modifiers::default());
                    s.cursor = Some(made);
                }
            }
        }
    }

    fn accept_session(&mut self, id: u64) {
        let outcome = self
            .session_mut(id)
            .map_or(AcceptOutcome::Stay, resolve_accept_outcome);
        match outcome {
            AcceptOutcome::Reply(res) => self.finish_session(id, res),
            AcceptOutcome::Enter(loc) => self.update(Message::Navigate(id, loc)),
            AcceptOutcome::Stay => {}
        }
    }

    fn edit_location_input(&mut self, id: u64, text: String) {
        let sender = self.sender.clone();
        let Some(s) = self.session_mut(id) else {
            return;
        };
        // Completed after typing only, so deleting never fights the completion.
        let grew = text.len() > s.location_input.as_ref().map_or(0, String::len);
        s.location_input = Some(text.clone());
        s.location_completion = None;
        if grew {
            let current = s.location.clone();
            meridian_loop::Task::start(async move {
                let typed = text.clone();
                let suffix =
                    blocking::unblock(move || crate::location::folder_completion(&typed, &current))
                        .await;
                if let Some(suffix) = suffix {
                    sender.send(Message::LocationCompleted(id, text, suffix));
                }
            })
            .detach();
        }
    }

    fn submit_location(&mut self, id: u64) {
        let found = self.session_mut(id).and_then(|s| {
            let typed = s.location_input.take()?;
            s.location_completion = None;
            let found = Location::from_user_input(&typed, &s.location);
            if found.is_none() {
                s.error = Some(tr!("location-does-not-exist"));
            }
            found
        });
        if let Some(location) = found {
            self.update(Message::Navigate(id, location));
        }
    }

    fn reset_zoom(&mut self, id: u64) {
        if let Some(s) = self.session_mut(id) {
            if s.view_mode == ViewMode::Grid {
                s.grid_zoom = 96;
                crate::prefs::change_views(|v| v.chooser_grid_zoom = 96);
            } else {
                s.list_zoom = 32;
                crate::prefs::change_views(|v| v.chooser_list_zoom = 32);
            }
        }
    }

    fn confirm_new_folder(&mut self, id: u64) {
        let made = self.session_mut(id).and_then(|s| {
            let name = s.new_folder.take()?;
            let trimmed = name.trim();
            let dir = s.location.as_path()?;
            if let Verdict::Error(error) =
                crate::naming::validate(trimmed, None, true, crate::naming::name_max(dir))
            {
                s.error = Some(if error.is_empty() {
                    tr!("enter-a-valid-file-name")
                } else {
                    error
                });
                return None;
            }
            let path = dir.join(trimmed);
            match std::fs::create_dir(&path) {
                Ok(()) => {
                    s.select_after = Some(path);
                    Some((
                        s.location.clone(),
                        s.show_hidden,
                        s.sort_key,
                        s.sort_reversed,
                    ))
                }
                Err(error) => {
                    s.error = Some(error.to_string());
                    None
                }
            }
        });
        if let Some((location, hidden, key, reversed)) = made {
            self.load_session(id, location, hidden, key, reversed);
        }
    }

    fn update_session(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::Incoming(slot) => self.accept_incoming(&slot),
            Message::ClockFormatChanged(clock_24h) => self.clock_24h = clock_24h,
            Message::CornerScaleChanged(corner_scale) => self.corner_scale = corner_scale,
            Message::Devices(devices) => {
                if *self.devices != devices {
                    self.devices = Rc::new(devices);
                }
            }
            Message::DevicesChanged => {
                if !self.sessions.is_empty() {
                    self.read_devices();
                }
            }
            Message::Redraw => {}
            Message::ThumbnailsReady(batch) => {
                let _ = self.apply_thumbnails_ready(&batch);
            }
            Message::ActivateDevice(id, dev) => self.activate_device(id, *dev),
            Message::DeviceMounted(id, mounted) => self.finish_device_mount(id, mounted),
            Message::EjectDevice(id, dev) => {
                let sender = self.sender.clone();
                meridian_loop::Task::start(async move {
                    let res = crate::disks::unmount_device(&dev, false)
                        .await
                        .map(|_| ())
                        .map_err(|err| match err {
                            crate::disks::UnmountError::Busy { holders } if !holders.is_empty() => {
                                format!("{} {}", crate::tr!("drive-busy-apps"), holders.join(", "))
                            }
                            crate::disks::UnmountError::Busy { .. } => {
                                crate::tr!("drive-busy-generic")
                            }
                            crate::disks::UnmountError::Failed(why) => why,
                        });
                    sender.send(Message::DeviceUnmounted(id, res));
                })
                .detach();
            }
            Message::DeviceUnmounted(id, res) => {
                self.read_devices();
                if let Err(err) = res
                    && let Some(s) = self.session_mut(id)
                {
                    s.error = Some(err);
                }
            }
            Message::VfsDiscovered(entries) => {
                crate::vfs::set_cached_discovered(entries.clone());
                let listed = Rc::new(crate::vfs::discovered_file_entries(&entries));
                for s in &mut self.sessions {
                    if s.location == Location::Network {
                        s.entries = Rc::clone(&listed);
                        s.refresh_visible();
                    }
                }
            }
            Message::VfsEvent(event) => {
                if let crate::vfs::VfsEvent::MountLost { id: mount_id, .. } = event {
                    let mut mounts = crate::vfs::cached_mounts();
                    mounts.retain(|mount| mount.id != mount_id);
                    crate::vfs::set_cached_mounts(mounts);
                }
                self.read_devices();
                if self.display.is_some()
                    && self
                        .sessions
                        .iter()
                        .any(|s| s.location == Location::Network)
                {
                    let sender = self.sender.clone();
                    meridian_loop::Task::start(async move {
                        if let Ok(entries) = crate::vfs::list_discovered().await {
                            sender.send(Message::VfsDiscovered(entries));
                        }
                    })
                    .detach();
                }
            }
            Message::WindowChanged { id, width, height } => {
                if let Some(s) = self.session_mut(id) {
                    s.window_size = Some((width, height));
                    s.narrow = width < 600.0;
                }
            }
            Message::Cancel(id) => {
                self.finish_session(id, Err(PortalError::Cancelled("cancelled".into())));
            }
            other => return Some(other),
        }
        None
    }

    fn update_navigation(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::Navigate(id, loc) => self.navigate_session(id, loc),
            Message::GoBack(id) => {
                if self.sessions.iter().any(|s| s.id == id && s.search_open) {
                    if let Some(s) = self.session_mut(id) {
                        s.end_search();
                    }
                } else {
                    self.step_history(id, false);
                }
            }
            Message::GoForward(id) => self.step_history(id, true),
            Message::GoUp(id) => {
                if let Some(parent) = self.session_mut(id).and_then(|s| s.location.parent()) {
                    self.update(Message::Navigate(id, parent));
                }
            }
            Message::ToggleView(id) => self.toggle_view(id),
            Message::SetViewMode(id, mode) => self.set_view_mode(id, mode),
            Message::EditLeftOut(id, left) => {
                if let Some(s) = self.session_mut(id) {
                    s.edit_left_out = left;
                }
            }
            Message::ToggleHidden(id) => self.toggle_hidden(id),
            Message::SetSort(id, key, rev) => self.set_sort(id, key, rev),
            Message::Reload(id) => self.reload_session(id),
            Message::FolderLoaded(id, generation, entries) => {
                self.apply_folder_loaded(id, generation, entries);
            }
            Message::FolderChunk(id, generation, chunk, finished) => {
                self.apply_folder_chunk(id, generation, chunk, finished);
            }
            Message::Zoom(id, inward) => self.zoom_session(id, if inward { 1 } else { -1 }),
            Message::ZoomSteps(id, steps) => self.zoom_session(id, steps),
            Message::ZoomReset(id) => self.reset_zoom(id),
            other => return Some(other),
        }
        None
    }

    fn update_selection(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::ToggleSearch(id) => self.toggle_search(id),
            Message::SearchInput(id, text) => {
                if let Some(s) = self.session_mut(id) {
                    s.search_text = text;
                }
                self.search(id);
            }
            Message::SearchLoaded(id, generation, entries, finished) => {
                self.apply_search_loaded(id, generation, entries, finished);
            }
            Message::SaveNameInput(id, text) => {
                if let Some(s) = self.session_mut(id) {
                    s.save_name = text;
                    s.error = None;
                }
            }
            Message::SelectFilter(id, idx) => {
                if let Some(s) = self.session_mut(id)
                    && idx < s.filters.len()
                    && s.active_filter != idx
                {
                    s.active_filter = idx;
                    s.refresh_visible();
                    s.clear_selection();
                    s.band_base = None;
                    s.last_click = None;
                    if let Some(cursor) = &s.cursor
                        && !s.visible_entries().iter().any(|e| &e.path == cursor)
                    {
                        s.cursor = None;
                    }
                }
            }
            Message::SetChoice(id, key, value) => {
                if let Some(s) = self.session_mut(id) {
                    s.choice_values.insert(key, value);
                }
            }
            Message::ItemClick(id, idx, keys) => self.click_item(id, idx, keys),
            Message::EnterSelectionMode(id, idx) => self.enter_selection_mode(id, idx),
            Message::ExitSelectionMode(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.selection_mode = false;
                    s.clear_selection();
                }
            }
            Message::Step(id, to, keys) => self.step_selection(id, to, keys),
            Message::BandSelect(id, band) => {
                let _ = self.band_select(id, band);
            }
            Message::SelectAll(id) => {
                if let Some(s) = self.session_mut(id)
                    && matches!(s.mode, Mode::Open { multiple: true, .. })
                {
                    let len = s.visible_entries().len();
                    s.selection_mut().all(len);
                }
            }
            Message::ActivateSelection(id) => self.activate_selection(id),
            other => return Some(other),
        }
        None
    }

    fn update_location_bar(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::StartEditLocation(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.end_search();
                    s.location_input = Some(s.location.editable_text());
                    s.location_completion = None;
                }
                self.sender.focus(("location-bar", id));
            }
            Message::EditLocationInput(id, text) => self.edit_location_input(id, text),
            Message::LocationCompleted(id, typed, suffix) => {
                if let Some(s) = self.session_mut(id)
                    && s.location_input.as_ref() == Some(&typed)
                {
                    s.location_completion = Some(suffix);
                }
            }
            Message::SubmitLocation(id) => self.submit_location(id),
            Message::CancelEditLocation(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.location_input = None;
                    s.location_completion = None;
                }
            }
            other => return Some(other),
        }
        None
    }

    fn update_dialogs(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::TogglePreview(id) => self.toggle_preview(id),
            Message::PreviewLoaded(id, generation, shown) => {
                if let Some(s) = self.session_mut(id)
                    && let Some(preview) = &mut s.preview
                    && preview.generation == generation
                {
                    preview.text_editor = match &shown {
                        crate::ui::preview::Shown::Text(text) => Some(
                            crate::ui::preview::TextEditor::new(&preview.entry.path, text),
                        ),
                        _ => None,
                    };
                    preview.shown = shown;
                    preview.loading = false;
                }
            }
            Message::DismissPreview(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.preview = None;
                }
            }
            Message::EscapePressed(id) => self.dismiss_on_escape(id),
            Message::Accept(id) => self.accept_session(id),
            Message::OpenNewFolder(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.new_folder = Some(String::new());
                }
            }
            Message::NewFolderInput(id, text) => {
                if let Some(s) = self.session_mut(id) {
                    s.new_folder = Some(text);
                }
            }
            Message::ConfirmReplace(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.replace_agreed = s.replacing.take().unwrap_or_default();
                }
                self.update(Message::Accept(id));
            }
            Message::DismissReplace(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.replacing = None;
                }
            }
            Message::DismissNewFolder(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.new_folder = None;
                }
            }
            Message::ConfirmNewFolder(id) => self.confirm_new_folder(id),
            Message::OpenConnectServer(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.connect_server = Some(crate::ui::vfs_dialogs::ConnectServerState::default());
                }
            }
            Message::ConnectServerAction(id, action) => self.handle_connect_action(id, action),
            Message::VfsPromptRequested(id, request, reply) => {
                let tx = reply.lock().ok().and_then(|mut slot| slot.take())?;
                if let Some(s) = self.session_mut(id) {
                    if let Some(old) = s.vfs_prompt.take() {
                        old.cancel();
                    }
                    s.vfs_prompt = Some(crate::ui::vfs_dialogs::VfsPromptState::new(*request, tx));
                } else {
                    let _ = tx.send(spiral_vfs_common::PromptReply::Cancel);
                }
            }
            Message::VfsPromptAction(id, action) => {
                if let Some(s) = self.session_mut(id)
                    && s.vfs_prompt
                        .as_mut()
                        .is_some_and(|prompt| prompt.apply(action))
                {
                    s.vfs_prompt = None;
                }
            }
            Message::VfsExportsLoaded(id, generation, res) => match res {
                Ok(entries) => self.apply_folder_loaded(id, generation, entries),
                Err(err) => {
                    if let Some(s) = self.session_mut(id)
                        && s.load_gen == generation
                    {
                        s.error = Some(err);
                    }
                }
            },
            Message::VfsMounted(id, generation, target, from_connect, outcome) => {
                self.finish_vfs_mount(id, generation, &target, from_connect, outcome);
            }
            other => return Some(other),
        }
        None
    }

    fn finish_vfs_mount(
        &mut self,
        id: u64,
        generation: u64,
        target: &spiral_vfs_common::RemoteUri,
        from_connect: bool,
        outcome: Result<spiral_vfs_common::MountInfo, String>,
    ) {
        self.read_devices();
        match outcome {
            Ok(info) => {
                let dest = crate::vfs::mount_for_uri_in(target, std::slice::from_ref(&info))
                    .map_or_else(|| PathBuf::from(&info.mount_path), |(_, path)| path);
                if from_connect {
                    if let Some(s) = self.session_mut(id) {
                        s.connect_server = None;
                    }
                    self.navigate_session(id, Location::Path(dest));
                } else if let Some((h, k, r)) = self
                    .session_mut(id)
                    .filter(|s| s.load_gen == generation)
                    .map(|s| (s.show_hidden, s.sort_key, s.sort_reversed))
                {
                    self.replace_session_location(id, Location::Path(dest.clone()));
                    self.load_session(id, Location::Path(dest), h, k, r);
                }
            }
            Err(err) => {
                if let Some(s) = self.session_mut(id) {
                    if from_connect && let Some(connect) = &mut s.connect_server {
                        connect.busy = false;
                        connect.error = Some(err);
                    } else {
                        s.error = Some(err);
                    }
                }
            }
        }
    }

    fn handle_connect_action(&mut self, id: u64, action: crate::ui::vfs_dialogs::ConnectAction) {
        use crate::ui::vfs_dialogs::ConnectOutcome;
        let Some((outcome, generation)) = self.session_mut(id).and_then(|s| {
            let generation = s.load_gen;
            Some((s.connect_server.as_mut()?.apply(action), generation))
        }) else {
            return;
        };
        match outcome {
            ConnectOutcome::Stay => {}
            ConnectOutcome::Cancel => {
                if let Some(s) = self.session_mut(id) {
                    s.connect_server = None;
                }
            }
            ConnectOutcome::Forget(uri) => {
                crate::vfs::forget_server_and_credentials(&uri);
                self.read_devices();
            }
            ConnectOutcome::Navigate(loc) => {
                if let Some(s) = self.session_mut(id) {
                    s.connect_server = None;
                }
                self.navigate_session(id, loc);
            }
            ConnectOutcome::Mount(uri) => {
                self.start_remote_mount(id, generation, uri, true);
            }
        }
    }
}

enum AcceptOutcome {
    Reply(ashpd::backend::Result<SelectedFiles>),
    Enter(Location),
    Stay,
}

fn open_accept_paths(
    s: &ChooserSession,
    chosen: &[FileEntry],
    multiple: bool,
    directory: bool,
) -> Result<Vec<PathBuf>, AcceptOutcome> {
    let mut list: Vec<PathBuf> = chosen
        .iter()
        .filter(|e| directory == e.is_dir)
        .map(|e| e.path.clone())
        .collect();
    if list.is_empty()
        && directory
        && let Some(dir) = s.location.as_path()
    {
        list.push(dir.to_path_buf());
    }
    if list.is_empty() {
        if let [only] = chosen
            && only.is_dir
        {
            return Err(AcceptOutcome::Enter(Location::Path(only.path.clone())));
        }
        return Err(AcceptOutcome::Stay);
    }
    if !multiple {
        list.truncate(1);
    }
    Ok(list)
}

fn build_selected_files(
    s: &ChooserSession,
    paths: Vec<PathBuf>,
) -> ashpd::backend::Result<SelectedFiles> {
    let mut sel = SelectedFiles::default();
    for p in paths {
        let raw = uri_of_path(&p);
        let uri = Uri::parse(&raw)
            .map_err(|err| PortalError::Failed(format!("invalid file URI {raw}: {err}")))?;
        sel = sel.uri(uri);
    }
    for (k, v) in &s.choice_values {
        sel = sel.choice(k, v);
    }
    if let Some(f) = s.filters.get(s.active_filter) {
        sel = sel.current_filter(Some(f.clone()));
    }
    Ok(sel)
}

fn check_save_overwrite(s: &mut ChooserSession, paths: &[PathBuf]) -> bool {
    // The application is given the right to write what is chosen: an
    // existing file is replaced only once the user says so, a folder
    // never.
    match taken(paths) {
        Err(()) => {
            s.error = Some(tr!("a-folder-with-this-name-already"));
            false
        }
        Ok(existing)
            if !existing.is_empty() && std::mem::take(&mut s.replace_agreed) != existing =>
        {
            s.replacing = Some(existing);
            false
        }
        Ok(_) => true,
    }
}

fn resolve_accept_outcome(s: &mut ChooserSession) -> AcceptOutcome {
    if matches!(
        s.location,
        Location::Computer | Location::Network | Location::RemoteHost(_) | Location::Remote(_)
    ) {
        if let Some(only) = s
            .selection
            .chosen()
            .next()
            .filter(|_| s.selection.len() == 1)
            .and_then(|idx| s.visible_entries().get(idx).cloned())
            .and_then(|entry| entry.target_location())
        {
            return AcceptOutcome::Enter(only);
        }
        return AcceptOutcome::Stay;
    }
    let visible = s.visible_entries();
    let chosen: Vec<FileEntry> = s
        .selection
        .chosen()
        .filter_map(|i| visible.get(i).cloned())
        .collect();
    let paths = match &s.mode {
        Mode::Open {
            multiple,
            directory,
        } => match open_accept_paths(s, &chosen, *multiple, *directory) {
            Ok(paths) => paths,
            Err(outcome) => return outcome,
        },
        Mode::Save => {
            let name = s.save_name.trim();
            if !valid_single_name(name) {
                s.error = Some(tr!("enter-a-valid-file-name"));
                return AcceptOutcome::Stay;
            }
            let Some(dir) = s.location.as_path() else {
                return AcceptOutcome::Stay;
            };
            vec![dir.join(name)]
        }
        Mode::SaveFiles(names) => {
            let Some(dir) = s.location.as_path() else {
                return AcceptOutcome::Stay;
            };
            let list: Vec<PathBuf> = names
                .iter()
                .filter_map(|n| safe_save_file_name(n))
                .map(|n| dir.join(n))
                .collect();
            if list.is_empty() {
                s.error = Some(tr!("enter-a-valid-file-name"));
                return AcceptOutcome::Stay;
            }
            list
        }
    };
    if matches!(s.mode, Mode::Save | Mode::SaveFiles(_)) && !check_save_overwrite(s, &paths) {
        return AcceptOutcome::Stay;
    }
    AcceptOutcome::Reply(build_selected_files(s, paths))
}

impl App for PortalApp {
    type Message = Message;

    fn shows(&self) -> bool {
        false
    }

    fn update(&mut self, message: Message) {
        let remaining = self
            .update_session(message)
            .and_then(|m| self.update_unlock(m))
            .and_then(|m| self.update_navigation(m))
            .and_then(|m| self.update_selection(m))
            .and_then(|m| self.update_location_bar(m))
            .and_then(|m| self.update_dialogs(m));
        self.sync_discovery_lease();
        debug_assert!(remaining.is_none(), "unhandled chooser message");
    }

    fn update_changed(&mut self, message: Message) -> bool {
        if let Message::ClockFormatChanged(clock_24h) = message {
            let changed = self.clock_24h != clock_24h;
            self.clock_24h = clock_24h;
            return changed;
        }
        if let Message::CornerScaleChanged(corner_scale) = message {
            let changed = (self.corner_scale - corner_scale).abs() > 1e-4;
            self.corner_scale = corner_scale;
            return changed;
        }
        if let Message::EditLeftOut(id, left) = message {
            if let Some(s) = self.session_mut(id) {
                let changed = s.edit_left_out != left;
                s.edit_left_out = left;
                return changed;
            }
            return false;
        }
        if let Message::Devices(devices) = message {
            if *self.devices == devices {
                return false;
            }
            self.devices = Rc::new(devices);
            return true;
        }
        if let Message::DevicesChanged = message {
            if !self.sessions.is_empty() {
                self.read_devices();
            }
            return false;
        }
        if let Message::ThumbnailsReady(batch) = message {
            return self.apply_thumbnails_ready(&batch);
        }
        if let Message::BandSelect(id, band) = message {
            return self.band_select(id, band);
        }
        if let Message::WindowChanged { id, width, height } = message {
            if let Some(s) = self.session_mut(id) {
                let prev_narrow = s.narrow;
                let prev_stacked = s.footer_stacked();
                let prev_compact = s.computer_compact();
                s.window_size = Some((width, height));
                s.narrow = width < 600.0;
                return s.narrow != prev_narrow
                    || s.footer_stacked() != prev_stacked
                    || (s.location == Location::Computer && s.computer_compact() != prev_compact)
                    || s.preview.is_some();
            }
            return false;
        }
        self.update(message);
        true
    }

    fn body(&self, _cx: &Context) -> Body<Message> {
        Body::page(Page::new(empty()))
    }

    fn windows(&self) -> Vec<ExtraWindow<Message>> {
        self.sessions
            .iter()
            .map(|s| {
                let id = s.id;
                let mut opts = WindowOptions::new()
                    .title(&s.title)
                    .app_id(format!("{APP_ID}.Chooser"))
                    .size(920, 620)
                    .min_size(420, 360)
                    .modal(s.modal);
                if let Some(parent) = &s.parent {
                    opts = opts.parent(parent);
                }
                let body = chooser_body(
                    s,
                    &self.devices,
                    &self.thumbnails,
                    self.clock_24h,
                    self.corner_scale,
                )
                .on_close(Message::Cancel(id))
                .on_window_change(move |geom| Message::WindowChanged {
                    id,
                    width: geom.width,
                    height: geom.height,
                });
                let clock_24h = self.clock_24h;
                let corner_scale = self.corner_scale;
                let sender = self.sender.clone();
                ExtraWindow::new(("portal-chooser", id), s.title.clone(), move |cx| {
                    if cx.clock_24h() != clock_24h {
                        sender.send(Message::ClockFormatChanged(cx.clock_24h()));
                    }
                    if (cx.style().corner_scale - corner_scale).abs() > 1e-4 {
                        sender.send(Message::CornerScaleChanged(cx.style().corner_scale));
                    }
                    body
                })
                .independent()
                .options(opts)
            })
            .collect()
    }
}

impl ChooserSession {
    fn selection_mut(&mut self) -> &mut Selection {
        Rc::make_mut(&mut self.selection)
    }

    fn clear_selection(&mut self) {
        if !self.selection.is_empty() {
            Rc::make_mut(&mut self.selection).clear();
        }
    }

    fn reset_for_navigation(&mut self) {
        self.clear_selection();
        self.pending_select.clear();
        self.selection_mode = false;
        self.cursor = None;
        self.band_base = None;
        self.preview = None;
        self.end_search();
    }

    /// Ends the search it shows, going back to the folder's files.
    fn end_search(&mut self) {
        self.search_cancel.cancel();
        self.search_gen += 1;
        self.searching = false;
        self.search_results = None;
        self.search_open = false;
        self.search_text.clear();
        self.refresh_visible();
    }

    fn search_query(&self) -> crate::search::SearchQuery {
        crate::search::SearchQuery {
            text: self.search_text.clone(),
            show_hidden: self.show_hidden,
            recursive: crate::prefs::recursive_search_for(&self.location),
            ..crate::search::SearchQuery::default()
        }
    }

    /// Whether a search is typed and the files it finds are shown.
    fn searched(&self) -> bool {
        self.search_open && !self.search_text.trim().is_empty()
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        let visible = self.visible_entries();
        self.selection
            .chosen()
            .filter_map(|i| visible.get(i).map(|e| e.path.clone()))
            .collect()
    }

    fn select_paths(&mut self, paths: &[PathBuf]) {
        let indices: Vec<usize> = self
            .visible
            .iter()
            .enumerate()
            .filter(|(_, e)| paths.contains(&e.path))
            .map(|(i, _)| i)
            .collect();
        self.clear_selection();
        if let Some(&first) = indices.first() {
            self.selection_mut().press(first, Modifiers::default());
            if indices.len() > 1 {
                self.selection_mut().band(indices, Modifiers::default());
            }
        }
        if let Some(cursor) = &self.cursor
            && !self.visible.iter().any(|e| &e.path == cursor)
        {
            self.cursor = None;
        }
    }

    fn refresh_visible(&mut self) {
        let dir_only = matches!(
            self.mode,
            Mode::Open {
                directory: true,
                ..
            }
        );
        let filter = self.filters.get(self.active_filter);
        let source = self.search_results.as_ref().unwrap_or(&self.entries);
        let passthrough = !dir_only
            && filter
                .is_none_or(|f| f.pattern_filters().is_empty() && f.mimetype_filters().is_empty());
        if passthrough {
            self.visible = Rc::clone(source);
            return;
        }
        let filtered: Vec<FileEntry> = source
            .iter()
            .filter(|e| {
                if dir_only && !e.is_dir {
                    return false;
                }
                if let Some(f) = filter
                    && !e.is_dir
                    && !filter_matches(f, e)
                {
                    return false;
                }
                true
            })
            .cloned()
            .collect();
        self.visible = Rc::new(filtered);
    }

    fn visible_entries(&self) -> &[FileEntry] {
        self.visible.as_slice()
    }

    fn visible_entries_rc(&self) -> Rc<Vec<FileEntry>> {
        Rc::clone(&self.visible)
    }
}

/// Whether `entry` is one `filter` lets through: by a pattern of its
/// name, or its type being one of the filter's or a kind of one.
fn filter_matches(filter: &FileFilter, entry: &FileEntry) -> bool {
    let patterns = filter.pattern_filters();
    let types = filter.mimetype_filters();
    if patterns.is_empty() && types.is_empty() {
        return true;
    }
    if patterns
        .iter()
        .any(|pattern| crate::glob::matches(pattern, &entry.display_name))
    {
        return true;
    }
    let mime = crate::file_utils::mime_db();
    types.iter().any(|kind| mime.is_a(&entry.mime_type, kind))
}

fn watch_reply_cancellation(
    id: u64,
    reply_slot: Arc<Mutex<Option<oneshot::Sender<ashpd::backend::Result<SelectedFiles>>>>>,
    sender: Sender<Message>,
) -> meridian_loop::Task {
    meridian_loop::Task::start(async move {
        futures_util::future::poll_fn(|cx| {
            let mut guard = reply_slot.lock().unwrap_or_else(PoisonError::into_inner);
            match guard.as_mut() {
                Some(tx) => tx.poll_canceled(cx),
                None => Poll::Ready(()),
            }
        })
        .await;
        let still_open = reply_slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some();
        if still_open {
            sender.send(Message::Cancel(id));
        }
    })
}

fn valid_single_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/') && !name.contains('\0')
}

fn safe_portal_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() || path.as_os_str().as_encoded_bytes().contains(&0) {
        return None;
    }
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    Some(path.to_path_buf())
}

fn safe_save_file_name(path: &Path) -> Option<OsString> {
    let mut components = path.components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(name)), None)
            if !name.is_empty() && !name.as_encoded_bytes().contains(&0) =>
        {
            Some(name.to_os_string())
        }
        _ => None,
    }
}

fn unescape_mnemonic(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '_' {
            if chars.peek() == Some(&'_') {
                chars.next();
                out.push('_');
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[expect(
    clippy::too_many_arguments,
    reason = "async directory loader parameters"
)]
fn spawn_path_loader(
    sender: Sender<Message>,
    id: u64,
    generation: u64,
    dir: PathBuf,
    show_hidden: bool,
    sort: SortKey,
    rev: bool,
    folders_first: bool,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    let read_tags = crate::prefs::use_tags();
    let count_items = crate::prefs::counts_for(&Location::Path(dir.clone()));
    meridian_loop::Task::start(async move {
        let (found, arrived) = async_channel::bounded::<Vec<FileEntry>>(4);
        let read = blocking::unblock(move || {
            let mut held = Vec::new();
            let mut handed = Instant::now();
            let _ = crate::folder::read_directory(
                &dir,
                show_hidden,
                read_tags,
                count_items,
                &cancel,
                |batch| {
                    held.extend(batch);
                    if handed.elapsed() >= CHOOSER_HANDOVER {
                        let mut chunk = std::mem::take(&mut held);
                        crate::file_utils::sort_entries(&mut chunk, sort, rev, folders_first);
                        let _ = found.send_blocking(chunk);
                        handed = Instant::now();
                    }
                },
            );
            crate::file_utils::sort_entries(&mut held, sort, rev, folders_first);
            held
        });
        while let Ok(chunk) = arrived.recv().await {
            sender.send(Message::FolderChunk(id, generation, chunk, false));
        }
        let rest = read.await;
        sender.send(Message::FolderChunk(id, generation, rest, true));
    })
    .detach();
}

struct RequestParts {
    mode: Mode,
    accept_label: Option<String>,
    modal: bool,
    filters: Vec<FileFilter>,
    current_filter: Option<FileFilter>,
    choices: Vec<Choice>,
    start: Option<PathBuf>,
    save_name: String,
}

fn unpack_request_kind(kind: Kind) -> RequestParts {
    match kind {
        Kind::Open(o) => RequestParts {
            mode: Mode::Open {
                multiple: o.multiple().unwrap_or(false),
                directory: o.directory().unwrap_or(false),
            },
            accept_label: o.accept_label().map(str::to_owned),
            modal: o.modal().unwrap_or(true),
            filters: o.filters().to_vec(),
            current_filter: o.current_filter().cloned(),
            choices: o.choices().to_vec(),
            start: o
                .current_folder()
                .and_then(|p| safe_portal_path(p.as_ref())),
            save_name: String::new(),
        },
        Kind::Save(o) => {
            let safe_file = o.current_file().and_then(|f| safe_portal_path(f.as_ref()));
            let start = safe_file
                .as_deref()
                .and_then(|f| f.parent().map(Path::to_path_buf))
                .or_else(|| {
                    o.current_folder()
                        .and_then(|p| safe_portal_path(p.as_ref()))
                });
            let save_name = o
                .current_name()
                .filter(|n| valid_single_name(n))
                .map(str::to_owned)
                .or_else(|| {
                    safe_file
                        .as_deref()
                        .and_then(|f| f.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                        .filter(|n| valid_single_name(n))
                })
                .unwrap_or_default();
            RequestParts {
                mode: Mode::Save,
                accept_label: o.accept_label().map(str::to_owned),
                modal: o.modal().unwrap_or(true),
                filters: o.filters().to_vec(),
                current_filter: o.current_filter().cloned(),
                choices: o.choices().to_vec(),
                start,
                save_name,
            }
        }
        Kind::SaveFiles(o) => RequestParts {
            mode: Mode::SaveFiles(
                o.files()
                    .iter()
                    .filter_map(|f| safe_save_file_name(f.as_ref()).map(PathBuf::from))
                    .collect(),
            ),
            accept_label: o.accept_label().map(str::to_owned),
            modal: o.modal().unwrap_or(true),
            filters: Vec::new(),
            current_filter: None,
            choices: o.choices().to_vec(),
            start: o
                .current_folder()
                .and_then(|p| safe_portal_path(p.as_ref())),
            save_name: String::new(),
        },
    }
}

fn initial_choice_values(choices: &[Choice]) -> HashMap<String, String> {
    let mut choice_values = HashMap::new();
    for c in choices {
        let initial = c.initial_selection();
        let value = if c.pairs().is_empty() {
            if initial == "true" { "true" } else { "false" }.to_owned()
        } else if c.pairs().iter().any(|(k, _)| *k == initial) {
            initial.to_owned()
        } else {
            c.pairs()
                .first()
                .map(|(k, _)| (*k).to_owned())
                .unwrap_or_default()
        };
        choice_values.insert(c.id().to_owned(), value);
    }
    choice_values
}

fn resolve_filters(filters: &mut Vec<FileFilter>, current_filter: Option<&FileFilter>) -> usize {
    if let Some(cur) = current_filter
        && !filters.contains(cur)
    {
        filters.push(cur.clone());
    }
    current_filter
        .and_then(|cur| filters.iter().position(|f| f == cur))
        .unwrap_or(0)
}

fn resolve_accept_label(accept_label: Option<String>, mode: &Mode) -> String {
    accept_label
        .map(|s| unescape_mnemonic(&s))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| match mode {
            Mode::Open {
                directory: true, ..
            } => tr!("choose"),
            Mode::Open { .. } => tr!("open"),
            Mode::Save | Mode::SaveFiles(_) => tr!("save"),
        })
}

fn build_session(id: u64, req: Request) -> ChooserSession {
    let vp = crate::prefs::views();
    let parent = req.parent.as_ref().and_then(|p| match p {
        WindowIdentifierType::Wayland(handle) => Some(handle.clone()),
        WindowIdentifierType::X11(_) => None,
    });
    let RequestParts {
        mode,
        accept_label,
        modal,
        mut filters,
        current_filter,
        choices,
        start,
        save_name,
    } = unpack_request_kind(req.kind);

    let active_filter = resolve_filters(&mut filters, current_filter.as_ref());
    let start_dir = start
        .filter(|p| p.is_dir())
        .unwrap_or_else(meridian_dirs::home);
    let start_loc = Location::Path(start_dir);
    let choice_values = initial_choice_values(&choices);
    let accept = resolve_accept_label(accept_label, &mode);

    ChooserSession {
        id,
        title: if req.title.is_empty() {
            accept.clone()
        } else {
            req.title
        },
        parent,
        modal,
        mode,
        accept_label: accept,
        filters,
        active_filter,
        choices,
        choice_values,
        history: vec![start_loc.clone()],
        history_pos: 0,
        location: start_loc,
        entries: Rc::new(Vec::new()),
        visible: Rc::new(Vec::new()),
        selection: Rc::new(Selection::default()),
        selection_mode: false,
        cursor: None,
        stepped: 0,
        band_base: None,
        view_mode: vp.chooser_view_mode,
        sort_key: vp.chooser_sort_key,
        sort_reversed: vp.chooser_sort_reversed,
        show_hidden: vp.show_hidden,
        search_open: false,
        search_text: String::new(),
        search_results: None,
        searching: false,
        search_cancel: crate::search::CancelGuard::new(),
        search_gen: 0,
        save_name,
        error: None,
        window_size: None,
        narrow: false,
        edit_left_out: false,
        location_input: None,
        location_completion: None,
        grid_zoom: vp.chooser_grid_zoom,
        list_zoom: vp.chooser_list_zoom,
        new_folder: None,
        replacing: None,
        replace_agreed: Vec::new(),
        select_after: None,
        pending_select: Vec::new(),
        preview: None,
        preview_gen: 0,
        load_gen: 0,
        load_cancel: crate::search::CancelGuard::new(),
        load_listed: false,
        load_sort: (
            vp.chooser_sort_key,
            vp.chooser_sort_reversed,
            crate::prefs::folders_first(),
        ),
        thumb_gen: 0,
        connect_server: None,
        vfs_prompt: None,
        unlock: None,
        last_click: None,
        reply: Arc::new(Mutex::new(Some(req.reply))),
        cancel_watch: None,
    }
}

fn chooser_toolbar_middle(s: &ChooserSession) -> View<Message> {
    let id = s.id;
    if s.search_open {
        return crate::ui::toolbar::search_pill(
            &s.search_text,
            tr!("search-folder"),
            move |t| Message::SearchInput(id, t),
            Message::SearchInput(id, String::new()),
            Message::ToggleSearch(id),
            ("search-bar", id),
        );
    }
    if let Some(typed) = &s.location_input {
        return crate::ui::toolbar::location_edit_row(
            typed,
            s.location_completion.as_deref(),
            move |t| Message::EditLocationInput(id, t),
            Message::SubmitLocation(id),
            Message::CancelEditLocation(id),
            ("location-bar", id),
        );
    }
    let crumbs: Vec<Crumb<Message>> = s
        .location
        .crumbs()
        .into_iter()
        .map(|(ic, name, target)| {
            let crumb = Crumb::new(name, Message::Navigate(id, target));
            match ic {
                Some(ic) => crumb.icon(ic),
                None => crumb,
            }
        })
        .collect();
    let edit = icon_button("document-edit-symbolic", tr!("edit-location"))
        .active(false)
        .on_press(Message::StartEditLocation(id));
    row![
        path_bar(crumbs).key("path-bar"),
        capsule([edit]).overflow_priority(u32::MAX - 1),
    ]
    .spacing(8.0)
    .max_width(460.0)
    .align(Align::Center, Align::Center)
    .on_overflow(move |left| Message::EditLeftOut(id, !left.is_empty()))
    .key("path-bar-row")
    .into()
}

fn chooser_sidebar_places(
    id: u64,
    active_location: &Location,
    is_hidden: &impl Fn(&str) -> bool,
) -> (Vec<View<Message>>, Vec<View<Message>>) {
    let place_row = |icon: &str, name: String, location: Location| {
        let key = location.to_uri();
        sidebar_item(
            icon,
            name,
            *active_location == location,
            Message::Navigate(id, location),
        )
        .key(key)
    };
    let places: Vec<View<Message>> = if is_hidden("section:places") {
        Vec::new()
    } else {
        crate::ui::sidebar::places(false)
            .into_iter()
            .filter(|(_, _, location)| {
                *location != Location::Trash && !is_hidden(&location.to_uri())
            })
            .map(|(icon, name, location)| place_row(icon, name, location))
            .collect()
    };
    let marked: Vec<View<Message>> = if is_hidden("section:bookmarks") {
        Vec::new()
    } else {
        crate::ui::sidebar::bookmarked()
            .into_iter()
            .filter(|(_, _, location, _)| !is_hidden(&location.to_uri()))
            .map(|(icon, name, location, _)| place_row(icon, name, location))
            .collect()
    };
    (places, marked)
}

fn chooser_sidebar_devices(
    id: u64,
    active_location: &Location,
    devices: &[DiskDevice],
    is_hidden: &impl Fn(&str) -> bool,
) -> Vec<View<Message>> {
    if is_hidden("section:devices") {
        return Vec::new();
    }
    let use_network = crate::prefs::use_network();
    let mut seen_keys = HashMap::new();
    devices
        .iter()
        .filter(|dev| {
            !dev.is_system
                && !dev.is_saved_server
                && (dev.group != crate::disks::DeviceGroup::Network || use_network)
                && !is_hidden(&dev.id)
        })
        .map(|dev| {
            let chosen = dev
                .mount_point
                .as_ref()
                .is_some_and(|mp| *active_location == Location::Path(mp.clone()));
            let row_key = crate::disks::unique_device_key(&dev.id, &mut seen_keys);
            let row = sidebar_item(
                crate::ui::sidebar::device_symbol(dev),
                dev.name.clone(),
                chosen,
                Message::ActivateDevice(id, Box::new(dev.clone())),
            )
            .tooltip(dev.tooltip())
            .key(("dev", row_key));
            if dev.is_mounted {
                row
            } else {
                row.opacity(DISABLED)
            }
        })
        .collect()
}

fn chooser_sidebar_tags(
    id: u64,
    active_location: &Location,
    opening: bool,
    sidebar_row: f32,
    is_hidden: &impl Fn(&str) -> bool,
) -> Vec<View<Message>> {
    if !(opening && crate::prefs::views().use_tags && !is_hidden("section:tags")) {
        return Vec::new();
    }
    crate::tags::all()
        .into_iter()
        .filter(|tag| !is_hidden(&Location::Tag(tag.name.clone()).to_uri()))
        .map(|tag| {
            let location = Location::Tag(tag.name.clone());
            let chosen = *active_location == location;
            let content = crate::ui::sidebar::tag_content(&tag);
            let item = overlay![if chosen {
                content.foreground(paint::ACCENT_TEXT)
            } else {
                content
            }]
            .min_size(0.0, sidebar_row)
            .radius(8.0)
            .hover_background(paint::LIST_ROW_HOVER)
            .pressed_background(paint::LIST_ROW_PRESSED)
            .on_press(Message::Navigate(id, location))
            .accessible_name(tag.name.clone())
            .key(("tag", tag.name));
            if chosen {
                item.background(Paint::Foreground(0.1)).into()
            } else {
                item.into()
            }
        })
        .collect()
}

struct ChooserSidebarKey {
    id: u64,
    location: Location,
    opening: bool,
    devices: Rc<Vec<DiskDevice>>,
    prefs_gen: u64,
    bookmarks_gen: u64,
    user_dirs_gen: u64,
    density: meridian_toolkit::Density,
}

impl PartialEq for ChooserSidebarKey {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.location == other.location
            && self.opening == other.opening
            && Rc::ptr_eq(&self.devices, &other.devices)
            && self.prefs_gen == other.prefs_gen
            && self.bookmarks_gen == other.bookmarks_gen
            && self.user_dirs_gen == other.user_dirs_gen
            && self.density == other.density
    }
}

fn render_chooser_sidebar(key: &ChooserSidebarKey) -> View<Message> {
    let hidden = crate::prefs::hidden_places();
    let is_hidden = |k: &str| hidden.iter().any(|h| h == k);
    let (places, marked) = chooser_sidebar_places(key.id, &key.location, &is_hidden);
    let disks = chooser_sidebar_devices(key.id, &key.location, key.devices.as_slice(), &is_hidden);
    let tagged = chooser_sidebar_tags(
        key.id,
        &key.location,
        key.opening,
        key.density.metrics().sidebar_row,
        &is_hidden,
    );
    let mut sections: Vec<View<Message>> = Vec::new();
    for (sec_key, title, rows) in [
        ("sec-places", tr!("places"), places),
        ("sec-bookmarks", tr!("bookmarks"), marked),
        ("sec-devices", tr!("devices"), disks),
        ("sec-tags", tr!("tags"), tagged),
    ] {
        if !rows.is_empty() {
            sections.push(
                column([sidebar_title(title)].into_iter().chain(rows))
                    .spacing(SIDEBAR_SPACING)
                    .animate(Spring::SWIFT)
                    .key(sec_key)
                    .into(),
            );
        }
    }
    column(sections).spacing(SIDEBAR_SECTIONS).into()
}

fn chooser_sidebar(s: &ChooserSession, devices: &Rc<Vec<DiskDevice>>) -> View<Message> {
    let key = ChooserSidebarKey {
        id: s.id,
        location: s.location.clone(),
        opening: matches!(s.mode, Mode::Open { .. }),
        devices: Rc::clone(devices),
        prefs_gen: crate::prefs::generation(),
        bookmarks_gen: crate::bookmarks::generation(),
        user_dirs_gen: crate::file_utils::user_dirs_generation(),
        density: meridian_toolkit::density(),
    };
    let content = memo(key, render_chooser_sidebar);
    sidebar(std::iter::once((content, Vec::new())))
        .expand()
        .into()
}

#[derive(Clone, Copy)]
struct ChooserGridStyle {
    id: u64,
    zoom: f32,
    cell_width: f32,
    tile_pad: f32,
    is_network: bool,
    thumbnails: bool,
    multiple: bool,
    sel_mode: bool,
}

fn chooser_grid_tile(
    entry: &FileEntry,
    idx: usize,
    chosen: bool,
    style: ChooserGridStyle,
    thumbnails: &crate::thumbnails::ThumbnailStore,
) -> View<Message> {
    let thumb = style
        .thumbnails
        .then(|| thumbnails.thumbnail_for(entry))
        .flatten();
    if style.thumbnails && thumb.is_none() {
        crate::thumbnails::want(entry, idx);
    }
    let ic: View<Message> = crate::ui::views::file_icon(entry, thumb.as_deref(), style.zoom, 8.0);
    let proto = style
        .is_network
        .then_some(entry.protocol_tag.as_deref())
        .flatten()
        .map(|tag| {
            crate::ui::views::protocol_sticker(tag)
                .align(Align::End, Align::End)
                .margin(Insets::all(2.0))
        });
    let icon_box = overlay![ic.align(Align::Center, Align::Center), ..proto]
        .min_size(style.zoom, style.zoom)
        .max_width(style.zoom)
        .max_height(style.zoom);
    let check_badge = style.sel_mode.then(|| {
        check(chosen)
            .align(Align::End, Align::Start)
            .margin(Insets::all(6.0))
    });
    let id = style.id;
    let tile = crate::ui::views::washed_tile(
        overlay![
            column![
                icon_box.align(Align::Center, Align::Start),
                label(entry.display_name.clone())
                    .ellipsize_in_middle()
                    .max_lines(2)
                    .centered()
                    .max_text_width(style.cell_width - 2.0 * style.tile_pad)
                    .align(Align::Center, Align::Start),
            ]
            .spacing(6.0)
            .margin(Insets::all(style.tile_pad)),
            ..check_badge,
        ]
        .radius(10.0)
        .selected(chosen),
        chosen,
    )
    .on_press_with(move |keys| Message::ItemClick(id, idx, keys));
    let tile = if style.multiple {
        tile.on_finger_menu(move |_, _| Message::EnterSelectionMode(id, idx))
    } else {
        tile
    };
    tile.key(entry.path.clone()).into()
}

struct ChooserGridKey {
    id: u64,
    location: Location,
    search_open: bool,
    visible: Rc<Vec<FileEntry>>,
    selection: Rc<Selection>,
    cursor: Option<PathBuf>,
    stepped: u64,
    grid_zoom: u32,
    multiple: bool,
    sel_mode: bool,
    body_top: f32,
    prefs_gen: u64,
    icon_gen: u64,
    thumb_gen: u64,
    thumbnails: crate::thumbnails::ThumbnailStore,
    density: meridian_toolkit::Density,
}

impl PartialEq for ChooserGridKey {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.location == other.location
            && self.search_open == other.search_open
            && Rc::ptr_eq(&self.visible, &other.visible)
            && Rc::ptr_eq(&self.selection, &other.selection)
            && self.cursor == other.cursor
            && self.stepped == other.stepped
            && self.grid_zoom == other.grid_zoom
            && self.multiple == other.multiple
            && self.sel_mode == other.sel_mode
            && self.body_top.to_bits() == other.body_top.to_bits()
            && self.prefs_gen == other.prefs_gen
            && self.icon_gen == other.icon_gen
            && self.thumb_gen == other.thumb_gen
            && self.density == other.density
    }
}

fn render_chooser_grid(key: &ChooserGridKey) -> View<Message> {
    let id = key.id;
    let visible = Rc::clone(&key.visible);
    let sel = Rc::clone(&key.selection);
    let thumbs = key.thumbnails.clone();
    let cursor = key
        .cursor
        .as_ref()
        .and_then(|c| visible.iter().position(|e| &e.path == c));
    #[expect(clippy::cast_precision_loss, reason = "an icon size")]
    let zoom = key.grid_zoom as f32;
    let cell = crate::ui::views::grid_cell(zoom, 0.0);
    let spacing = crate::ui::views::grid_spacing();
    let style = ChooserGridStyle {
        id,
        zoom,
        cell_width: cell.0,
        tile_pad: crate::ui::views::grid_tile_padding(),
        is_network: key.location == Location::Network,
        thumbnails: crate::prefs::thumbnails_for(&key.location),
        multiple: key.multiple,
        sel_mode: key.sel_mode,
    };
    let grid = lazy_grid(4, visible.len(), cell, move |idx| {
        chooser_grid_tile(&visible[idx], idx, sel.is_chosen(idx), style, &thumbs)
    })
    .spacing(spacing)
    .fit_columns(1, 16)
    .on_band(move |band| Message::BandSelect(id, band.into()))
    .on_step(cursor, move |to, keys| Message::Step(id, to, keys))
    .on_key(move |keystroke| chooser_files_key(id, keystroke));
    let grid = if key.search_open {
        grid
    } else {
        grid.autofocus()
    };
    let grid = match cursor {
        Some(at) => grid.scroll_into_view(at, at, key.stepped),
        None => grid,
    };
    scroll(Axis::Down, grid.margin(Insets::all(spacing)))
        .scroll_insets(key.body_top, 0.0)
        .expand()
        .into()
}

fn chooser_grid(
    s: &ChooserSession,
    visible: Rc<Vec<FileEntry>>,
    thumbnails: &crate::thumbnails::ThumbnailStore,
    multiple: bool,
    sel_mode: bool,
    body_top: f32,
) -> View<Message> {
    let key = ChooserGridKey {
        id: s.id,
        location: s.location.clone(),
        search_open: s.search_open,
        visible,
        selection: Rc::clone(&s.selection),
        cursor: s.cursor.clone(),
        stepped: s.stepped,
        grid_zoom: s.grid_zoom,
        multiple,
        sel_mode,
        body_top,
        prefs_gen: crate::prefs::generation(),
        icon_gen: crate::custom_icon::generation(),
        thumb_gen: s.thumb_gen,
        thumbnails: thumbnails.clone(),
        density: meridian_toolkit::density(),
    };
    memo(key, render_chooser_grid).expand()
}

fn chooser_sort_items(s: &ChooserSession) -> Vec<MenuItem<Message>> {
    let id = s.id;
    [
        (tr!("a-z"), SortKey::Name, false),
        (tr!("z-a"), SortKey::Name, true),
        (tr!("last-modified"), SortKey::Modified, true),
        (tr!("first-modified"), SortKey::Modified, false),
        (tr!("size"), SortKey::Size, true),
        (tr!("type"), SortKey::Type, false),
    ]
    .into_iter()
    .map(|(label, key, reversed)| {
        let on = s.sort_key == key
            && (s.sort_reversed == reversed || !matches!(key, SortKey::Name | SortKey::Modified));
        MenuItem::new(label, Message::SetSort(id, key, reversed)).checked(on)
    })
    .collect()
}

fn chooser_menu(s: &ChooserSession, has_parent: bool, can_forward: bool) -> Vec<MenuItem<Message>> {
    let id = s.id;
    let computer = s.location == Location::Computer;
    let edit_in_menu = s.edit_left_out && s.location_input.is_none() && !s.search_open;
    let mut menu = Vec::new();
    if s.narrow {
        let mut nav = vec![
            MenuItem::new(tr!("parent-folder"), Message::GoUp(id)).enabled(has_parent),
            MenuItem::new(tr!("forward"), Message::GoForward(id)).enabled(can_forward),
        ];
        if edit_in_menu {
            nav.push(MenuItem::new(
                tr!("edit-location"),
                Message::StartEditLocation(id),
            ));
        }
        menu.push(MenuItem::submenu(tr!("navigation"), vec![nav]));
    } else if edit_in_menu {
        menu.push(MenuItem::new(
            tr!("edit-location"),
            Message::StartEditLocation(id),
        ));
    }
    let modes = vec![
        MenuItem::new(tr!("grid"), Message::SetViewMode(id, ViewMode::Grid))
            .checked(s.view_mode == ViewMode::Grid),
        MenuItem::new(tr!("list"), Message::SetViewMode(id, ViewMode::List))
            .checked(s.view_mode != ViewMode::Grid),
    ];
    let mut view_sections = vec![modes];
    if !computer {
        view_sections.push(vec![
            MenuItem::new(tr!("larger-icons"), Message::Zoom(id, true)),
            MenuItem::new(tr!("smaller-icons"), Message::Zoom(id, false)),
            MenuItem::new(tr!("normal-size"), Message::ZoomReset(id)),
        ]);
    }
    menu.push(MenuItem::submenu(tr!("view"), view_sections));
    if !computer {
        menu.push(MenuItem::submenu(tr!("sort"), vec![chooser_sort_items(s)]));
    }
    menu.push(
        MenuItem::new(tr!("show-hidden-files"), Message::ToggleHidden(id)).checked(s.show_hidden),
    );
    menu
}

#[derive(Clone, Copy)]
struct ChooserListStyle {
    sel_mode: bool,
    thumbnails: bool,
    icon_size: f32,
    is_network: bool,
    clock_24h: bool,
}

fn chooser_list_cell(
    e: &FileEntry,
    kind: Shown,
    row_chosen: bool,
    row_idx: usize,
    style: ChooserListStyle,
    thumbnails: &crate::thumbnails::ThumbnailStore,
) -> View<Message> {
    match kind {
        Shown::Name => row![
            ..style.sel_mode.then(|| check(row_chosen)),
            {
                let thumb = style
                    .thumbnails
                    .then(|| thumbnails.thumbnail_for(e))
                    .flatten();
                if style.thumbnails && thumb.is_none() {
                    crate::thumbnails::want(e, row_idx);
                }
                crate::ui::views::file_icon(e, thumb.as_deref(), style.icon_size, 4.0)
                    .align(Align::Center, Align::Center)
            },
            label(e.display_name.clone()).ellipsize_in_middle(),
            ..style
                .is_network
                .then_some(e.protocol_tag.as_deref())
                .flatten()
                .map(crate::ui::views::protocol_sticker::<Message>),
            empty().expand_width(),
        ]
        .spacing(8.0)
        .into(),
        Shown::Location => label(
            e.path
                .parent()
                .map(crate::file_utils::folder_shown)
                .unwrap_or_default(),
        )
        .font(Font::SMALL)
        .opacity(DIM)
        .ellipsize_in_middle()
        .align(Align::Start, Align::Center)
        .into(),
        Shown::Size => label(if e.is_dir {
            "—".into()
        } else {
            crate::prefs::size(e.size)
        })
        .font(Font::SMALL)
        .opacity(DIM)
        .into(),
        Shown::Modified => label(
            e.modified
                .as_ref()
                .map(|ts| crate::prefs::date(ts, style.clock_24h))
                .unwrap_or_default(),
        )
        .font(Font::SMALL)
        .opacity(DIM)
        .into(),
    }
}

fn chooser_list_columns(searched: bool) -> (Vec<TableColumn<Message>>, Rc<[Shown]>) {
    let column = |title, width: Option<f32>, align| {
        let col = TableColumn::new(title).align(align);
        match width {
            Some(w) => col.width(w),
            None => col.fill(),
        }
    };
    let mut cols = vec![column(tr!("name"), None, Align::Start)];
    let mut kinds = vec![Shown::Name];
    if searched {
        cols.push(column(tr!("location"), Some(LOCATION_WIDTH), Align::Start));
        kinds.push(Shown::Location);
    }
    cols.push(column(tr!("size"), Some(96.0), Align::End));
    cols.push(column(tr!("modified"), Some(128.0), Align::Start));
    kinds.extend([Shown::Size, Shown::Modified]);
    (cols, kinds.into())
}

struct ChooserListKey {
    id: u64,
    location: Location,
    searched: bool,
    search_open: bool,
    visible: Rc<Vec<FileEntry>>,
    selection: Rc<Selection>,
    cursor: Option<PathBuf>,
    stepped: u64,
    sort_key: SortKey,
    sort_reversed: bool,
    list_zoom: u32,
    multiple: bool,
    sel_mode: bool,
    clock_24h: bool,
    body_top: f32,
    prefs_gen: u64,
    icon_gen: u64,
    thumb_gen: u64,
    thumbnails: crate::thumbnails::ThumbnailStore,
    density: meridian_toolkit::Density,
}

impl PartialEq for ChooserListKey {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.location == other.location
            && self.searched == other.searched
            && self.search_open == other.search_open
            && Rc::ptr_eq(&self.visible, &other.visible)
            && Rc::ptr_eq(&self.selection, &other.selection)
            && self.cursor == other.cursor
            && self.stepped == other.stepped
            && self.sort_key == other.sort_key
            && self.sort_reversed == other.sort_reversed
            && self.list_zoom == other.list_zoom
            && self.multiple == other.multiple
            && self.sel_mode == other.sel_mode
            && self.clock_24h == other.clock_24h
            && self.body_top.to_bits() == other.body_top.to_bits()
            && self.prefs_gen == other.prefs_gen
            && self.icon_gen == other.icon_gen
            && self.thumb_gen == other.thumb_gen
            && self.density == other.density
    }
}

fn render_chooser_list(key: &ChooserListKey) -> View<Message> {
    let id = key.id;
    let visible = Rc::clone(&key.visible);
    let cursor = key
        .cursor
        .as_ref()
        .and_then(|c| visible.iter().position(|e| &e.path == c));
    #[expect(clippy::cast_precision_loss, reason = "an icon size")]
    let icon_size = key.list_zoom.clamp(16, 64) as f32;
    let (cols, kinds) = chooser_list_columns(key.searched);
    let sel = Rc::clone(&key.selection);
    let row_sel = Rc::clone(&sel);
    let vis_cell = Rc::clone(&visible);
    let thumbs = key.thumbnails.clone();
    let sorted_by = |kind| kinds.iter().position(|&k| k == kind).unwrap_or(0);
    let sorted = Some(Sorted {
        column: match key.sort_key {
            SortKey::Size => sorted_by(Shown::Size),
            SortKey::Modified => sorted_by(Shown::Modified),
            _ => 0,
        },
        ascending: !key.sort_reversed,
    });
    let sorting = Rc::clone(&kinds);
    let style = ChooserListStyle {
        sel_mode: key.sel_mode,
        thumbnails: crate::prefs::thumbnails_for(&key.location),
        icon_size,
        is_network: key.location == Location::Network,
        clock_24h: key.clock_24h,
    };
    let multiple = key.multiple;
    let tbl = table(cols, visible.len(), move |row_idx, col_idx| {
        let e = &vis_cell[row_idx];
        let kind = kinds.get(col_idx).copied().unwrap_or(Shown::Name);
        chooser_list_cell(e, kind, row_sel.is_chosen(row_idx), row_idx, style, &thumbs)
    })
    .sorted(sorted, move |st| {
        let key = match sorting.get(st.column) {
            Some(Shown::Size) => SortKey::Size,
            Some(Shown::Modified) => SortKey::Modified,
            _ => SortKey::Name,
        };
        Message::SetSort(id, key, !st.ascending)
    })
    .on_press(move |idx, keys| Message::ItemClick(id, idx, keys))
    .row_selected(move |idx| sel.is_chosen(idx))
    .each_row(move |idx, row| {
        if multiple {
            row.on_finger_menu(move |_, _| Message::EnterSelectionMode(id, idx))
        } else {
            row
        }
    })
    .row_height(crate::ui::views::list_row_height(icon_size))
    .row_spacing(crate::ui::views::list_row_spacing())
    .washed()
    .top_clearance(key.body_top)
    .scroll_insets(0.0, 8.0)
    .on_band(move |band| Message::BandSelect(id, band.into()))
    .on_step(cursor, move |to, keys| Message::Step(id, to, keys));
    let tbl = if key.search_open {
        tbl
    } else {
        tbl.autofocus()
    };
    let tbl = match cursor {
        Some(at) => tbl.scroll_into_view(at, at, key.stepped),
        None => tbl,
    };
    View::from(tbl).on_key(move |keystroke| chooser_files_key(id, keystroke))
}

fn chooser_list(
    s: &ChooserSession,
    visible: Rc<Vec<FileEntry>>,
    thumbnails: &crate::thumbnails::ThumbnailStore,
    multiple: bool,
    sel_mode: bool,
    clock_24h: bool,
    body_top: f32,
) -> View<Message> {
    let key = ChooserListKey {
        id: s.id,
        location: s.location.clone(),
        searched: s.search_results.is_some(),
        search_open: s.search_open,
        visible,
        selection: Rc::clone(&s.selection),
        cursor: s.cursor.clone(),
        stepped: s.stepped,
        sort_key: s.sort_key,
        sort_reversed: s.sort_reversed,
        list_zoom: s.list_zoom,
        multiple,
        sel_mode,
        clock_24h,
        body_top,
        prefs_gen: crate::prefs::generation(),
        icon_gen: crate::custom_icon::generation(),
        thumb_gen: s.thumb_gen,
        thumbnails: thumbnails.clone(),
        density: meridian_toolkit::density(),
    };
    memo(key, render_chooser_list).expand()
}

struct ChooserComputerKey {
    id: u64,
    list_mode: bool,
    compact_pane: bool,
    body_top: f32,
    devices: Rc<Vec<DiskDevice>>,
    prefs_gen: u64,
    density: meridian_toolkit::Density,
}

impl PartialEq for ChooserComputerKey {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.list_mode == other.list_mode
            && self.compact_pane == other.compact_pane
            && self.body_top.to_bits() == other.body_top.to_bits()
            && Rc::ptr_eq(&self.devices, &other.devices)
            && self.prefs_gen == other.prefs_gen
            && self.density == other.density
    }
}

fn render_chooser_computer(key: &ChooserComputerKey) -> View<Message> {
    let id = key.id;
    let actions = crate::ui::views::ComputerActions {
        activate: Rc::new(move |dev: &DiskDevice| {
            Message::ActivateDevice(id, Box::new(dev.clone()))
        }),
        open_new_tab: None,
        eject: Some(Rc::new(move |dev: &DiskDevice| {
            Message::EjectDevice(id, Box::new(dev.clone()))
        })),
        menu: None,
        show_hidden: None,
        on_drop: None,
        ask_drop: false,
        connect_server: Some(Message::OpenConnectServer(id)),
        busy_devices: Rc::default(),
    };
    let pane_width = key
        .compact_pane
        .then_some(crate::ui::views::COMPUTER_GRID_MIN_WIDTH - 1.0);
    crate::ui::views::computer_page(
        key.devices.as_slice(),
        key.list_mode,
        pane_width,
        crate::ui::views::PaneChrome {
            top: key.body_top,
            bottom: 0.0,
        },
        &actions,
    )
}

fn chooser_computer_area(
    s: &ChooserSession,
    devices: &Rc<Vec<DiskDevice>>,
    body_top: f32,
) -> View<Message> {
    let key = ChooserComputerKey {
        id: s.id,
        list_mode: s.view_mode == ViewMode::List,
        compact_pane: s.computer_compact(),
        body_top,
        devices: Rc::clone(devices),
        prefs_gen: crate::prefs::generation(),
        density: meridian_toolkit::density(),
    };
    memo(key, render_chooser_computer).expand()
}

fn chooser_list_area(
    s: &ChooserSession,
    devices: &Rc<Vec<DiskDevice>>,
    thumbnails: &crate::thumbnails::ThumbnailStore,
    clock_24h: bool,
    multiple: bool,
    sel_mode: bool,
    body_top: f32,
) -> View<Message> {
    if s.location == Location::Computer {
        return chooser_computer_area(s, devices, body_top);
    }
    let id = s.id;
    let visible = s.visible_entries_rc();
    let placeholder_insets = Insets {
        top: body_top,
        ..Insets::default()
    };
    let area: View<Message> = if visible.is_empty() && s.searched() && s.searching {
        overlay![
            spinner()
                .align(Align::Center, Align::Center)
                .margin(placeholder_insets)
        ]
        .expand()
        .into()
    } else if visible.is_empty() && s.searched() {
        empty_state("system-search-symbolic", tr!("no-results-found"))
            .description(tr!("try-a-different-search-term-or"))
            .margin(placeholder_insets)
            .into()
    } else if visible.is_empty() {
        empty_state("folder-open-symbolic", tr!("folder-is-empty"))
            .margin(placeholder_insets)
            .into()
    } else if s.view_mode == ViewMode::Grid {
        chooser_grid(s, visible, thumbnails, multiple, sel_mode, body_top)
    } else {
        chooser_list(
            s, visible, thumbnails, multiple, sel_mode, clock_24h, body_top,
        )
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "notches of a wheel, a few at a time"
    )]
    area.on_zoom(move |steps: f32| Message::ZoomSteps(id, steps as i32))
}

fn chooser_overlays(s: &ChooserSession) -> Vec<View<Message>> {
    let id = s.id;
    let mut overlays = Vec::new();
    if let Some(preview) = &s.preview {
        overlays.push(crate::ui::preview::quick_card(
            &preview.entry,
            &preview.shown,
            preview.text_editor.as_ref(),
            preview.generation,
            preview.loading,
            s.window_size,
            Message::DismissPreview(id),
        ));
    }
    if let Some(name) = &s.new_folder {
        overlays.push(new_folder_dialog(s, name));
    }
    if let Some(replacing) = &s.replacing {
        overlays.push(replace_dialog(s, replacing));
    }
    if let Some(connect) = &s.connect_server {
        let recent = crate::vfs::saved_servers();
        overlays.push(crate::ui::vfs_dialogs::connect_server_dialog(
            connect,
            &recent,
            move |action| Message::ConnectServerAction(id, action),
        ));
    }
    if let Some(prompt) = &s.vfs_prompt {
        overlays.push(crate::ui::vfs_dialogs::vfs_prompt_dialog(
            prompt,
            move |action| Message::VfsPromptAction(id, action),
        ));
    }
    if let Some(unlock) = &s.unlock {
        overlays.push(crate::ui::dialogs::unlock_drive_dialog(
            &unlock.name,
            &unlock.passphrase,
            move |secret| Message::UnlockPassphrase(id, secret),
            Message::DismissUnlock(id),
            Message::ConfirmUnlock(id),
        ));
    }
    overlays
}

fn chooser_shortcuts(s: &ChooserSession, makes_folders: bool) -> Vec<(&'static str, Message)> {
    let id = s.id;
    let mut shortcuts = vec![
        ("Escape", Message::EscapePressed(id)),
        ("<Control>h", Message::ToggleHidden(id)),
        ("<Control>f", Message::ToggleSearch(id)),
        ("<Control>l", Message::StartEditLocation(id)),
        ("<Alt>Left", Message::GoBack(id)),
        ("<Alt>Right", Message::GoForward(id)),
        ("<Alt>Up", Message::GoUp(id)),
        ("F5", Message::Reload(id)),
        ("<Control>r", Message::Reload(id)),
        ("<Control>plus", Message::Zoom(id, true)),
        ("<Control>equal", Message::Zoom(id, true)),
        ("<Control>minus", Message::Zoom(id, false)),
        ("<Control>0", Message::ZoomReset(id)),
        ("<Control>KP_0", Message::ZoomReset(id)),
    ];
    if matches!(s.mode, Mode::Open { multiple: true, .. }) {
        shortcuts.push(("<Control>a", Message::SelectAll(id)));
    }
    if makes_folders {
        shortcuts.push(("<Control><Shift>n", Message::OpenNewFolder(id)));
    }
    shortcuts
}

fn chooser_page(s: &ChooserSession, content: View<Message>, makes_folders: bool) -> Page<Message> {
    let id = s.id;
    let can_back = s.history_pos > 0 || s.search_open;
    let can_forward = s.history_pos + 1 < s.history.len();
    let has_parent = s.location.parent().is_some();
    let computer = s.location == Location::Computer;
    let back = icon_button("go-previous-symbolic", tr!("back"))
        .enabled(can_back)
        .on_press_maybe(can_back.then_some(Message::GoBack(id)));
    let mut page = Page::new(content)
        .under_toolbar()
        .key("chooser")
        .leading(back);
    if !s.narrow {
        let forward = icon_button("go-next-symbolic", tr!("forward"))
            .enabled(can_forward)
            .on_press_maybe(can_forward.then_some(Message::GoForward(id)));
        let up = icon_button("go-up-symbolic", tr!("parent-folder"))
            .enabled(has_parent)
            .on_press_maybe(has_parent.then_some(Message::GoUp(id)));
        page = page.leading(forward).up(up);
    }
    page = page.middle(chooser_toolbar_middle(s));
    if !computer {
        let search = icon_button("system-search-symbolic", tr!("search"))
            .active(s.search_open)
            .on_press(Message::ToggleSearch(id));
        page = page.action(search);
    }
    if makes_folders {
        page = page.action(
            icon_button("folder-new-symbolic", tr!("new-folder"))
                .on_press(Message::OpenNewFolder(id)),
        );
    }
    if !s.narrow {
        let other_view = match s.view_mode {
            ViewMode::Grid => ViewMode::List,
            _ => ViewMode::Grid,
        };
        page = page.action(
            icon_button(other_view.icon(), other_view.label()).on_press(Message::ToggleView(id)),
        );
    }
    page.menu(chooser_menu(s, has_parent, can_forward))
}

fn chooser_body(
    s: &ChooserSession,
    devices: &Rc<Vec<DiskDevice>>,
    thumbnails: &crate::thumbnails::ThumbnailStore,
    clock_24h: bool,
    corner_scale: f32,
) -> Body<Message> {
    let id = s.id;
    let makes_folders = matches!(
        s.mode,
        Mode::Save
            | Mode::SaveFiles(_)
            | Mode::Open {
                directory: true,
                ..
            }
    );
    let top_clearance = meridian_toolkit::toolbar_height(corner_scale);
    let title_bar = (!s.title.is_empty()).then(|| {
        label(s.title.clone())
            .font(Font::HEADING)
            .ellipsize()
            .align(Align::Start, Align::Center)
            .margin(Insets {
                top: top_clearance + 2.0,
                right: 16.0,
                bottom: 6.0,
                left: 16.0,
            })
            .key("chooser-title")
    });
    let network_bar = (s.location == Location::Network).then(|| {
        row![
            empty().expand_width(),
            button(tr!("connect-to-server-ellipsis"))
                .on_press(Message::OpenConnectServer(id))
                .key("chooser-connect-to-server"),
        ]
        .margin(Insets {
            top: if title_bar.is_some() {
                4.0
            } else {
                top_clearance + 4.0
            },
            right: 16.0,
            bottom: 8.0,
            left: 16.0,
        })
    });
    let has_static_top = title_bar.is_some() || network_bar.is_some();
    let body_top = if has_static_top { 0.0 } else { top_clearance };
    let multiple = matches!(s.mode, Mode::Open { multiple: true, .. });
    let sel_mode = multiple && s.selection_mode;
    let list_area = chooser_list_area(
        s, devices, thumbnails, clock_24h, multiple, sel_mode, body_top,
    );
    let content: View<Message> = column![
        ..title_bar,
        ..network_bar,
        list_area.expand(),
        empty()
            .min_size(0.0, 1.0)
            .background(Paint::Foreground(meridian_style::LINE))
            .expand_width(),
        chooser_footer(s, sel_mode),
    ]
    .into();
    let mut page = chooser_page(s, content, makes_folders);
    if has_static_top {
        page = page.scrolled_past_top(false);
    }
    let mut body = Body::sidebar(chooser_sidebar(s, devices), page);
    let overlays = chooser_overlays(s);
    if !overlays.is_empty() {
        body = body.over(overlays);
    }
    chooser_shortcuts(s, makes_folders)
        .into_iter()
        .fold(body, |body, (accelerator, told)| {
            body.shortcut(accelerator, told)
        })
}

impl ChooserSession {
    fn footer_stacked(&self) -> bool {
        self.narrow || self.window_size.is_some_and(|(w, _)| w < 760.0)
    }

    fn computer_compact(&self) -> bool {
        self.window_size
            .map(|(w, _)| if self.narrow { w } else { (w - 220.0).max(0.0) })
            .is_some_and(|w| w < crate::ui::views::COMPUTER_GRID_MIN_WIDTH)
    }
}

fn chooser_footer_action_row(s: &ChooserSession, sel_mode: bool) -> View<Message> {
    let id = s.id;
    let height = meridian_toolkit::density_metrics().regular_button;
    let stacked = s.footer_stacked();
    let save_input = matches!(s.mode, Mode::Save).then(|| {
        overlay![
            entry(&s.save_name)
                .placeholder(tr!("file-name"))
                .on_input(move |t| Message::SaveNameInput(id, t))
                .on_submit(Message::Accept(id))
                .margin(Insets::x(12.0))
                .align(Align::Fill, Align::Center)
        ]
        .min_size(if stacked { 0.0 } else { 140.0 }, height)
        .radius(meridian_style::control_radius(height))
        .background(Paint::Foreground(0.08))
        .focus_within()
        .align(Align::Fill, Align::Center)
        .expand_width()
        .key("chooser-save-name")
    });
    let filter_picker = (!s.filters.is_empty()).then(|| {
        let names: Vec<String> = s.filters.iter().map(|f| f.label().to_owned()).collect();
        let picker = dropdown(&names, s.active_filter, move |idx| {
            Message::SelectFilter(id, idx)
        })
        .tooltip(tr!("filter"))
        .accessible_name(tr!("filter"));
        if stacked {
            picker
                .align(Align::Fill, Align::Center)
                .expand_width()
                .key("chooser-filter-picker")
        } else {
            picker
                .max_width(180.0)
                .align(Align::Start, Align::Center)
                .key("chooser-filter-picker")
        }
    });
    let exit_select = sel_mode.then(|| {
        button(tr!("done"))
            .flat()
            .on_press(Message::ExitSelectionMode(id))
            .align(Align::Start, Align::Center)
    });
    let can_accept = !matches!(
        s.location,
        Location::Computer | Location::Network | Location::RemoteHost(_) | Location::Remote(_)
    ) && match &s.mode {
        Mode::Open {
            directory: false, ..
        } => !s.selection.is_empty(),
        Mode::Open {
            directory: true, ..
        } => s.location.as_path().is_some() || !s.selection.is_empty(),
        Mode::Save => !s.save_name.trim().is_empty() && s.location.as_path().is_some(),
        Mode::SaveFiles(names) => s.location.as_path().is_some() && !names.is_empty(),
    };
    let cancel_btn = button(tr!("cancel"))
        .on_press(Message::Cancel(id))
        .align(Align::Start, Align::Center)
        .key("chooser-cancel");
    let accept_btn = button(s.accept_label.clone())
        .suggested()
        .enabled(can_accept)
        .on_press_maybe(can_accept.then_some(Message::Accept(id)))
        .align(Align::Start, Align::Center)
        .key("chooser-accept");
    if stacked && (save_input.is_some() || filter_picker.is_some()) {
        return column![
            ..save_input,
            ..filter_picker,
            row![
                ..exit_select,
                empty().expand_width(),
                cancel_btn,
                accept_btn
            ]
            .spacing(8.0)
            .align(Align::Fill, Align::Center),
        ]
        .spacing(8.0)
        .align(Align::Fill, Align::Center)
        .into();
    }
    row![
        ..exit_select,
        ..filter_picker,
        ..save_input,
        empty().expand_width(),
        cancel_btn,
        accept_btn,
    ]
    .spacing(8.0)
    .align(Align::Fill, Align::Center)
    .into()
}

fn chooser_footer(s: &ChooserSession, sel_mode: bool) -> View<Message> {
    let id = s.id;
    let choice_controls: Vec<View<Message>> = s
        .choices
        .iter()
        .map(|c| {
            let cid = c.id().to_owned();
            let cur = s.choice_values.get(&cid).cloned().unwrap_or_default();
            if c.pairs().is_empty() {
                let on = cur == "true";
                let next = if on { "false" } else { "true" }.to_owned();
                switch_row(c.label().to_owned(), on, Message::SetChoice(id, cid, next)).into()
            } else {
                let labels: Vec<String> =
                    c.pairs().iter().map(|(_, lbl)| (*lbl).to_owned()).collect();
                let keys: Vec<String> = c.pairs().iter().map(|(k, _)| (*k).to_owned()).collect();
                let idx = keys.iter().position(|k| k == &cur).unwrap_or(0);
                combo_row(c.label().to_owned(), &labels, idx, move |i| {
                    let v = keys.get(i).cloned().unwrap_or_default();
                    Message::SetChoice(id, cid.clone(), v)
                })
                .into()
            }
        })
        .collect();

    column![
        ..s.error
            .as_ref()
            .map(|e| label(e.clone()).font(Font::SMALL).color(paint::ERROR_TEXT)),
        ..(!choice_controls.is_empty()).then(|| column(choice_controls).spacing(4.0)),
        chooser_footer_action_row(s, sel_mode),
    ]
    .spacing(8.0)
    .margin(Insets {
        top: 12.0,
        right: 16.0,
        bottom: 12.0,
        left: 16.0,
    })
    .into()
}

fn chooser_files_key(id: u64, keystroke: &Keystroke) -> Option<Message> {
    if !keystroke.pressed || keystroke.modifiers != Modifiers::default() {
        return None;
    }
    match keystroke.keysym {
        Keysym::space if !keystroke.repeat => Some(Message::TogglePreview(id)),
        Keysym::Return | Keysym::KP_Enter => Some(Message::ActivateSelection(id)),
        Keysym::BackSpace => Some(Message::GoUp(id)),
        _ => None,
    }
}

/// The files of `paths` that are there already, which saving replaces; an error when one
/// of them is a folder, which cannot be saved over.
fn taken(paths: &[PathBuf]) -> Result<Vec<PathBuf>, ()> {
    let mut existing = Vec::new();
    for path in paths {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() || path.is_dir() => return Err(()),
            Ok(_) => existing.push(path.clone()),
            Err(_) => {}
        }
    }
    Ok(existing)
}

/// Asks whether saving is to replace `replacing`, files that are there already.
fn replace_dialog(s: &ChooserSession, replacing: &[PathBuf]) -> View<Message> {
    let id = s.id;
    let name = |path: &PathBuf| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let folder = replacing
        .first()
        .and_then(|path| path.parent())
        .map(|folder| folder.display().to_string())
        .unwrap_or_default();
    let (heading, body) = match replacing {
        [only] => (
            tr!("replace-file-name", name = name(only)),
            tr!("a-file-named-name-exists-in-folder", folder = folder),
        ),
        _ => (
            tr!("replace-count-files", count = replacing.len()),
            tr!("files-with-these-names-exist-in-folder", folder = folder),
        ),
    };
    alert(heading)
        .body(body)
        .answer(tr!("cancel"), Answer::Plain, Message::DismissReplace(id))
        .answer(
            tr!("replace"),
            Answer::Destructive,
            Message::ConfirmReplace(id),
        )
        .into()
}

/// Asks the name of a folder to make where `s` is, `name` typed so far.
fn new_folder_dialog(s: &ChooserSession, name: &str) -> View<Message> {
    let id = s.id;
    let dir = s.location.as_path();
    let (valid, note) = match crate::naming::validate(
        name.trim(),
        None,
        true,
        dir.and_then(crate::naming::name_max),
    ) {
        Verdict::Ok => (true, None),
        Verdict::Warning(warning) => (true, Some((warning, false))),
        Verdict::Error(error) => (false, (!error.is_empty()).then_some((error, true))),
    };
    let (valid, note) = if valid
        && dir.is_some_and(|dir| std::fs::symlink_metadata(dir.join(name.trim())).is_ok())
    {
        (false, Some((tr!("a-folder-with-this-name-already"), true)))
    } else {
        (valid, note)
    };
    let confirm = valid.then_some(Message::ConfirmNewFolder(id));
    let mut field = entry(name)
        .placeholder(tr!("folder-name"))
        .on_input(move |t| Message::NewFolderInput(id, t))
        .autofocus();
    if let Some(confirmed) = confirm.clone() {
        field = field.on_submit(confirmed);
    }
    let content = column![
        entry_row(tr!("name"), field),
        ..note.map(|(note, is_error)| {
            let lbl = label(note).font(Font::SMALL);
            if is_error {
                lbl.color(paint::ERROR_TEXT)
            } else {
                lbl.opacity(DIM)
            }
        }),
    ]
    .spacing(8.0)
    .margin(Insets {
        top: 0.0,
        right: 20.0,
        bottom: 16.0,
        left: 20.0,
    });
    form_dialog(tr!("new-folder"), content)
        .width(400.0)
        .cancel(tr!("cancel"), Message::DismissNewFolder(id))
        .confirm(tr!("create"), confirm)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_replaces_files_there_already_and_never_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (file, folder, new) = (
            dir.path().join("there.txt"),
            dir.path().join("folder"),
            dir.path().join("new.txt"),
        );
        std::fs::write(&file, b"kept").unwrap();
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(taken(std::slice::from_ref(&new)), Ok(Vec::new()));
        assert_eq!(taken(&[new.clone(), file.clone()]), Ok(vec![file]));
        assert_eq!(taken(&[new, folder.clone()]), Err(()));
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&folder, &link).unwrap();
        assert_eq!(taken(&[link]), Err(()), "a link to a folder");
    }

    #[test]
    fn a_filter_lets_through_files_by_a_pattern_of_their_name_or_a_kind_of_their_type() {
        let dir = tempfile::tempdir().unwrap();
        let entry = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            crate::file_utils::inspect_path(&path, false).unwrap()
        };
        let photo = entry("photo.PNG", b"\x89PNG\r\n\x1a\n");
        let notes = entry("notes.txt", b"hello");
        let song = entry("song.ogg", b"OggS");
        let pictures = FileFilter::new("Pictures").mimetype("image/*");
        assert!(filter_matches(&pictures, &photo));
        assert!(!filter_matches(&pictures, &notes));
        let suffix = FileFilter::new("Text").glob("*.[tT][xX][tT]");
        assert!(filter_matches(&suffix, &notes));
        assert!(!filter_matches(&suffix, &song));
        assert!(
            filter_matches(&FileFilter::new("All"), &song),
            "a filter of nothing"
        );
    }

    fn spawn_open_chooser(
        dir: &Path,
        expected: usize,
    ) -> (
        meridian_toolkit::testing::AppDriver<PortalApp>,
        u64,
        oneshot::Receiver<Result<SelectedFiles, ashpd::PortalError>>,
    ) {
        use ashpd::desktop::file_chooser::OpenFileOptions;

        let (reply_tx, reply_rx) = oneshot::channel();
        let req = Request {
            kind: Kind::Open(OpenFileOptions::default().set_multiple(true)),
            title: "Open".into(),
            parent: None,
            reply: reply_tx,
        };
        let mut driver = meridian_toolkit::testing::AppDriver::new(|sender| PortalApp {
            display: None,
            sender,
            next_id: 1,
            sessions: Vec::new(),
            devices: Rc::new(Vec::new()),
            thumbnails: crate::thumbnails::ThumbnailStore::default(),
            clock_24h: true,
            corner_scale: 1.0,
            _rx_task: None,
            _theme_watch: None,
            _vfs_watch: None,
            _device_watch: None,
            discovery_lease: None,
        });
        driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
        let id = driver.with(|app| app.sessions[0].id);
        driver.send(Message::Navigate(id, Location::Path(dir.to_path_buf())));
        driver.run_until("chooser entries loaded", |d| {
            d.with(|app| {
                app.sessions[0].location == Location::Path(dir.to_path_buf())
                    && app.sessions[0].entries.len() == expected
            })
        });
        (driver, id, reply_rx)
    }

    #[test]
    fn headless_chooser_supports_modifiers_step_band_zoom_preview_and_escape_chain() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(dir.path().join("alpha.txt"), "hello world").unwrap();
        std::fs::write(dir.path().join("beta.txt"), "second file").unwrap();

        let (mut driver, id, mut reply_rx) = spawn_open_chooser(dir.path(), 3);

        // Plain click selects one; Ctrl+click adds a second.
        driver.send(Message::ItemClick(id, 1, Modifiers::default()));
        driver.send(Message::ItemClick(
            id,
            2,
            Modifiers {
                control: true,
                ..Modifiers::default()
            },
        ));
        let chosen: Vec<usize> = driver.with(|app| app.sessions[0].selection.chosen().collect());
        assert_eq!(chosen, vec![1, 2]);

        // Space opens quick preview on the first chosen file; Escape dismisses preview first.
        driver.send(Message::TogglePreview(id));
        driver.run_until("chooser preview loaded", |d| {
            d.with(|app| app.sessions[0].preview.as_ref().is_some_and(|p| !p.loading))
        });
        driver.send(Message::EscapePressed(id));
        assert!(driver.with(|app| app.sessions[0].preview.is_none() && app.sessions.len() == 1));

        // Rubber-band and SelectAll select across visible items.
        driver.send(Message::BandSelect(
            id,
            BandPick {
                cells: vec![0, 1],
                keys: Modifiers::default(),
                ended: true,
            },
        ));
        let banded: Vec<usize> = driver.with(|app| app.sessions[0].selection.chosen().collect());
        assert_eq!(banded, vec![0, 1]);
        driver.send(Message::SelectAll(id));
        assert_eq!(driver.with(|app| app.sessions[0].selection.len()), 3);

        // Zoom + reset persist in both Grid and List views.
        driver.send(Message::Zoom(id, true));
        let zoomed_grid = driver.with(|app| app.sessions[0].grid_zoom);
        assert_eq!(zoomed_grid, crate::prefs::views().chooser_grid_zoom);
        driver.send(Message::ZoomReset(id));
        assert_eq!(driver.with(|app| app.sessions[0].grid_zoom), 96);

        driver.send(Message::ToggleView(id));
        driver.send(Message::Zoom(id, true));
        let zoomed_list = driver.with(|app| app.sessions[0].list_zoom);
        assert_eq!(zoomed_list, crate::prefs::views().chooser_list_zoom);
        driver.send(Message::ZoomReset(id));
        assert_eq!(driver.with(|app| app.sessions[0].list_zoom), 32);

        // Navigating clears any active preview and cursor.
        driver.send(Message::Step(id, 1, Modifiers::default()));
        driver.send(Message::TogglePreview(id));
        driver.send(Message::Navigate(id, Location::Path(sub)));
        assert!(
            driver.with(|app| {
                app.sessions[0].preview.is_none() && app.sessions[0].cursor.is_none()
            })
        );

        // Final Escape with no overlays cancels the session and delivers reply.
        driver.send(Message::EscapePressed(id));
        assert!(driver.with(|app| app.sessions.is_empty()));
        assert!(reply_rx.try_recv().unwrap().is_some());
    }

    #[test]
    fn touch_tap_opens_folders_and_long_press_enters_multi_selection_mode() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(dir.path().join("alpha.txt"), "one").unwrap();
        std::fs::write(dir.path().join("beta.txt"), "two").unwrap();

        let (mut driver, id, mut reply_rx) = spawn_open_chooser(dir.path(), 3);

        // Long press enters touch selection mode with that file chosen; further taps toggle.
        driver.send(Message::EnterSelectionMode(id, 1));
        driver.send(Message::ItemClick(id, 2, Modifiers::default()));
        assert!(driver.with(|app| {
            let s = &app.sessions[0];
            s.selection_mode && s.selection.chosen().collect::<Vec<_>>() == [1, 2]
        }));

        // Escape exits selection mode before cancelling the chooser.
        driver.send(Message::EscapePressed(id));
        assert!(driver.with(|app| {
            let s = &app.sessions[0];
            !s.selection_mode && s.selection.is_empty() && app.sessions.len() == 1
        }));

        // Pinch zoom steps the active view's icon size.
        driver.send(Message::ZoomReset(id));
        let zoom_of = |app: &PortalApp| {
            let s = &app.sessions[0];
            if s.view_mode == ViewMode::Grid {
                s.grid_zoom
            } else {
                s.list_zoom
            }
        };
        let before_zoom = driver.with(zoom_of);
        driver.send(Message::ZoomSteps(id, 1));
        assert!(driver.with(zoom_of) > before_zoom);
        driver.send(Message::ZoomReset(id));

        // Single tap selects a folder; double tap opens it.
        driver.send(Message::ItemClick(id, 0, Modifiers::default()));
        assert_eq!(
            driver.with(|app| app.sessions[0].location.clone()),
            Location::Path(dir.path().to_path_buf())
        );
        driver.send(Message::ItemClick(id, 0, Modifiers::default()));
        assert_eq!(
            driver.with(|app| app.sessions[0].location.clone()),
            Location::Path(sub)
        );
        assert!(reply_rx.try_recv().unwrap().is_none());

        // Single tap selects a file; double tap accepts it and finishes the open chooser.
        driver.send(Message::Navigate(
            id,
            Location::Path(dir.path().to_path_buf()),
        ));
        driver.run_until("chooser back in dir", |d| {
            d.with(|app| {
                app.sessions[0].location == Location::Path(dir.path().to_path_buf())
                    && app.sessions[0].entries.len() == 3
            })
        });
        driver.send(Message::ItemClick(id, 1, Modifiers::default()));
        assert_eq!(driver.with(|app| app.sessions.len()), 1);
        driver.send(Message::ItemClick(id, 1, Modifiers::default()));
        assert!(driver.with(|app| app.sessions.is_empty()));
        assert!(reply_rx.try_recv().unwrap().is_some());
    }

    #[test]
    fn dropping_reply_receiver_cancels_and_closes_chooser_session() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("alpha.txt"), "hello").unwrap();
        let (mut driver, _id, reply_rx) = spawn_open_chooser(dir.path(), 1);
        assert_eq!(driver.with(|app| app.sessions.len()), 1);

        drop(reply_rx);
        driver.run_until("session closed on reply cancellation", |d| {
            d.with(|app| app.sessions.is_empty())
        });
    }

    #[test]
    fn switching_filters_clears_stale_selection_and_updates_visible_entries() {
        use ashpd::desktop::file_chooser::OpenFileOptions;

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("alpha.txt"), "hello").unwrap();
        std::fs::write(dir.path().join("photo.png"), b"\x89PNG\r\n\x1a\n").unwrap();

        let (reply_tx, mut reply_rx) = oneshot::channel();
        let all = FileFilter::new("All").glob("*");
        let png = FileFilter::new("PNG").glob("*.png");
        let req = Request {
            kind: Kind::Open(
                OpenFileOptions::default()
                    .set_current_folder(crate::portal::file_path(dir.path()))
                    .set_filters([all, png]),
            ),
            title: "Open".into(),
            parent: None,
            reply: reply_tx,
        };
        let mut driver =
            meridian_toolkit::testing::AppDriver::new(|sender| PortalApp::headless(sender, None));
        driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
        let id = driver.with(|app| app.session_ids()[0]);
        driver.run_until("chooser entries loaded", |d| {
            d.with(|app| {
                app.session_snapshot(id)
                    .is_some_and(|s| s.raw_entry_count == 2)
            })
        });

        driver.send(Message::ItemClick(id, 0, Modifiers::default()));
        assert_eq!(
            driver.with(|app| app.session_snapshot(id).unwrap().selected),
            vec![0]
        );

        driver.send(Message::SelectFilter(id, 1));
        let snap = driver.with(|app| app.session_snapshot(id).unwrap());
        assert_eq!(snap.active_filter, 1);
        assert_eq!(snap.selected, Vec::<usize>::new());
        assert_eq!(snap.visible_entries.len(), 1);
        assert_eq!(snap.visible_entries[0].name, "photo.png");

        driver.send(Message::ItemClick(id, 0, Modifiers::default()));
        driver.send(Message::Accept(id));
        let selected = reply_rx.try_recv().unwrap().unwrap().unwrap();
        assert_eq!(selected.uris().len(), 1);
        assert!(selected.uris()[0].as_str().ends_with("/photo.png"));
        assert!(format!("{selected:?}").contains("PNG"));
    }

    #[test]
    fn save_and_save_files_reject_traversal_and_nul_names() {
        use ashpd::desktop::file_chooser::{SaveFileOptions, SaveFilesOptions};

        let dir = tempfile::tempdir().unwrap();
        let (reply_tx, mut reply_rx) = oneshot::channel();
        let req = Request {
            kind: Kind::Save(
                SaveFileOptions::default()
                    .set_current_folder(crate::portal::file_path(dir.path()))
                    .set_current_name("../evil.txt")
                    .set_accept_label("_"),
            ),
            title: String::new(),
            parent: None,
            reply: reply_tx,
        };
        let mut driver =
            meridian_toolkit::testing::AppDriver::new(|sender| PortalApp::headless(sender, None));
        driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
        let id = driver.with(|app| app.session_ids()[0]);
        assert_eq!(
            driver.with(|app| app.session_snapshot(id).unwrap().save_name),
            ""
        );
        assert_eq!(
            driver.with(|app| app.sessions[0].accept_label.clone()),
            tr!("save")
        );

        driver.send(Message::SaveNameInput(id, "bad\0name.txt".into()));
        driver.send(Message::Accept(id));
        assert!(driver.with(|app| app.session_snapshot(id).unwrap().error.is_some()));
        assert!(reply_rx.try_recv().unwrap().is_none());

        driver.send(Message::Cancel(id));

        let (reply_tx, mut reply_rx) = oneshot::channel();
        let req = Request {
            kind: Kind::SaveFiles(
                SaveFilesOptions::default()
                    .set_current_folder(crate::portal::file_path(dir.path()))
                    .set_files(
                        ["../escape.txt", "sub/nested.txt", "good.txt"]
                            .into_iter()
                            .map(|p| crate::portal::file_path(Path::new(p))),
                    ),
            ),
            title: "Save Files".into(),
            parent: None,
            reply: reply_tx,
        };
        driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
        let id = driver.with(|app| app.session_ids()[0]);
        driver.send(Message::Accept(id));
        let selected = reply_rx.try_recv().unwrap().unwrap().unwrap();
        assert_eq!(selected.uris().len(), 1);
        assert!(selected.uris()[0].as_str().ends_with("/good.txt"));
    }

    #[test]
    fn portal_choices_normalize_empty_initial_selections() {
        use ashpd::desktop::file_chooser::OpenFileOptions;

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("doc.txt"), "hi").unwrap();
        let (reply_tx, mut reply_rx) = oneshot::channel();
        let opts = OpenFileOptions::default()
            .set_current_folder(crate::portal::file_path(dir.path()))
            .set_choices([
                Choice::boolean("readonly", "Read only", false),
                Choice::new("encoding", "Encoding", "")
                    .insert("utf8", "UTF-8")
                    .insert("latin1", "Latin-1"),
            ]);
        let req = Request {
            kind: Kind::Open(opts),
            title: "Open".into(),
            parent: None,
            reply: reply_tx,
        };
        let mut driver =
            meridian_toolkit::testing::AppDriver::new(|sender| PortalApp::headless(sender, None));
        driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
        let id = driver.with(|app| app.session_ids()[0]);
        driver.run_until("chooser loaded", |d| {
            d.with(|app| {
                app.session_snapshot(id)
                    .is_some_and(|s| s.raw_entry_count == 1)
            })
        });
        driver.send(Message::ItemClick(id, 0, Modifiers::default()));
        driver.send(Message::Accept(id));
        let selected = reply_rx.try_recv().unwrap().unwrap().unwrap();
        let choices: HashMap<&str, &str> = selected
            .choices()
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(choices.get("readonly"), Some(&"false"));
        assert_eq!(choices.get("encoding"), Some(&"utf8"));
    }

    #[test]
    fn mnemonic_unescape_preserves_doubled_underscores() {
        assert_eq!(unescape_mnemonic("_Save"), "Save");
        assert_eq!(unescape_mnemonic("Save _As"), "Save As");
        assert_eq!(unescape_mnemonic("my__file"), "my_file");
        assert_eq!(unescape_mnemonic("_"), "");
    }

    #[test]
    fn encrypted_unmounted_drive_opens_unlock_dialog_and_escape_dismisses_it() {
        use ashpd::desktop::file_chooser::OpenFileOptions;

        let dir = tempfile::tempdir().unwrap();
        let (reply_tx, mut reply_rx) = oneshot::channel();
        let req = Request {
            kind: Kind::Open(
                OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
            ),
            title: "Open".into(),
            parent: None,
            reply: reply_tx,
        };
        let mut driver =
            meridian_toolkit::testing::AppDriver::new(|sender| PortalApp::headless(sender, None));
        driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
        let id = driver.with(|app| app.session_ids()[0]);

        let locked = DiskDevice {
            id: "luks-1".into(),
            object_path: Some("/org/freedesktop/UDisks2/block_devices/sda1".into()),
            drive_path: None,
            encrypted_path: Some("/org/freedesktop/UDisks2/block_devices/sda1".into()),
            name: "Encrypted Backup".into(),
            mount_point: None,
            device_path: Some("/dev/sda1".into()),
            fs_type: "crypto_LUKS".into(),
            icon_name: "drive-harddisk-symbolic".into(),
            group: crate::disks::DeviceGroup::Removable,
            is_system: false,
            is_mounted: false,
            is_encrypted: true,
            can_eject: false,
            ejectable: false,
            can_power_off: false,
            has_active_siblings: false,
            protocol_tag: None,
            free_bytes: None,
            total_bytes: None,
            vfs_mount_id: None,
            remote_uri: None,
            is_saved_server: false,
            subtitle: None,
        };
        driver.send(Message::ActivateDevice(id, Box::new(locked)));
        assert!(
            driver.shows(&tr!("unlock-drive")),
            "clicking a locked encrypted drive must open the unlock dialog"
        );

        driver.send(Message::EscapePressed(id));
        assert!(
            !driver.shows(&tr!("unlock-drive")),
            "Escape must dismiss the unlock dialog"
        );
        assert!(
            reply_rx.try_recv().unwrap().is_none(),
            "dismissing the unlock dialog must keep the chooser open"
        );

        driver.send(Message::DeviceMounted(id, Err("wrong passphrase".into())));
        assert_eq!(
            driver.with(|app| app.sessions[0].error.clone()),
            Some("wrong passphrase".to_owned())
        );
    }

    #[test]
    fn toggle_hidden_refreshes_active_search_results() {
        use ashpd::desktop::file_chooser::OpenFileOptions;

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("public_report.txt"), "pub").unwrap();
        std::fs::write(dir.path().join(".hidden_report.txt"), "sec").unwrap();

        let (reply_tx, _reply_rx) = oneshot::channel();
        let req = Request {
            kind: Kind::Open(
                OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
            ),
            title: "Open".into(),
            parent: None,
            reply: reply_tx,
        };
        let mut driver =
            meridian_toolkit::testing::AppDriver::new(|sender| PortalApp::headless(sender, None));
        driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
        let id = driver.with(|app| app.session_ids()[0]);
        driver.run_until("chooser loaded", |d| {
            d.with(|app| {
                app.session_snapshot(id)
                    .is_some_and(|s| s.raw_entry_count > 0)
            })
        });

        if driver.with(|app| app.sessions[0].show_hidden) {
            driver.send(Message::ToggleHidden(id));
        }
        driver.send(Message::ToggleSearch(id));
        driver.send(Message::SearchInput(id, "report".into()));
        driver.run_until("initial search finished", |d| {
            d.with(|app| !app.sessions[0].searching && app.sessions[0].search_results.is_some())
        });
        assert_eq!(
            driver.with(|app| {
                app.session_snapshot(id)
                    .unwrap()
                    .visible_entries
                    .into_iter()
                    .map(|e| e.name)
                    .collect::<Vec<_>>()
            }),
            vec!["public_report.txt"]
        );

        driver.send(Message::ToggleHidden(id));
        driver.run_until("hidden search result appeared", |d| {
            d.with(|app| {
                let names: Vec<String> = app
                    .session_snapshot(id)
                    .unwrap()
                    .visible_entries
                    .into_iter()
                    .map(|e| e.name)
                    .collect();
                names.iter().any(|n| n == ".hidden_report.txt")
                    && names.iter().any(|n| n == "public_report.txt")
            })
        });
    }

    #[test]
    fn streaming_search_resort_preserves_selected_path() {
        use ashpd::desktop::file_chooser::OpenFileOptions;

        let dir = tempfile::tempdir().unwrap();
        let zeta = dir.path().join("zeta.txt");
        let alpha = dir.path().join("alpha.txt");
        std::fs::write(&zeta, "z").unwrap();
        std::fs::write(&alpha, "a").unwrap();

        let (reply_tx, _reply_rx) = oneshot::channel();
        let req = Request {
            kind: Kind::Open(
                OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
            ),
            title: "Open".into(),
            parent: None,
            reply: reply_tx,
        };
        let mut driver =
            meridian_toolkit::testing::AppDriver::new(|sender| PortalApp::headless(sender, None));
        driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
        let id = driver.with(|app| app.session_ids()[0]);
        driver.send(Message::ToggleSearch(id));
        driver.send(Message::SearchInput(id, "txt".into()));
        let generation = driver.with(|app| app.sessions[0].search_gen);

        let zeta_entry = crate::file_utils::inspect_path(&zeta, false).unwrap();
        let alpha_entry = crate::file_utils::inspect_path(&alpha, false).unwrap();
        driver.send(Message::SearchLoaded(
            id,
            generation,
            vec![zeta_entry],
            false,
        ));
        driver.send(Message::ItemClick(id, 0, Modifiers::default()));
        driver.send(Message::SearchLoaded(
            id,
            generation,
            vec![alpha_entry],
            true,
        ));

        let selected_paths: Vec<PathBuf> = driver.with(|app| {
            let s = &app.sessions[0];
            let visible = s.visible_entries();
            s.selection
                .chosen()
                .filter_map(|idx| visible.get(idx).map(|e| e.path.clone()))
                .collect()
        });
        assert_eq!(
            selected_paths,
            vec![zeta],
            "later search batch sorting ahead must keep the selected path intact"
        );
    }

    #[test]
    fn save_chooser_footer_keeps_controls_at_regular_height_with_filters() {
        use ashpd::desktop::file_chooser::SaveFileOptions;
        use meridian_toolkit::surface::{Component, Surface};

        struct FooterProbe {
            session: ChooserSession,
            action_height: Option<f32>,
        }

        impl Component for FooterProbe {
            type Message = Message;

            fn update(&mut self, message: Self::Message) {
                if let Message::WindowChanged { height, .. } = message {
                    self.action_height = Some(height);
                }
            }

            fn view(&self, _: &Context) -> Vec<Surface<Self::Message>> {
                let bar = chooser_footer_action_row(&self.session, false).on_sized(|w, h| {
                    Message::WindowChanged {
                        id: 0,
                        width: w,
                        height: h,
                    }
                });
                vec![meridian_toolkit::surface::window(
                    "footer-probe",
                    WindowOptions::new(),
                    meridian_toolkit::column![bar, empty().expand()].expand(),
                )]
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let (reply_tx, _reply_rx) = oneshot::channel();
        let req = Request {
            kind: Kind::Save(
                SaveFileOptions::default()
                    .set_current_folder(crate::portal::file_path(dir.path()))
                    .set_current_name("document.html")
                    .set_filters([FileFilter::new("Webpage").glob("*.html")]),
            ),
            title: "Save".into(),
            parent: None,
            reply: reply_tx,
        };
        let session = build_session(1, req);
        let driver = meridian_toolkit::testing::Driver::with_size(900.0, 120.0, |_| FooterProbe {
            session,
            action_height: None,
        });
        let height = driver
            .with(|p| p.action_height)
            .expect("footer action row measured");
        assert!(
            height <= 36.0,
            "chooser footer controls must stay at regular 34 px height (got {height} px)"
        );
    }

    struct DensityChooserApp {
        density: meridian_toolkit::Density,
        inner: PortalApp,
    }

    impl meridian_toolkit::App for DensityChooserApp {
        type Message = Message;

        fn choices(&self, session: meridian_style::Choices) -> meridian_style::Choices {
            meridian_style::Choices {
                density: self.density,
                ..session
            }
        }

        fn update(&mut self, message: Message) {
            self.inner.update(message);
        }

        fn body(&self, cx: &Context) -> Body<Message> {
            self.inner.body(cx)
        }

        fn windows(&self) -> Vec<meridian_toolkit::ExtraWindow<Message>> {
            self.inner.windows()
        }
    }

    fn chooser_driver(
        density: meridian_toolkit::Density,
        kind: Kind,
        configure: impl FnOnce(&mut ChooserSession),
    ) -> meridian_toolkit::testing::AppDriver<DensityChooserApp> {
        let (reply_tx, _reply_rx) = oneshot::channel();
        let req = Request {
            kind,
            title: "Chooser".into(),
            parent: None,
            reply: reply_tx,
        };
        let mut session = build_session(1, req);
        configure(&mut session);
        session.refresh_visible();
        meridian_toolkit::testing::AppDriver::with_size(900.0, 600.0, |sender| {
            let mut inner = PortalApp::headless(sender, None);
            inner.sessions.push(session);
            DensityChooserApp { density, inner }
        })
    }

    fn density_chooser_driver(
        density: meridian_toolkit::Density,
        dir: &Path,
        kind: Kind,
    ) -> meridian_toolkit::testing::AppDriver<DensityChooserApp> {
        chooser_driver(density, kind, |session| {
            session.search_open = true;
            session.view_mode = ViewMode::List;
            session.list_zoom = 20;
            let entry = crate::file_utils::inspect_path(&dir.join("alpha.txt"), false)
                .expect("inspect alpha");
            session.entries = Rc::new(vec![entry]);
            session
                .selection_mut()
                .press(0, meridian_toolkit::Modifiers::default());
        })
    }

    #[test]
    fn chooser_search_pill_and_rows_follow_density_tiers() {
        use ashpd::desktop::file_chooser::{OpenFileOptions, SaveFileOptions};

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("alpha.txt"), b"hello").unwrap();

        for density in meridian_toolkit::Density::ALL {
            let metrics = density.metrics();
            let open_driver = density_chooser_driver(
                density,
                dir.path(),
                Kind::Open(
                    OpenFileOptions::default()
                        .set_current_folder(crate::portal::file_path(dir.path())),
                ),
            );
            let search_rect = open_driver
                .drawn_background_of_key(("search-bar", 1_u64))
                .expect("chooser search bar drawn");
            assert!((search_rect.rect.height - metrics.capsule_height).abs() < 0.5);
            let expected_row = (20.0 + 2.0 * metrics.row_ends).max(metrics.table_row);
            assert!(
                open_driver
                    .drawn_backgrounds()
                    .into_iter()
                    .any(|r| (r.rect.height - expected_row).abs() < 0.5 && r.rect.width > 300.0),
                "{density:?}: expected chooser list row height {expected_row}"
            );

            let save_driver = density_chooser_driver(
                density,
                dir.path(),
                Kind::Save(
                    SaveFileOptions::default()
                        .set_current_folder(crate::portal::file_path(dir.path()))
                        .set_current_name("draft.txt"),
                ),
            );
            let save_rect = save_driver
                .drawn_background_of_key("chooser-save-name")
                .expect("chooser save filename input drawn");
            assert!(
                (save_rect.rect.height - metrics.regular_button).abs() < 0.5,
                "{density:?}: save input height {} != regular_button {}",
                save_rect.rect.height,
                metrics.regular_button
            );
        }
    }

    fn chooser_toggle_driver(
        dir: &Path,
        search_open: bool,
        editing: bool,
    ) -> meridian_toolkit::testing::AppDriver<DensityChooserApp> {
        use ashpd::desktop::file_chooser::OpenFileOptions;

        chooser_driver(
            meridian_toolkit::Density::Default,
            Kind::Open(
                OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir)),
            ),
            |session| {
                session.search_open = search_open;
                session.location_input = editing.then(|| dir.display().to_string());
            },
        )
    }

    #[test]
    fn chooser_toggle_buttons_report_active_state() {
        use meridian_toolkit::CheckState;

        let dir = tempfile::tempdir().unwrap();

        let browse = chooser_toggle_driver(dir.path(), false, false);
        assert_eq!(
            browse.check_state(&tr!("edit-location")),
            Some(CheckState::Unchecked)
        );
        assert_eq!(
            browse.check_state(&tr!("search")),
            Some(CheckState::Unchecked)
        );

        let editing = chooser_toggle_driver(dir.path(), false, true);
        assert_eq!(
            editing.check_state(&tr!("edit-location")),
            Some(CheckState::Checked)
        );
        assert_eq!(
            editing.check_state(&tr!("search")),
            Some(CheckState::Unchecked)
        );

        let searching = chooser_toggle_driver(dir.path(), true, false);
        assert_eq!(
            searching.check_state(&tr!("search")),
            Some(CheckState::Checked)
        );
    }

    #[test]
    fn chooser_modified_column_follows_session_clock_format() {
        use ashpd::desktop::file_chooser::OpenFileOptions;
        use jiff::tz::TimeZone;

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("report.txt");
        std::fs::write(&file, "hello").unwrap();

        let tz = TimeZone::system();
        let today = jiff::Timestamp::now().to_zoned_datetime(tz.clone()).date();
        let afternoon = tz
            .to_ambiguous_zoned_datetime(today.at(14, 35, 0, 0))
            .compatible()
            .unwrap()
            .timestamp();
        let mut entry = crate::file_utils::inspect_path(&file, false).unwrap();
        entry.modified = Some(afternoon);

        let mut driver = chooser_driver(
            meridian_toolkit::Density::Default,
            Kind::Open(
                OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
            ),
            |session| {
                session.view_mode = ViewMode::List;
                session.entries = Rc::new(vec![entry]);
            },
        );
        assert!(driver.shows(&crate::prefs::date(&afternoon, true)));

        driver.set_clock_24h(false);
        assert!(driver.shows(&crate::prefs::date(&afternoon, false)));
        assert!(!driver.shows(&crate::prefs::date(&afternoon, true)));

        driver.set_clock_24h(true);
        assert!(driver.shows(&crate::prefs::date(&afternoon, true)));
    }

    #[test]
    fn chooser_search_cancels_on_query_change_escape_and_session_close() {
        use ashpd::desktop::file_chooser::OpenFileOptions;
        use std::sync::atomic::Ordering;

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("alpha.txt"), b"a").unwrap();

        let (reply_tx, _reply_rx) = oneshot::channel();
        let req = Request {
            kind: Kind::Open(
                OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
            ),
            title: "Open".into(),
            parent: None,
            reply: reply_tx,
        };
        let mut driver =
            meridian_toolkit::testing::AppDriver::new(|sender| PortalApp::headless(sender, None));
        driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
        let id = driver.with(|app| app.session_ids()[0]);

        driver.send(Message::ToggleSearch(id));
        driver.send(Message::SearchInput(id, "alp".into()));
        let flag1 = driver.with(|app| app.sessions[0].search_cancel.flag());
        assert!(!flag1.load(Ordering::Relaxed));

        driver.send(Message::SearchInput(id, "alpha".into()));
        assert!(flag1.load(Ordering::Relaxed));
        let flag2 = driver.with(|app| app.sessions[0].search_cancel.flag());
        assert!(!flag2.load(Ordering::Relaxed));

        driver.send(Message::EscapePressed(id));
        assert!(flag2.load(Ordering::Relaxed));

        driver.send(Message::ToggleSearch(id));
        driver.send(Message::SearchInput(id, "alpha".into()));
        let flag3 = driver.with(|app| app.sessions[0].search_cancel.flag());
        assert!(!flag3.load(Ordering::Relaxed));
        driver.send(Message::Cancel(id));
        assert!(flag3.load(Ordering::Relaxed));
    }

    fn probe_sidebar_y(bare: bool) -> f32 {
        use ashpd::desktop::file_chooser::OpenFileOptions;
        use meridian_toolkit::Placed;
        use std::cell::Cell;

        struct SidebarProbe {
            bare: bool,
            placed: Rc<Cell<Option<Placed>>>,
        }

        impl meridian_toolkit::App for SidebarProbe {
            type Message = Message;

            fn update(&mut self, _message: Message) {}

            fn body(&self, _: &Context) -> Body<Message> {
                let (reply_tx, _reply_rx) = oneshot::channel();
                let req = Request {
                    kind: Kind::Open(OpenFileOptions::default()),
                    title: "Open".into(),
                    parent: None,
                    reply: reply_tx,
                };
                let session = build_session(1, req);
                let placed = Rc::clone(&self.placed);
                let side: View<Message> = if self.bare {
                    sidebar(vec![(
                        sidebar_title(tr!("places")),
                        vec![sidebar_item(
                            "user-home-symbolic",
                            tr!("home"),
                            true,
                            Message::Navigate(1, Location::Path(meridian_dirs::home())),
                        )],
                    )])
                    .expand()
                    .into()
                } else {
                    chooser_sidebar(&session, &Rc::new(Vec::new()))
                };
                Body::sidebar(
                    side.on_placed(move |at| {
                        placed.set(Some(at));
                        Message::Redraw
                    }),
                    Page::new(empty()),
                )
            }
        }

        let placed = Rc::new(Cell::new(None));
        let slot = Rc::clone(&placed);
        let _driver = meridian_toolkit::testing::AppDriver::with_size(900.0, 300.0, move |_| {
            SidebarProbe { bare, placed: slot }
        });
        placed.get().expect("sidebar placed").y
    }

    #[test]
    fn chooser_sidebar_matches_bare_scroll_alignment_and_respects_hidden_places() {
        use ashpd::desktop::file_chooser::OpenFileOptions;

        let bare_y = probe_sidebar_y(true);
        let chooser_y = probe_sidebar_y(false);
        assert!(
            (chooser_y - bare_y).abs() < 0.5,
            "chooser sidebar y={chooser_y} must match bare sidebar Scroll y={bare_y}"
        );

        let (reply_tx, _reply_rx) = oneshot::channel();
        let req = Request {
            kind: Kind::Open(OpenFileOptions::default()),
            title: "Open".into(),
            parent: None,
            reply: reply_tx,
        };
        let session = build_session(1, req);
        let home_uri = Location::Path(meridian_dirs::home()).to_uri();
        let (all_places, _) = chooser_sidebar_places(session.id, &session.location, &|_| false);
        let (without_home, _) =
            chooser_sidebar_places(session.id, &session.location, &|key| key == home_uri);
        assert_eq!(without_home.len() + 1, all_places.len());
        let (hidden_section, _) = chooser_sidebar_places(session.id, &session.location, &|key| {
            key == "section:places"
        });
        assert!(hidden_section.is_empty());

        let removable = DiskDevice {
            id: "usb-1".into(),
            object_path: None,
            drive_path: None,
            encrypted_path: None,
            name: "Thumb".into(),
            mount_point: Some(PathBuf::from("/media/thumb")),
            device_path: Some("/dev/sdb1".into()),
            fs_type: "vfat".into(),
            icon_name: "drive-removable-media-symbolic".into(),
            group: crate::disks::DeviceGroup::Removable,
            is_system: false,
            is_mounted: true,
            is_encrypted: false,
            can_eject: true,
            ejectable: true,
            can_power_off: false,
            has_active_siblings: false,
            protocol_tag: None,
            free_bytes: Some(500),
            total_bytes: Some(1_000),
            vfs_mount_id: None,
            remote_uri: None,
            is_saved_server: false,
            subtitle: None,
        };
        assert_eq!(
            chooser_sidebar_devices(
                session.id,
                &session.location,
                std::slice::from_ref(&removable),
                &|_| false
            )
            .len(),
            1
        );
        assert!(
            chooser_sidebar_devices(
                session.id,
                &session.location,
                std::slice::from_ref(&removable),
                &|k| k == "usb-1"
            )
            .is_empty()
        );
        assert!(
            chooser_sidebar_devices(session.id, &session.location, &[removable], &|k| k
                == "section:devices")
            .is_empty()
        );
    }

    #[test]
    fn chooser_under_toolbar_clears_title_grid_and_list() {
        use ashpd::desktop::file_chooser::OpenFileOptions;

        let dir = tempfile::tempdir().unwrap();
        let entries: Vec<FileEntry> = (0..24)
            .map(|i| {
                let p = dir.path().join(format!("item_{i:02}.txt"));
                std::fs::write(&p, "x").unwrap();
                crate::file_utils::inspect_path(&p, false).unwrap()
            })
            .collect();
        let first_path = entries[0].path.clone();
        let entries = Rc::new(entries);

        let titled = chooser_driver(
            meridian_toolkit::Density::Default,
            Kind::Open(
                OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
            ),
            |session| {
                session.view_mode = ViewMode::Grid;
                session.grid_zoom = 64;
                session.entries = Rc::clone(&entries);
                session.selection_mut().press(0, Modifiers::default());
            },
        );
        let toolbar_h = meridian_toolkit::toolbar_height(titled.with(|app| app.inner.corner_scale));
        let path_bar = titled
            .drawn_background_of_key("path-bar")
            .expect("chooser path-bar drawn")
            .rect;
        assert!(path_bar.y + path_bar.height <= toolbar_h + 0.5);
        let titled_tile = titled
            .drawn_background_of_key(&first_path)
            .expect("titled chooser tile drawn")
            .rect;
        assert!(
            titled_tile.y > toolbar_h + 16.0,
            "titled chooser tile y={} must clear toolbar ({toolbar_h}) and title",
            titled_tile.y
        );

        let mut untitled = chooser_driver(
            meridian_toolkit::Density::Default,
            Kind::Open(
                OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
            ),
            |session| {
                session.title.clear();
                session.view_mode = ViewMode::Grid;
                session.grid_zoom = 64;
                session.entries = Rc::clone(&entries);
                session.selection_mut().press(0, Modifiers::default());
            },
        );
        let spacing = crate::ui::views::grid_spacing();
        let at_top = untitled
            .drawn_background_of_key(&first_path)
            .expect("untitled chooser tile drawn")
            .rect;
        assert!(
            (at_top.y - (toolbar_h + spacing)).abs() < 1.5,
            "untitled grid tile y={} must start at toolbar_h ({toolbar_h}) + spacing ({spacing})",
            at_top.y
        );
        untitled.scroll_in("item_00.txt", 96.0);
        let scrolled = untitled
            .drawn_background_of_key(&first_path)
            .expect("scrolled tile remains rendered under toolbar")
            .rect;
        assert!(
            scrolled.y < toolbar_h,
            "grid tile y={} must scroll underneath the floating toolbar ({toolbar_h})",
            scrolled.y
        );

        let header_h = meridian_toolkit::density_metrics().table_row;
        let list_driver = chooser_driver(
            meridian_toolkit::Density::Default,
            Kind::Open(
                OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
            ),
            |session| {
                session.title.clear();
                session.view_mode = ViewMode::List;
                session.list_zoom = 20;
                session.entries = entries;
                session.selection_mut().press(0, Modifiers::default());
            },
        );
        let row_h = crate::ui::views::list_row_height(20.0);
        let selected_row = list_driver
            .drawn_backgrounds()
            .into_iter()
            .find(|r| (r.rect.height - row_h).abs() < 0.5 && r.rect.width > 300.0)
            .expect("selected chooser list row drawn")
            .rect;
        assert!(
            selected_row.y >= toolbar_h + header_h - 0.5
                && selected_row.y < 2.0 * toolbar_h + header_h,
            "untitled list row y={} must clear toolbar ({toolbar_h}) + header ({header_h}) once",
            selected_row.y
        );
    }

    #[test]
    fn chooser_search_back_and_narrow_toolbar_match_main_window() {
        use ashpd::desktop::file_chooser::OpenFileOptions;

        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("note.txt"), b"hi").unwrap();

        let mut driver = chooser_driver(
            meridian_toolkit::Density::Default,
            Kind::Open(
                OpenFileOptions::default().set_current_folder(crate::portal::file_path(&sub)),
            ),
            |session| {
                session.history = vec![
                    Location::Path(dir.path().to_path_buf()),
                    Location::Path(sub.clone()),
                ];
                session.history_pos = 1;
                session.search_open = true;
                session.search_text = "note".into();
            },
        );
        // Back closes search first instead of stepping directory history.
        driver.send(Message::GoBack(1));
        assert!(!driver.with(|app| app.inner.sessions[0].search_open));
        assert_eq!(
            driver.with(|app| app.inner.sessions[0].location.clone()),
            Location::Path(sub.clone())
        );

        // Narrow mode hides Forward/Up/View buttons from toolbar and keeps view switch via SetViewMode.
        driver.send(Message::WindowChanged {
            id: 1,
            width: 420.0,
            height: 700.0,
        });
        assert!(driver.with(|app| app.inner.sessions[0].narrow));
        assert!(!driver.shows(&tr!("forward")));
        assert!(!driver.shows(&tr!("parent-folder")));

        driver.send(Message::SetViewMode(1, ViewMode::List));
        assert_eq!(
            driver.with(|app| app.inner.sessions[0].view_mode),
            ViewMode::List
        );
        driver.send(Message::SetViewMode(1, ViewMode::Grid));
        assert_eq!(
            driver.with(|app| app.inner.sessions[0].view_mode),
            ViewMode::Grid
        );
    }

    #[test]
    fn save_chooser_footer_fits_within_narrow_widths_with_filters() {
        use ashpd::desktop::file_chooser::SaveFileOptions;

        let dir = tempfile::tempdir().unwrap();
        let (reply_tx, _reply_rx) = oneshot::channel();
        let req = Request {
            kind: Kind::Save(
                SaveFileOptions::default()
                    .set_current_folder(crate::portal::file_path(dir.path()))
                    .set_current_name("document.html")
                    .set_filters([
                        FileFilter::new("All Supported Webpage Documents").glob("*.html"),
                        FileFilter::new("All Files").glob("*"),
                    ]),
            ),
            title: "Save".into(),
            parent: None,
            reply: reply_tx,
        };
        let session = build_session(1, req);
        let mut driver = meridian_toolkit::testing::AppDriver::new(|sender| {
            let mut inner = PortalApp::headless(sender, None);
            inner.sessions.push(session);
            DensityChooserApp {
                density: meridian_toolkit::Density::Default,
                inner,
            }
        });
        for width in [420.0_f32, 520.0_f32, 700.0_f32, 900.0_f32] {
            driver.resize(width, 600.0);
            driver.run_until("chooser footer resized", |d| {
                d.with(|app| app.inner.sessions[0].window_size == Some((width, 600.0)))
            });
            let save = driver
                .drawn_background_of_key("chooser-save-name")
                .unwrap_or_else(|| panic!("chooser-save-name must be drawn at width {width}"))
                .rect;
            let filter = driver
                .drawn_background_of_key("chooser-filter-picker")
                .unwrap_or_else(|| panic!("chooser-filter-picker must be drawn at width {width}"))
                .rect;
            let cancel = driver
                .drawn_background_of_key("chooser-cancel")
                .unwrap_or_else(|| panic!("chooser-cancel must be drawn at width {width}"))
                .rect;
            let accept = driver
                .drawn_background_of_key("chooser-accept")
                .unwrap_or_else(|| panic!("chooser-accept must be drawn at width {width}"))
                .rect;
            for (name, rect) in [
                ("chooser-save-name", save),
                ("chooser-filter-picker", filter),
                ("chooser-cancel", cancel),
                ("chooser-accept", accept),
            ] {
                assert!(
                    rect.x >= 0.0 && rect.x + rect.width <= width + 0.5,
                    "{name} ({rect:?}) overflowed width {width}"
                );
            }
            assert!(
                save.width >= 140.0,
                "save input squeezed to {} px at width {width}",
                save.width
            );
            assert!(
                cancel.width >= 48.0 && accept.width >= 48.0,
                "footer buttons squeezed at width {width}: cancel={cancel:?} accept={accept:?}"
            );
            assert!(
                cancel.x + cancel.width <= accept.x + 0.5,
                "cancel ({cancel:?}) overlaps accept ({accept:?}) at width {width}"
            );
            if width < 760.0 {
                assert!(
                    accept.y >= save.y + save.height - 0.5,
                    "narrow footer at width {width} must stack accept ({accept:?}) below save input ({save:?})"
                );
            } else {
                assert!(
                    (accept.y - save.y).abs() < 4.0,
                    "wide footer at width {width} must stay on one row: save={save:?} accept={accept:?}"
                );
            }
        }
    }

    #[test]
    fn clicking_chooser_search_clear_keeps_focus_in_search_field() {
        use ashpd::desktop::file_chooser::OpenFileOptions;

        struct PrimaryChooserApp(PortalApp);

        impl meridian_toolkit::App for PrimaryChooserApp {
            type Message = Message;

            fn update(&mut self, message: Message) {
                self.0.update(message);
            }

            fn body(&self, cx: &Context) -> Body<Message> {
                let session = &self.0.sessions[0];
                chooser_body(
                    session,
                    &self.0.devices,
                    &self.0.thumbnails,
                    cx.clock_24h(),
                    cx.style().corner_scale,
                )
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let report = dir.path().join("report.txt");
        let next = dir.path().join("next.txt");
        std::fs::write(&report, b"top").unwrap();
        std::fs::write(&next, b"other").unwrap();
        let entries = vec![
            crate::file_utils::inspect_path(&report, false).unwrap(),
            crate::file_utils::inspect_path(&next, false).unwrap(),
        ];

        for mode in [ViewMode::Grid, ViewMode::List] {
            let (reply_tx, _reply_rx) = oneshot::channel();
            let req = Request {
                kind: Kind::Open(
                    OpenFileOptions::default()
                        .set_current_folder(crate::portal::file_path(dir.path())),
                ),
                title: "Chooser".into(),
                parent: None,
                reply: reply_tx,
            };
            let mut session = build_session(1, req);
            session.view_mode = mode;
            session.entries = Rc::new(entries.clone());
            session.refresh_visible();
            let mut driver = meridian_toolkit::testing::AppDriver::with_size(900.0, 600.0, |tx| {
                let mut inner = PortalApp::headless(tx, None);
                inner.sessions.push(session);
                PrimaryChooserApp(inner)
            });

            driver.send(Message::ToggleSearch(1));
            driver.shortcut("r");
            driver.shortcut("e");
            assert_eq!(
                driver.with(|app| app.0.sessions[0].search_text.clone()),
                "re",
                "mode={mode:?}: typing after opening chooser search should enter search field"
            );

            let pill = driver
                .drawn_background_of_key(("search-bar", 1_u64))
                .expect("chooser search pill drawn")
                .rect;
            driver.click_at(pill.x + pill.width - 17.0, pill.y + pill.height / 2.0);
            assert!(
                driver.with(|app| app.0.sessions[0].search_text.is_empty()),
                "mode={mode:?}: clicking chooser clear button should empty search text"
            );

            driver.shortcut("n");
            driver.shortcut("e");
            driver.shortcut("x");
            driver.shortcut("t");
            assert_eq!(
                driver.with(|app| app.0.sessions[0].search_text.clone()),
                "next",
                "mode={mode:?}: typing after clicking chooser clear must stay in search field"
            );
        }
    }

    #[test]
    fn portal_update_changed_gates_duplicate_devices_empty_thumbnails_and_noop_band() {
        use ashpd::desktop::file_chooser::OpenFileOptions;

        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("photo.png");
        std::fs::write(&photo, b"\x89PNG\r\n\x1a\n").unwrap();
        let other_dir = tempfile::tempdir().unwrap();
        let unrelated = other_dir.path().join("other.png");
        std::fs::write(&unrelated, b"\x89PNG\r\n\x1a\n").unwrap();

        let (reply_tx, _reply_rx) = oneshot::channel();
        let req = Request {
            kind: Kind::Open(
                OpenFileOptions::default()
                    .set_current_folder(crate::portal::file_path(dir.path()))
                    .set_multiple(true),
            ),
            title: "Open".into(),
            parent: None,
            reply: reply_tx,
        };
        let _driver = meridian_toolkit::testing::AppDriver::new(|sender| {
            let mut app = PortalApp::headless(sender, None);
            assert!(app.update_changed(Message::Incoming(Arc::new(Mutex::new(Some(req))))));

            let id = app.sessions[0].id;
            assert_eq!(
                app.sessions[0].entries.len(),
                1,
                "local folder preloads synchronously"
            );
            let entries_before = Rc::clone(&app.sessions[0].entries);
            let visible_before = Rc::clone(&app.sessions[0].visible);
            let mtime = crate::thumbnails::mtime_of(&app.sessions[0].entries[0]);

            assert!(!app.update_changed(Message::Devices(Vec::new())));

            let thumb_other = other_dir.path().join("thumb-other.png");
            assert!(!app.update_changed(Message::ThumbnailsReady(vec![(
                unrelated.clone(),
                1,
                thumb_other,
            )])));
            assert_eq!(app.sessions[0].thumb_gen, 0);

            let thumb_photo = dir.path().join("thumb-photo.png");
            assert!(app.update_changed(Message::ThumbnailsReady(vec![(
                photo.clone(),
                mtime,
                thumb_photo.clone(),
            )])));
            assert_eq!(app.sessions[0].thumb_gen, 1);
            assert!(Rc::ptr_eq(&app.sessions[0].entries, &entries_before));
            assert!(Rc::ptr_eq(&app.sessions[0].visible, &visible_before));
            assert_eq!(
                app.thumbnails
                    .thumbnail_for(&app.sessions[0].entries[0])
                    .as_deref(),
                Some(thumb_photo.as_path())
            );

            let band = BandPick {
                cells: vec![0],
                keys: Modifiers::default(),
                ended: false,
            };
            assert!(app.update_changed(Message::BandSelect(id, band.clone())));
            let sel_after_first = Rc::clone(&app.sessions[0].selection);
            assert!(!app.update_changed(Message::BandSelect(id, band)));
            assert!(Rc::ptr_eq(&app.sessions[0].selection, &sel_after_first));
            app
        });
    }

    #[test]
    fn save_name_typing_preserves_visible_entries_and_selection_rc_identity() {
        use ashpd::desktop::file_chooser::SaveFileOptions;

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.txt"), "hello").unwrap();

        let (reply_tx, _reply_rx) = oneshot::channel();
        let req = Request {
            kind: Kind::Save(
                SaveFileOptions::default()
                    .set_current_folder(crate::portal::file_path(dir.path()))
                    .set_current_name("draft.txt"),
            ),
            title: "Save".into(),
            parent: None,
            reply: reply_tx,
        };
        let mut driver =
            meridian_toolkit::testing::AppDriver::new(|sender| PortalApp::headless(sender, None));
        driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
        let id = driver.with(|app| app.session_ids()[0]);
        let (entries_rc, visible_rc, sel_rc) = driver.with(|app| {
            let s = &app.sessions[0];
            assert_eq!(s.visible.len(), 1);
            (
                Rc::clone(&s.entries),
                Rc::clone(&s.visible),
                Rc::clone(&s.selection),
            )
        });

        driver.send(Message::SaveNameInput(id, "report-2026.txt".into()));
        driver.with(|app| {
            let s = &app.sessions[0];
            assert_eq!(s.save_name, "report-2026.txt");
            assert!(Rc::ptr_eq(&s.entries, &entries_rc));
            assert!(Rc::ptr_eq(&s.visible, &visible_rc));
            assert!(Rc::ptr_eq(&s.selection, &sel_rc));
        });
    }

    #[test]
    fn chooser_merges_streamed_chunks_in_sorted_order_preserving_selection() {
        use ashpd::desktop::file_chooser::OpenFileOptions;

        let dir = tempfile::tempdir().unwrap();
        let alpha = dir.path().join("alpha.txt");
        let beta = dir.path().join("beta.txt");
        let gamma = dir.path().join("gamma.txt");
        for path in [&alpha, &beta, &gamma] {
            std::fs::write(path, "x").unwrap();
        }
        let e_alpha = crate::file_utils::inspect_path(&alpha, false).unwrap();
        let e_beta = crate::file_utils::inspect_path(&beta, false).unwrap();
        let e_gamma = crate::file_utils::inspect_path(&gamma, false).unwrap();

        let (reply_tx, _reply_rx) = oneshot::channel();
        let req = Request {
            kind: Kind::Open(
                OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
            ),
            title: "Open".into(),
            parent: None,
            reply: reply_tx,
        };
        let mut driver =
            meridian_toolkit::testing::AppDriver::new(|sender| PortalApp::headless(sender, None));
        driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
        let id = driver.with(|app| app.session_ids()[0]);
        let gen_id = driver.with(|app| app.sessions[0].load_gen);

        driver.send(Message::FolderChunk(
            id,
            gen_id + 1,
            vec![e_gamma.clone()],
            false,
        ));
        assert_eq!(driver.with(|app| app.sessions[0].entries.len()), 3);

        let mut app_driver = meridian_toolkit::testing::AppDriver::new(|sender| {
            let mut app = PortalApp::headless(sender, None);
            let (tx, _rx) = oneshot::channel();
            let req = Request {
                kind: Kind::Open(
                    OpenFileOptions::default()
                        .set_current_folder(crate::portal::file_path(dir.path())),
                ),
                title: "Open".into(),
                parent: None,
                reply: tx,
            };
            let mut s = build_session(1, req);
            s.sort_key = SortKey::Name;
            s.sort_reversed = false;
            s.load_gen = 7;
            s.load_listed = false;
            s.load_sort = (SortKey::Name, false, crate::prefs::folders_first());
            app.sessions.push(s);
            app
        });

        app_driver.send(Message::FolderChunk(1, 7, vec![e_gamma], false));
        app_driver.send(Message::ItemClick(1, 0, Modifiers::default()));
        app_driver.send(Message::FolderChunk(1, 7, vec![e_alpha, e_beta], true));

        app_driver.with(|app| {
            let s = &app.sessions[0];
            let names: Vec<&str> = s.visible.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(names, vec!["alpha.txt", "beta.txt", "gamma.txt"]);
            assert_eq!(s.selected_paths(), vec![gamma.clone()]);
        });
    }

    #[test]
    fn chooser_persists_selection_when_reloaded_item_arrives_in_later_chunk() {
        use ashpd::desktop::file_chooser::OpenFileOptions;

        let dir = tempfile::tempdir().unwrap();
        let alpha = dir.path().join("alpha.txt");
        let beta = dir.path().join("beta.txt");
        let gamma = dir.path().join("gamma.txt");
        for path in [&alpha, &beta, &gamma] {
            std::fs::write(path, "x").unwrap();
        }
        let e_alpha = crate::file_utils::inspect_path(&alpha, false).unwrap();
        let e_beta = crate::file_utils::inspect_path(&beta, false).unwrap();
        let e_gamma = crate::file_utils::inspect_path(&gamma, false).unwrap();

        let mut app_driver = meridian_toolkit::testing::AppDriver::new(|sender| {
            let mut app = PortalApp::headless(sender, None);
            let (tx, _rx) = oneshot::channel();
            let req = Request {
                kind: Kind::Open(
                    OpenFileOptions::default()
                        .set_current_folder(crate::portal::file_path(dir.path())),
                ),
                title: "Open".into(),
                parent: None,
                reply: tx,
            };
            let mut s = build_session(1, req);
            s.sort_key = SortKey::Name;
            s.sort_reversed = false;
            s.entries = Rc::new(vec![e_alpha.clone(), e_beta.clone(), e_gamma.clone()]);
            s.refresh_visible();
            s.select_paths(std::slice::from_ref(&gamma));
            s.load_gen = 9;
            s.load_listed = false;
            s.load_sort = (SortKey::Name, false, crate::prefs::folders_first());
            app.sessions.push(s);
            app
        });

        // Chunk 1 omits `gamma.txt`, temporarily emptying selection; chunk 2 restores it.
        app_driver.send(Message::FolderChunk(1, 9, vec![e_alpha], false));
        assert!(app_driver.with(|app| app.sessions[0].selected_paths().is_empty()));
        app_driver.send(Message::FolderChunk(1, 9, vec![e_beta, e_gamma], true));

        app_driver.with(|app| {
            let s = &app.sessions[0];
            assert_eq!(s.selected_paths(), vec![gamma]);
            assert_eq!(s.pending_select, Vec::<PathBuf>::new());
        });
    }

    #[test]
    fn chooser_preloads_only_on_initial_open_not_navigation() {
        use ashpd::desktop::file_chooser::OpenFileOptions;

        let initial_dir = tempfile::tempdir().unwrap();
        let next_dir = tempfile::tempdir().unwrap();
        std::fs::write(initial_dir.path().join("first.txt"), "1").unwrap();
        std::fs::write(next_dir.path().join("second.txt"), "2").unwrap();

        let (reply_tx, _reply_rx) = oneshot::channel();
        let req = Request {
            kind: Kind::Open(
                OpenFileOptions::default()
                    .set_current_folder(crate::portal::file_path(initial_dir.path())),
            ),
            title: "Open".into(),
            parent: None,
            reply: reply_tx,
        };
        let mut driver = meridian_toolkit::testing::AppDriver::new(|sender| {
            let mut app = PortalApp::headless(sender, None);
            app.update(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
            assert_eq!(
                app.sessions[0].entries.len(),
                1,
                "initial open preloads local directory synchronously"
            );
            let id = app.sessions[0].id;
            app.update(Message::Navigate(
                id,
                Location::Path(next_dir.path().to_path_buf()),
            ));
            assert!(
                !app.sessions[0].load_listed,
                "subsequent navigation must load asynchronously instead of synchronous preload"
            );
            app
        });
        driver.run_until("async navigation finishes", |d| {
            d.with(|app| {
                let s = &app.sessions[0];
                s.load_listed && s.entries.iter().any(|e| e.name == "second.txt")
            })
        });
    }
}
