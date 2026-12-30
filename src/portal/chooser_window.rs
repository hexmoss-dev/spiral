//! File chooser windows shown for `org.freedesktop.impl.portal.FileChooser` requests.

mod actions;
mod chrome;
mod loading;
mod menu_bar;
mod session;
mod views;

use super::Request;
use crate::config::APP_ID;
use crate::disks::DiskDevice;
use crate::entry::FileEntry;
use crate::enums::SortKey;
use crate::enums::ViewMode;
use crate::location::Location;
use crate::tr;
use crate::ui::state::BandPick;
use ashpd::desktop::file_chooser::Choice;
use ashpd::desktop::file_chooser::FileFilter;
use ashpd::desktop::file_chooser::SelectedFiles;
use chrome::chooser_body;
use futures_channel::oneshot;
use meridian_toolkit::About;
use meridian_toolkit::App;
use meridian_toolkit::Body;
use meridian_toolkit::Context;
use meridian_toolkit::Display;
use meridian_toolkit::ExtraWindow;
use meridian_toolkit::Modifiers;
use meridian_toolkit::Page;
use meridian_toolkit::Program;
use meridian_toolkit::Secret;
use meridian_toolkit::Selection;
use meridian_toolkit::Sender;
use meridian_toolkit::ShortcutSection;
use meridian_toolkit::empty;
use meridian_toolkit::surface::WindowOptions;
use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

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
        .name(tr!("file-chooser"))
        .about(PortalApp::about())
        .shortcuts(PortalApp::shortcut_sections())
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
    pub(super) fn about() -> About {
        crate::ui::SpiralApp::about().name(tr!("file-chooser"))
    }

    pub(super) fn shortcut_sections() -> Vec<ShortcutSection> {
        vec![
            ShortcutSection {
                title: tr!("navigation"),
                shortcuts: vec![
                    (tr!("back"), vec!["<Alt>Left".into()]),
                    (tr!("forward"), vec!["<Alt>Right".into()]),
                    (tr!("parent-folder"), vec!["<Alt>Up".into()]),
                    (tr!("home"), vec!["<Alt>Home".into()]),
                    (tr!("edit-location"), vec!["<Control>l".into()]),
                    (tr!("search"), vec!["<Control>f".into()]),
                    (tr!("reload"), vec!["F5".into(), "<Control>r".into()]),
                ],
            },
            ShortcutSection {
                title: tr!("files"),
                shortcuts: vec![
                    (tr!("new-folder"), vec!["<Control><Shift>n".into()]),
                    (tr!("quick-preview"), vec!["space".into()]),
                    (tr!("select-all"), vec!["<Control>a".into()]),
                    (tr!("grid-view"), vec!["<Control>1".into()]),
                    (tr!("list-view"), vec!["<Control>2".into()]),
                    (tr!("show-hidden-files"), vec!["<Control>h".into()]),
                ],
            },
        ]
    }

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

    fn session_mut(&mut self, id: u64) -> Option<&mut ChooserSession> {
        self.sessions.iter_mut().find(|s| s.id == id)
    }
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

#[cfg(test)]
mod tests;
