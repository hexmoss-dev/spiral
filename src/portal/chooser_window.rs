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
use crate::entry::FileEntry;
use crate::enums::{SortKey, ViewMode};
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
    DeviceMounted(u64, Result<PathBuf, crate::disks::MountError>),
    EjectDevice(u64, Box<DiskDevice>),
    DeviceUnmounted(u64, Result<(), crate::disks::UnmountError>),
    OpenConnectServer(u64),
    ConnectServerAction(u64, crate::ui::vfs_dialogs::ConnectAction),
    VfsPromptRequested(
        u64,
        Box<spiral_vfs_common::PromptRequest>,
        Arc<Mutex<Option<oneshot::Sender<spiral_vfs_common::PromptReply>>>>,
    ),
    VfsPromptAction(u64, crate::ui::vfs_dialogs::PromptAction),
    VfsExportsLoaded(u64, u64, Result<Vec<FileEntry>, crate::vfs::VfsError>),
    VfsMounted(
        u64,
        u64,
        spiral_vfs_common::RemoteUri,
        bool,
        Result<spiral_vfs_common::MountInfo, crate::vfs::VfsError>,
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
        crate::sort::sort_entries(&mut entries, sort, rev, folders_first);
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

    fn finish_device_mount(&mut self, id: u64, mounted: Result<PathBuf, crate::disks::MountError>) {
        self.read_devices();
        match mounted {
            Ok(mount_point) => self.update(Message::Navigate(id, Location::Path(mount_point))),
            Err(error) => {
                if let Some(s) = self.session_mut(id) {
                    s.error = Some(error.to_string());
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
            crate::sort::sort_entries(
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
                    crate::sort::merge_sorted_entries(
                        target,
                        chunk,
                        current_sort.0,
                        current_sort.1,
                        current_sort.2,
                    );
                } else {
                    target.extend(chunk);
                    crate::sort::sort_entries(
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
                    let res = crate::disks::unmount_device(&dev, false).await.map(|_| ());
                    sender.send(Message::DeviceUnmounted(id, res));
                })
                .detach();
            }
            Message::DeviceUnmounted(id, res) => {
                self.read_devices();
                if let Err(err) = res
                    && let Some(s) = self.session_mut(id)
                {
                    s.error = Some(err.to_string());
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
                        s.error = Some(err.to_string());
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
        outcome: Result<spiral_vfs_common::MountInfo, crate::vfs::VfsError>,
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
                        connect.error = Some(err.to_string());
                    } else {
                        s.error = Some(err.to_string());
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
    let mime = crate::entry::mime_db();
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
                        crate::sort::sort_entries(&mut chunk, sort, rev, folders_first);
                        let _ = found.send_blocking(chunk);
                        handed = Instant::now();
                    }
                },
            );
            crate::sort::sort_entries(&mut held, sort, rev, folders_first);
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
        user_dirs_gen: crate::entry::user_dirs_generation(),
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
                .map(crate::format::folder_shown)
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
mod tests;
