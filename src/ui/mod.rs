//! File manager UI built on `meridian-toolkit` (`Component` + `AppWindow`).

mod desktop;
pub mod details;
pub mod dialogs;
pub(crate) mod drag;
mod jobs;
pub mod preview;
pub mod sidebar;
pub mod state;
pub(crate) mod syntax;
pub mod toolbar;
pub mod vfs_dialogs;
mod vfs_ops;
pub mod views;

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::tr;
use meridian_desktop::DesktopEntry;
use meridian_desktop::exec::{path_of_uri, uri_of_path};
use meridian_toolkit::notifications::Notifier;
use meridian_toolkit::surface::{Component, Surface, WindowOptions};
use meridian_toolkit::video::VideoEvent;
use meridian_toolkit::{
    About, App, Body, Context, Display, DragPhase, DropAction, ExtraWindow, MenuItem, Modifiers,
    OpenTarget, Page, Program, Secret, Sender, ShortcutSection, Subscription,
};

use crate::config::{APP_ID, DESKTOP_APP_ID, VERSION};
use crate::dbus::file_manager1::{self, FileManager1Request};
use crate::dbus::transfers::{self, TransfersClient};
use crate::desktop::positions::Place;
use crate::disks::{self, DiskDevice};
use crate::enums::{SortKey, ViewMode};
use crate::file_utils::{self, FileEntry};
use crate::location::Location;
use crate::metadata::Facts;
use crate::ops::JobManager;
use crate::ops::{JobId, JobKind};
use crate::prefs::{DesktopPrefs, General, Views};
use crate::search::{SearchDate, SearchKind, SearchMatch};
use crate::ui::desktop::Desktop;
use crate::ui::state::{
    BandPick, Choosing, ContextMenu, DiskPage, DragStep, DropChoice, Dropped, Message, NamedPlace,
    PaneState, Pasting, SidebarDrag, SidebarMenuTarget, SidebarSection, StripColumn,
    StripMenuTarget, TabDrag, TabState, ToastAction, ToastNotice, WindowDialog, WindowId,
    WindowKind, WindowState,
};

const DOUBLE_CLICK_MS: u128 = 450;
/// How long a folder chosen in the Columns view stays chosen before it is
/// read, so that running down a column of folders does not read each.
const STRIP_NEXT_WAIT: Duration = Duration::from_millis(60);
/// How long a folder being read holds what has come before handing it
/// over, so most folders come whole.
const LIST_HANDOVER: Duration = Duration::from_millis(100);
/// The icon sizes zooming steps through in the grid, and in the list and
/// columns.
pub(crate) const GRID_ZOOM_SIZES: [u32; 5] = [48, 64, 96, 168, 256];
pub(crate) const LIST_ZOOM_SIZES: [u32; 5] = [16, 24, 32, 48, 64];
/// How narrow a column of the list can be dragged.
const COLUMN_LEAST: f32 = 48.0;

/// How CLI arguments or forwarded targets open in the file manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchMode {
    Tabs,
    Windows,
    Select,
    Skip,
}

/// Delayed eject or lock queued until active transfers on a drive finish.
struct PendingDeviceAction {
    win_id: WindowId,
    device: DiskDevice,
    action: state::DeviceBusyAction,
    cancel_requested: bool,
}

const SLOW_DEVICE_OP: Duration = Duration::from_secs(1);

pub struct SpiralApp {
    sender: Sender<Message>,
    display: Option<Display>,
    next_win_id: u64,
    windows: Vec<WindowState>,
    active_window: Option<WindowId>,
    pending_launch: Option<LaunchMode>,
    devices: Rc<Vec<DiskDevice>>,
    busy_devices: Rc<HashMap<String, disks::DeviceOp>>,
    pending_device_actions: HashMap<String, PendingDeviceAction>,
    device_mount_targets: HashMap<String, (WindowId, usize, usize)>,
    device_op_tokens: HashMap<String, u64>,
    next_device_op_token: u64,
    device_slow_timers: HashMap<String, meridian_toolkit::Timer>,
    device_slow_notified: HashMap<String, String>,
    trash_full: bool,
    jobs: JobManager,
    /// The questions file operations wait on, the first one on screen.
    asking: VecDeque<jobs::Asking>,
    /// The window each running job was started from.
    job_windows: HashMap<JobId, WindowId>,
    /// Takes finished jobs out of the list once they have been seen done.
    job_timer: Option<meridian_toolkit::Timer>,
    notifier: Option<Notifier>,
    quitting: bool,
    quit_timer: Option<meridian_toolkit::Timer>,
    running_notice_count: Option<usize>,
    pending_bg_notifies: usize,
    transfers: Option<TransfersClient>,
    transfers_shown: bool,
    quit_flushing: bool,
    quit_requested: bool,
    clock_24h: bool,
    corner_scale: f32,
    /// The URIs of the files cut to the clipboard, until they leave it.
    cut: Rc<HashSet<String>>,
    /// The URIs of source files currently carried by an in-flight drag.
    dragging: Rc<HashSet<String>>,
    /// Side overlay of arriving thumbnails, decoupled from `Rc<Vec<FileEntry>>`.
    thumbnails: crate::thumbnails::ThumbnailStore,
    /// The window that initiated the active file drag, if any.
    dragging_win: Option<WindowId>,
    /// The desktop's displays and places, when this runs the desktop.
    desktop: Option<desktop::Desktop>,
    /// Counts the files previewed, in any window, so that what was loaded for one passed
    /// over is dropped.
    preview_generation: u64,
    props_generation: u64,
    props_open_gen: u64,
    drop_check_gen: u64,
    folder_chooser_gen: u64,
    devices_generation: u64,
    next_toast_id: u64,
    /// Counts the folder reads begun, in any pane, so that a read's
    /// result goes to no other pane come to its place.
    folder_reads: u64,
    /// The tab dragged, while it is.
    tab_drag: Option<TabDrag>,
    /// The sidebar bookmark or tag row dragged, while it is.
    sidebar_drag: Option<SidebarDrag>,
    _fm1_task: Option<meridian_loop::Task>,
    _fm1_rx_task: Option<meridian_loop::Task>,
    _transfers_task: Option<meridian_loop::Task>,
    _transfers_rx_task: Option<meridian_loop::Task>,
    _jobs_rx_task: Option<meridian_loop::Task>,
    _theme_watch: Option<meridian_loop::Source>,
    _vfs_watch_task: Option<meridian_loop::Task>,
    _device_watch: Option<disks::DeviceWatch>,
    dir_watcher: Option<DirWatcher>,
    discovery_lease: Option<crate::vfs::DiscoveryLease>,
}

struct DirWatcher {
    watch: Rc<RefCell<meridian_files::Watch>>,
    dirs: BTreeSet<PathBuf>,
    _source: Option<meridian_loop::Source>,
}

impl DirWatcher {
    fn new(sender: Option<Sender<Message>>) -> Option<Self> {
        let watch = Rc::new(RefCell::new(meridian_files::Watch::new().ok()?));
        let source = match sender {
            Some(tx) => {
                let fd = watch.borrow().as_fd().try_clone_to_owned().ok()?;
                let watch_for_cb = Rc::clone(&watch);
                Some(
                    meridian_loop::readable(fd, move || {
                        let changes = watch_for_cb.borrow_mut().changes();
                        for changed in changes {
                            tx.send(Message::DirWatchedChanged(changed));
                        }
                        true
                    })
                    .ok()?,
                )
            }
            None => None,
        };
        Some(Self {
            watch,
            dirs: BTreeSet::new(),
            _source: source,
        })
    }

    fn sync(&mut self, wanted: BTreeSet<PathBuf>) -> (usize, usize) {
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
        self.dirs = wanted;
        (added, removed)
    }
}

/// Entry point for the `spiral` file manager binary.
pub fn run() -> ExitCode {
    Program::new(APP_ID)
        .name(tr!("files"))
        .about(SpiralApp::about())
        .shortcuts(SpiralApp::shortcut_sections())
        .action("new-window", Message::NewWindow(None))
        .action("show-operations", Message::ShowOperations)
        .action("quit", Message::Quit)
        .keeps_running()
        .on_arguments(|args| vec![Message::OpenArguments(args.to_vec())])
        .on_open(|targets| vec![Message::OpenTargets(targets.to_vec())])
        .run_on(|sender, display| SpiralApp::new(sender, Some(display.clone())))
}

/// Entry point for the `spiral-desktop` binary: the desktop's icons on
/// each display, until the session ends.
pub fn run_desktop() -> ExitCode {
    Program::new(DESKTOP_APP_ID)
        .name("Spiral Desktop")
        .action("quit", Message::Quit)
        .keeps_running()
        .run_component(SpiralApp::desktop)
}

impl SpiralApp {
    pub fn new(sender: Sender<Message>, display: Option<Display>) -> Self {
        Self::started(sender, display, true)
    }

    /// The desktop: one window of its kind on the desktop folder, shown on
    /// the displays as they come and go.
    fn desktop(sender: Sender<Message>, display: &Display) -> Self {
        let mut app = Self::started(sender, Some(display.clone()), false);
        let id = app.open_window_as(
            Location::Path(crate::desktop::desktop_dir()),
            WindowKind::Desktop,
        );
        let told = app.sender.clone();
        display.on_outputs(move |outputs| {
            told.send(Message::DesktopOutputs(
                outputs.iter().cloned().map(Into::into).collect(),
            ));
        });
        app.desktop = Some(desktop::Desktop::new(
            id,
            display.outputs().into_iter().map(Into::into).collect(),
            crate::desktop::displays::Displays::open(
                &crate::desktop::displays::Displays::default_path(),
            ),
            crate::desktop::positions::Positions::open(
                &crate::desktop::positions::Positions::default_path(),
            ),
        ));
        app.sync_desktop_specials();
        app
    }

    /// Rebuilds desktop special icons from the live `devices` and `trash_full`
    /// state and refreshes caption metadata off-thread when captions are shown.
    fn sync_desktop_specials(&mut self) {
        self.sync_desktop_specials_with(true);
    }

    fn sync_desktop_specials_with(&mut self, refresh_facts: bool) {
        let Some(desktop) = &mut self.desktop else {
            return;
        };
        let specials = crate::desktop::specials::from_devices(
            &self.devices,
            self.trash_full,
            &self.busy_devices,
        );
        desktop
            .chosen
            .retain(|id| specials.iter().any(|item| &item.id == id));
        desktop.specials = specials.clone();
        if !refresh_facts {
            return;
        }
        if !crate::prefs::desktop().show_captions {
            desktop.facts.clear();
            return;
        }
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let facts = blocking::unblock(move || desktop::place_facts(&specials)).await;
            sender.send(Message::DesktopPlaceFacts(facts));
        })
        .detach();
    }

    fn set_device_busy(&mut self, key: String, op: disks::DeviceOp) {
        if self.busy_devices.get(&key) == Some(&op) {
            return;
        }
        Rc::make_mut(&mut self.busy_devices).insert(key, op);
        self.sync_desktop_specials_with(false);
    }

    pub(super) fn clear_device_busy(&mut self, keys: &[String]) {
        if keys.is_empty() {
            return;
        }
        let mut changed = false;
        let busy = Rc::make_mut(&mut self.busy_devices);
        for key in keys {
            if busy.remove(key).is_some() {
                changed = true;
            }
        }
        if changed {
            self.sync_desktop_specials_with(false);
        }
    }

    fn prune_busy_devices(&mut self, devs: &[DiskDevice]) -> bool {
        if self.busy_devices.is_empty() {
            return false;
        }
        let still_present = |key: &str| {
            devs.iter()
                .any(|dev| dev.busy_key() == key || dev.encrypted_path.as_deref() == Some(key))
        };
        self.pending_device_actions
            .retain(|key, _| still_present(key));
        self.device_mount_targets
            .retain(|key, _| still_present(key));
        self.device_op_tokens.retain(|key, _| still_present(key));
        self.device_slow_timers.retain(|key, _| still_present(key));
        self.device_slow_notified
            .retain(|key, _| still_present(key));
        if self.busy_devices.keys().all(|key| still_present(key)) {
            return false;
        }
        Rc::make_mut(&mut self.busy_devices).retain(|key, _| still_present(key));
        true
    }

    fn on_devices_refreshed(&mut self, generation: u64, devs: Vec<DiskDevice>) -> bool {
        if generation != self.devices_generation {
            return false;
        }
        let devices_changed = *self.devices != devs;
        let busy_changed = self.prune_busy_devices(&devs);
        if devices_changed {
            self.devices = Rc::new(devs);
        }
        if devices_changed || busy_changed {
            self.sync_desktop_specials_with(devices_changed);
        }
        if devices_changed {
            self.refresh_trash_async();
        }
        devices_changed || busy_changed
    }

    fn on_trash_full_refreshed(&mut self, full: bool) -> bool {
        if self.trash_full == full {
            return false;
        }
        self.trash_full = full;
        self.sync_desktop_specials();
        true
    }

    fn started(sender: Sender<Message>, display: Option<Display>, file_manager: bool) -> Self {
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
        let jobs = JobManager::new();
        let devices = Rc::new(Vec::new());

        let jobs_rx = jobs.receiver();
        let jobs_sender = sender.clone();
        let jobs_rx_task = meridian_loop::Task::start(async move {
            while let Ok(ev) = jobs_rx.recv().await {
                jobs_sender.send(Message::JobEventReceived(Arc::new(Mutex::new(Some(ev)))));
            }
        });

        if let Some(display) = &display {
            let lost = sender.clone();
            display.on_clipboard_files_lost(move || lost.send(Message::ClipboardFilesLost));
        }

        // The desktop runs beside the file manager, which answers for it.
        let (fm1_task, fm1_rx_task) = if file_manager {
            let (fm1_rx, fm1_task) = file_manager1::start();
            let fm1_sender = sender.clone();
            let fm1_rx_task = meridian_loop::Task::start(async move {
                while let Ok(req) = fm1_rx.recv().await {
                    fm1_sender.send(Message::FileManager1(req));
                }
            });
            (Some(fm1_task), Some(fm1_rx_task))
        } else {
            (None, None)
        };

        let vfs_sender = sender.clone();
        let vfs_watch_task = crate::vfs::watch_signals(move |event| {
            vfs_sender.send(Message::VfsEventReceived(event));
        });

        let device_watch = display.is_some().then(|| {
            let device_sender = sender.clone();
            disks::watch_devices(move || {
                device_sender.send(Message::DevicesChanged);
            })
        });

        let notifier = (file_manager && display.is_some()).then(|| Notifier::new(APP_ID, "Spiral"));
        let (transfers, transfers_task, transfers_rx_task) = if display.is_some() {
            let app_id = if file_manager { APP_ID } else { DESKTOP_APP_ID };
            let (client, rx, task) = transfers::start(file_manager, app_id);
            let rx_task = spawn_transfers_rx_task(rx, sender.clone());
            (Some(client), Some(task), Some(rx_task))
        } else {
            (None, None, None)
        };
        let mut app = Self {
            sender,
            display,
            next_win_id: 1,
            windows: Vec::new(),
            active_window: None,
            pending_launch: None,
            devices,
            busy_devices: Rc::new(HashMap::new()),
            pending_device_actions: HashMap::new(),
            device_mount_targets: HashMap::new(),
            device_op_tokens: HashMap::new(),
            next_device_op_token: 0,
            device_slow_timers: HashMap::new(),
            device_slow_notified: HashMap::new(),
            trash_full: false,
            jobs,
            asking: VecDeque::new(),
            job_windows: HashMap::new(),
            job_timer: None,
            notifier,
            quitting: false,
            quit_timer: None,
            running_notice_count: None,
            pending_bg_notifies: 0,
            transfers,
            transfers_shown: false,
            quit_flushing: false,
            quit_requested: false,
            clock_24h: true,
            corner_scale: 1.0,
            cut: Rc::new(HashSet::new()),
            dragging: Rc::new(HashSet::new()),
            thumbnails: crate::thumbnails::ThumbnailStore::default(),
            dragging_win: None,
            desktop: None,
            preview_generation: 0,
            props_generation: 0,
            props_open_gen: 0,
            drop_check_gen: 0,
            folder_chooser_gen: 0,
            devices_generation: 0,
            next_toast_id: 0,
            folder_reads: 0,
            tab_drag: None,
            sidebar_drag: None,
            _fm1_task: fm1_task,
            _fm1_rx_task: fm1_rx_task,
            _transfers_task: transfers_task,
            _transfers_rx_task: transfers_rx_task,
            _jobs_rx_task: Some(jobs_rx_task),
            _theme_watch: theme_watch,
            _vfs_watch_task: Some(vfs_watch_task),
            _device_watch: device_watch,
            dir_watcher: None,
            discovery_lease: None,
        };
        app.refresh_devices_async();
        app.refresh_trash_async();
        app.sync_watched_dirs();
        app
    }

    fn bare(sender: Sender<Message>, start: Location) -> Self {
        let mut app = Self {
            sender,
            display: None,
            next_win_id: 1,
            windows: Vec::new(),
            active_window: None,
            pending_launch: None,
            devices: Rc::new(Vec::new()),
            busy_devices: Rc::new(HashMap::new()),
            pending_device_actions: HashMap::new(),
            device_mount_targets: HashMap::new(),
            device_op_tokens: HashMap::new(),
            next_device_op_token: 0,
            device_slow_timers: HashMap::new(),
            device_slow_notified: HashMap::new(),
            trash_full: false,
            jobs: JobManager::new(),
            asking: VecDeque::new(),
            job_windows: HashMap::new(),
            job_timer: None,
            notifier: None,
            quitting: false,
            quit_timer: None,
            running_notice_count: None,
            pending_bg_notifies: 0,
            transfers: None,
            transfers_shown: false,
            quit_flushing: false,
            quit_requested: false,
            clock_24h: true,
            corner_scale: 1.0,
            cut: Rc::new(HashSet::new()),
            dragging: Rc::new(HashSet::new()),
            thumbnails: crate::thumbnails::ThumbnailStore::default(),
            dragging_win: None,
            desktop: None,
            preview_generation: 0,
            props_generation: 0,
            props_open_gen: 0,
            drop_check_gen: 0,
            folder_chooser_gen: 0,
            devices_generation: 0,
            next_toast_id: 0,
            folder_reads: 0,
            tab_drag: None,
            sidebar_drag: None,
            _fm1_task: None,
            _fm1_rx_task: None,
            _transfers_task: None,
            _transfers_rx_task: None,
            _jobs_rx_task: None,
            _theme_watch: None,
            _vfs_watch_task: None,
            _device_watch: None,
            dir_watcher: None,
            discovery_lease: None,
        };
        app.open_window(start);
        app.sync_watched_dirs();
        app
    }

    /// Build a headless instance for `AppDriver` tests (no D-Bus or Wayland display).
    #[cfg(test)]
    pub fn for_test(sender: Sender<Message>, start: Location) -> Self {
        Self::bare(sender, start)
    }

    #[doc(hidden)]
    pub fn headless(sender: Sender<Message>, start: Location) -> Self {
        let mut app = Self::bare(sender.clone(), start);
        let jobs_rx = app.jobs.receiver();
        app._jobs_rx_task = Some(meridian_loop::Task::start(async move {
            while let Ok(ev) = jobs_rx.recv().await {
                sender.send(Message::JobEventReceived(Arc::new(Mutex::new(Some(ev)))));
            }
        }));
        app
    }

    #[doc(hidden)]
    pub fn windows(&self) -> &[WindowState] {
        &self.windows
    }

    #[doc(hidden)]
    pub fn jobs(&self) -> &JobManager {
        &self.jobs
    }

    #[doc(hidden)]
    pub fn pending_question(&self) -> Option<&crate::ops::Question> {
        self.asking.front().map(|a| &a.question)
    }

    #[doc(hidden)]
    pub fn devices_generation(&self) -> u64 {
        self.devices_generation
    }

    fn default_start_location() -> Location {
        if crate::prefs::start_at_computer() {
            Location::Computer
        } else {
            Location::home()
        }
    }

    pub(crate) fn about() -> About {
        About::default()
            .icon(APP_ID)
            .name(tr!("files"))
            .version(VERSION)
            .comments(tr!("about-summary"))
            .website("https://github.com/hexmoss-dev/spiral")
            .issues("https://github.com/hexmoss-dev/spiral/issues")
            .license("GPL-3.0-or-later")
    }

    fn shortcut_sections() -> Vec<ShortcutSection> {
        vec![
            ShortcutSection {
                title: tr!("navigation"),
                shortcuts: vec![
                    (tr!("back"), vec!["<Alt>Left".into()]),
                    (tr!("forward"), vec!["<Alt>Right".into()]),
                    (
                        tr!("parent-folder"),
                        vec!["<Alt>Up".into(), "BackSpace".into()],
                    ),
                    (tr!("home"), vec!["<Alt>Home".into()]),
                    (tr!("add-to-bookmarks"), vec!["<Control>d".into()]),
                    (tr!("edit-location"), vec!["<Control>l".into()]),
                    (tr!("search"), vec!["<Control>f".into()]),
                    (tr!("reload"), vec!["F5".into(), "<Control>r".into()]),
                ],
            },
            ShortcutSection {
                title: tr!("windows-tabs"),
                shortcuts: vec![
                    (tr!("new-window"), vec!["<Control>n".into()]),
                    (tr!("new-tab"), vec!["<Control>t".into()]),
                    (tr!("close-tab"), vec!["<Control>w".into()]),
                    (tr!("close-window"), vec!["<Control><Shift>w".into()]),
                    (tr!("show-all-tabs"), vec!["<Control><Shift>o".into()]),
                    (tr!("next-tab"), vec!["<Control>Page_Down".into()]),
                    (tr!("previous-tab"), vec!["<Control>Page_Up".into()]),
                    (tr!("reopen-closed-tab"), vec!["<Control><Shift>t".into()]),
                    (tr!("split-view"), vec!["F3".into()]),
                    (tr!("switch-pane"), vec!["F6".into()]),
                    (tr!("grid-view"), vec!["<Control>1".into()]),
                    (tr!("list-view"), vec!["<Control>2".into()]),
                    (tr!("column-view"), vec!["<Control>3".into()]),
                    (tr!("preferences"), vec!["<Control>comma".into()]),
                ],
            },
            ShortcutSection {
                title: tr!("files"),
                shortcuts: vec![
                    (tr!("new-folder"), vec!["<Control><Shift>n".into()]),
                    (tr!("rename"), vec!["F2".into()]),
                    (tr!("quick-preview"), vec!["space".into()]),
                    (tr!("open"), vec!["<Control>o".into()]),
                    (tr!("open-in-new-tab"), vec!["<Control>Return".into()]),
                    (tr!("open-in-new-window"), vec!["<Shift>Return".into()]),
                    (tr!("open-item-location"), vec!["<Control><Alt>o".into()]),
                    (tr!("create-link"), vec!["<Control>m".into()]),
                    (
                        tr!("properties"),
                        vec!["<Alt>Return".into(), "<Control>i".into()],
                    ),
                    (tr!("copy-2"), vec!["<Control>c".into()]),
                    (tr!("cut"), vec!["<Control>x".into()]),
                    (tr!("paste"), vec!["<Control>v".into()]),
                    (tr!("copy-to-other-pane"), vec!["<Control><Shift>c".into()]),
                    (tr!("move-to-other-pane"), vec!["<Control><Shift>x".into()]),
                    (tr!("move-to-trash"), vec!["Delete".into()]),
                    (tr!("delete-permanently"), vec!["<Shift>Delete".into()]),
                    (tr!("undo"), vec!["<Control>z".into()]),
                    (tr!("redo"), vec!["<Control><Shift>z".into()]),
                    (tr!("show-hidden-files"), vec!["<Control>h".into()]),
                    (tr!("selection-mode"), vec!["<Control><Shift>s".into()]),
                    (tr!("invert-selection"), vec!["<Control><Shift>i".into()]),
                ],
            },
        ]
    }

    fn open_window(&mut self, start: Location) -> WindowId {
        self.open_window_with_select(start, Vec::new())
    }

    fn open_window_with_select(&mut self, start: Location, mut select: Vec<PathBuf>) -> WindowId {
        let (start, single) = split_file_target(start);
        if let Some(path) = single {
            select.push(path);
        }
        self.open_window_as_with_select(start, WindowKind::Window, select)
    }

    fn open_window_as(&mut self, start: Location, kind: WindowKind) -> WindowId {
        self.open_window_as_with_select(start, kind, Vec::new())
    }

    fn open_window_as_with_select(
        &mut self,
        start: Location,
        kind: WindowKind,
        select: Vec<PathBuf>,
    ) -> WindowId {
        let wp = crate::prefs::window();
        let mut tab = TabState::new(start);
        if !select.is_empty() && kind == WindowKind::Window {
            let needs_hidden = select.iter().any(|p| is_hidden_path(p));
            if needs_hidden {
                tab.panes[0].show_hidden = true;
            }
            tab.panes[0].show_once_read(select);
        }
        let split = wp.split_view && kind == WindowKind::Window;
        if split {
            tab.panes
                .push(PaneState::new(tab.panes[0].location.clone()));
        }
        if kind == WindowKind::Desktop {
            let prefs = crate::prefs::desktop();
            let pane = &mut tab.panes[0];
            pane.view_mode = ViewMode::Grid;
            pane.show_hidden = false;
            pane.sort_key = prefs.sort_key;
            pane.sort_reversed = prefs.sort_reversed;
        }
        let id = self.open_window_holding(tab, kind);
        if !self.try_preload_local_pane(id, 0, 0) {
            self.load_pane(id, 0, 0);
        }
        if split && !self.try_preload_local_pane(id, 0, 1) {
            self.load_pane(id, 0, 1);
        }
        id
    }

    fn try_preload_local_pane(
        &mut self,
        win_id: WindowId,
        tab_idx: usize,
        pane_idx: usize,
    ) -> bool {
        let Some((dir, location, show_hidden, sort_key, sort_reversed)) =
            self.win(win_id).and_then(|w| {
                let p = w.tabs.get(tab_idx)?.panes.get(pane_idx)?;
                let dir = p.location.as_path()?.to_path_buf();
                Some((
                    dir,
                    p.location.clone(),
                    p.show_hidden,
                    p.sort_key,
                    p.sort_reversed,
                ))
            })
        else {
            return false;
        };
        let read_tags = crate::prefs::use_tags();
        let count_items = crate::prefs::counts_for(&location);
        let crate::folder::PreloadOutcome::Complete(mut entries, error) =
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
        let folders_first = crate::prefs::folders_first();
        file_utils::sort_entries(&mut entries, sort_key, sort_reversed, folders_first);
        if let Some(w) = self.win_mut(win_id)
            && let Some(p) = w
                .tabs
                .get_mut(tab_idx)
                .and_then(|t| t.panes.get_mut(pane_idx))
        {
            p.entries = Rc::new(entries);
            p.listed = true;
            p.listed_at = Some(location);
            p.loading = false;
            p.error = error;
            if w.kind == WindowKind::Window
                && (!crate::prefs::remember_view()
                    || crate::prefs::remembered_view(&p.location.to_uri()).is_none())
            {
                p.view_mode = crate::folder::guessed_view(&p.entries, p.view_mode);
            }
            p.relist_tree();
            let wanted = std::mem::take(&mut p.pending_select);
            p.select_read(&wanted);
            p.reveal = false;
        }
        self.refresh_details_metadata(win_id);
        true
    }

    /// Opens a window of `kind` showing `tab` as it is.
    fn open_window_holding(&mut self, tab: TabState, kind: WindowKind) -> WindowId {
        let id = WindowId(self.next_win_id);
        self.next_win_id += 1;
        let wp = crate::prefs::window();
        let win = WindowState {
            id,
            kind,
            details_visible: wp.details_visible,
            window_size: None,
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
            maximized: wp.maximized,
            last_size: None,
        };
        self.windows.push(win);
        if kind == WindowKind::Window {
            self.active_window = Some(id);
            self.quitting = false;
            self.quit_timer = None;
            self.quit_flushing = false;
            self.quit_requested = false;
            self.sync_running_notification();
        }
        id
    }

    pub(super) fn preferred_window(&self) -> Option<WindowId> {
        self.active_window
            .filter(|id| self.win(*id).is_some())
            .or_else(|| {
                self.windows
                    .iter()
                    .rev()
                    .find(|w| w.kind == WindowKind::Window)
                    .map(|w| w.id)
            })
            .or_else(|| self.windows.first().map(|w| w.id))
    }

    fn close_window(&mut self, wid: WindowId) {
        self.persist_window_geometry(wid);
        self.windows.retain(|w| w.id != wid);
        if self.sidebar_drag.as_ref().is_some_and(|d| d.win == wid) {
            self.sidebar_drag = None;
        }
        if self
            .tab_drag
            .is_some_and(|d| d.from.0 == wid || d.at.0 == wid || d.detached == Some(wid))
        {
            self.tab_drag = None;
        }
        if self.active_window == Some(wid) {
            self.active_window = self
                .windows
                .iter()
                .rev()
                .find(|w| w.kind == WindowKind::Window)
                .map(|w| w.id);
        }
        if self.dragging_win == Some(wid) {
            self.clear_drag_marks(true);
        }
        self.after_window_closed();
    }

    pub(super) fn request_quit(&mut self) {
        if let Some(transfers) = &self.transfers {
            if self.quit_flushing {
                return;
            }
            self.quit_flushing = true;
            transfers.clear();
            let flush = transfers.flush();
            let sender = self.sender.clone();
            meridian_loop::Task::start(async move {
                flush.await;
                sender.send(Message::TransfersFlushed);
            })
            .detach();
            return;
        }
        self.finish_quit();
    }

    pub(super) fn on_transfers_flushed(&mut self) {
        if !self.quit_flushing {
            return;
        }
        self.quit_flushing = false;
        if self.desktop.is_none()
            && self.windows.is_empty()
            && (self.quitting || (self.jobs.running() == 0 && self.pending_bg_notifies == 0))
        {
            self.finish_quit();
        }
    }

    fn finish_quit(&mut self) {
        self.quit_requested = true;
        if self.display.is_some() {
            self.sender.quit();
        }
    }

    fn after_window_closed(&mut self) {
        if self.desktop.is_some() || !self.windows.is_empty() {
            return;
        }
        self.sync_running_notification();
        if self.jobs.running() == 0 {
            self.finish_if_idle();
        }
    }

    fn persist_window_geometry(&self, wid: WindowId) {
        let Some(w) = self.win(wid).filter(|w| w.kind == WindowKind::Window) else {
            return;
        };
        let size = w.last_size;
        let maximized = w.maximized;
        crate::prefs::change_window(|wp| {
            if let Some((width, height)) = size {
                wp.width = width.clamp(360, 7680);
                wp.height = height.clamp(360, 4320);
            }
            wp.maximized = maximized;
        });
    }

    /// Moves the tab at `from` to `to`, shown there, closing the window it
    /// leaves without tabs; whether it moved.
    fn move_tab_to(&mut self, from: (WindowId, usize), to: (WindowId, usize)) -> bool {
        let (from_win, from_at) = from;
        let (to_win, to_at) = to;
        if self.win(to_win).is_none() {
            return false;
        }
        let Some(w) = self.win_mut(from_win).filter(|w| from_at < w.tabs.len()) else {
            return false;
        };
        if from_win == to_win {
            let to_at = to_at.min(w.tabs.len() - 1);
            let tab = w.tabs.remove(from_at);
            w.tabs.insert(to_at, tab);
            if w.active_tab == from_at {
                w.active_tab = to_at;
            } else if from_at < w.active_tab && w.active_tab <= to_at {
                w.active_tab -= 1;
            } else if to_at <= w.active_tab && w.active_tab < from_at {
                w.active_tab += 1;
            }
            self.read_again_where_moved(from_win);
            return true;
        }
        let tab = w.tabs.remove(from_at);
        let emptied = w.tabs.is_empty();
        if w.active_tab > from_at || w.active_tab >= w.tabs.len() {
            w.active_tab = w.active_tab.saturating_sub(1);
        }
        if emptied {
            self.windows.retain(|w| w.id != from_win);
            if self
                .sidebar_drag
                .as_ref()
                .is_some_and(|d| d.win == from_win)
            {
                self.sidebar_drag = None;
            }
            if self.active_window == Some(from_win) {
                self.active_window = Some(to_win);
            }
        }
        let Some(w) = self.win_mut(to_win) else {
            return false;
        };
        let to_at = to_at.min(w.tabs.len());
        w.tabs.insert(to_at, tab);
        w.active_tab = to_at;
        if !emptied {
            self.read_again_where_moved(from_win);
            self.reload_stale_active_tab(from_win);
            self.refresh_details_metadata(from_win);
        }
        self.read_again_where_moved(to_win);
        self.reload_stale_active_tab(to_win);
        self.refresh_details_metadata(to_win);
        true
    }

    /// Commits a finished sidebar row drag to the bookmarks or tags list at
    /// `drag.at` among the section's currently visible movable rows.
    fn commit_sidebar_drop(drag: &SidebarDrag, show_hidden: bool) {
        let hidden = crate::prefs::with_views(|v| v.hidden_places.clone());
        let is_hidden = |k: &str| hidden.iter().any(|h| h == k);
        match drag.section {
            SidebarSection::Bookmarks => {
                let Some(moved) = Location::from_uri(&drag.item) else {
                    return;
                };
                let sec_hidden = is_hidden("section:bookmarks");
                let visible: Vec<Location> = sidebar::bookmarked()
                    .into_iter()
                    .filter(|(_, _, loc, is_bookmark)| {
                        *is_bookmark && (show_hidden || !(sec_hidden || is_hidden(&loc.to_uri())))
                    })
                    .map(|(_, _, loc, _)| loc)
                    .collect();
                if let Some((anchor, after)) = reorder_target(&visible, &moved, drag.at) {
                    crate::bookmarks::move_to(&moved, Some((anchor, after)));
                }
            }
            SidebarSection::Tags => {
                let sec_hidden = is_hidden("section:tags");
                let visible: Vec<String> = crate::tags::all()
                    .into_iter()
                    .filter(|tag| {
                        let uri = Location::Tag(tag.name.clone()).to_uri();
                        show_hidden || !(sec_hidden || is_hidden(&uri))
                    })
                    .map(|tag| tag.name)
                    .collect();
                if let Some((anchor, after)) = reorder_target(&visible, &drag.item, drag.at) {
                    crate::tags::move_to(&drag.item, Some((anchor.as_str(), after)));
                }
            }
        }
    }

    /// Reads again the folders still read for the panes of `wid`, whose
    /// tabs moved: a read hands what it found to the place its pane had.
    fn read_again_where_moved(&mut self, wid: WindowId) {
        let reading: Vec<(usize, usize)> = self.win(wid).map_or_else(Vec::new, |w| {
            (w.tabs.iter().enumerate())
                .flat_map(|(tab, t)| {
                    (t.panes.iter().enumerate())
                        .filter(|(_, pane)| pane.loading)
                        .map(move |(pane, _)| (tab, pane))
                })
                .collect()
        });
        for (tab, pane) in reading {
            self.load_pane(wid, tab, pane);
        }
    }

    fn win(&self, id: WindowId) -> Option<&WindowState> {
        self.windows.iter().find(|w| w.id == id)
    }

    fn win_mut(&mut self, id: WindowId) -> Option<&mut WindowState> {
        self.windows.iter_mut().find(|w| w.id == id)
    }

    /// Moves the desktop's icons of the files named `names`, and optionally
    /// the places chosen beside them, to where a drag let them go, `at`.
    fn move_desktop_icons(&mut self, names: Vec<String>, at: (f32, f32), include_specials: bool) {
        let Some(mut desktop) = self.desktop.take() else {
            return;
        };
        let grabbed = desktop.grabbed.take();
        if let Some(w) = self.win(desktop.win)
            && let Some((from, grab)) = grabbed
            && let Some(to) = desktop.on.clone()
        {
            let mut moved: Vec<Place> = names.into_iter().map(Place::File).collect();
            if include_specials {
                moved.extend(
                    (desktop.specials.iter())
                        .filter(|special| desktop.chosen.contains(&special.id))
                        .map(|special| Place::Special(special.id.clone())),
                );
            }
            desktop.move_places(w.pane().visible_entries(), &moved, (&from, grab), (&to, at));
        }
        self.desktop = Some(desktop);
    }

    /// A drag over the empty desktop: the icons its band touches are
    /// chosen, and nothing else, until it is let go.
    fn band_desktop(&mut self, wid: WindowId, drag: DragStep) {
        use meridian_toolkit::DragPhase;
        let Some(mut desktop) = self.desktop.take() else {
            return;
        };
        let at = (drag.x, drag.y);
        match drag.phase {
            DragPhase::Began => {
                let adds = drag.keys.control || drag.keys.shift;
                let kept = match self.win(wid) {
                    Some(w) if adds => (
                        w.pane().selection.chosen().collect(),
                        desktop.chosen.clone(),
                    ),
                    _ => (Vec::new(), HashSet::new()),
                };
                desktop.band = desktop.on.clone().map(|output| desktop::Band {
                    output,
                    from: (drag.x - drag.dx, drag.y - drag.dy),
                    to: at,
                    kept,
                });
            }
            DragPhase::Moved => {
                if let Some(band) = &mut desktop.band {
                    band.to = at;
                }
            }
            DragPhase::Ended | DragPhase::Refused => desktop.band = None,
        }
        let banded = desktop.band.as_ref().zip(self.win(wid)).map(|(band, w)| {
            let (mut files, places) =
                desktop.banded(w.pane().visible_entries(), &band.output, band.from, band.to);
            files.extend(&band.kept.0);
            let places: HashSet<String> = places.into_iter().chain(band.kept.1.clone()).collect();
            (files, places)
        });
        if let Some((files, places)) = banded {
            desktop.chosen = places;
            if let Some(w) = self.win_mut(wid) {
                w.context_menu = None;
                let selection = w.pane_mut().selection_mut();
                selection.clear();
                for idx in files {
                    selection.press(idx, ctrl_held());
                }
            }
        }
        self.desktop = Some(desktop);
        self.refresh_details_metadata(wid);
    }

    fn clear_drag_marks(&mut self, refused: bool) {
        self.dragging_win = None;
        if !self.dragging.is_empty() {
            self.dragging = Rc::new(HashSet::new());
        }
        if let Some(desktop) = &mut self.desktop {
            desktop.dragging_specials.clear();
            if refused {
                desktop.grabbed = None;
            }
        }
    }

    /// URIs of source files currently dimmed by an active drag.
    pub fn dragging_uris(&self) -> &HashSet<String> {
        &self.dragging
    }

    /// Home, the trash or a drive dragged on the desktop: chosen as it is
    /// taken up, unless it was, and moved with what is chosen beside it
    /// as it is let go.
    fn drag_desktop_place(&mut self, wid: WindowId, id: String, drag: DragStep) {
        use meridian_toolkit::DragPhase;
        match drag.phase {
            DragPhase::Began => {
                self.close_menu(wid);
                let mut dim_selected_files = false;
                if let Some(desktop) = &mut self.desktop {
                    let alone = !desktop.chosen.contains(&id);
                    if alone {
                        desktop.chosen = HashSet::from([id]);
                    } else {
                        dim_selected_files = true;
                    }
                    desktop.dragging_specials = desktop.chosen.clone();
                    desktop.grabbed =
                        (desktop.on.clone()).map(|on| (on, (drag.x - drag.dx, drag.y - drag.dy)));
                    if alone && let Some(w) = self.win_mut(wid) {
                        w.pane_mut().clear_selection();
                    }
                }
                if dim_selected_files && let Some(w) = self.win(wid) {
                    let pane = w.pane();
                    let entries = pane.visible_entries();
                    let dragged: HashSet<String> = pane
                        .selection
                        .chosen()
                        .filter_map(|i| entries.get(i))
                        .map(FileEntry::uri)
                        .collect();
                    self.dragging_win = Some(wid);
                    self.dragging = Rc::new(dragged);
                }
            }
            DragPhase::Moved => {}
            DragPhase::Ended => self.clear_drag_marks(false),
            DragPhase::Refused => self.clear_drag_marks(true),
        }
    }

    /// Moves the desktop's cursor to `place`, choosing it alone, or with
    /// those chosen already when `extend`.
    fn desktop_go_to(&mut self, wid: WindowId, place: Place, extend: bool) {
        let Some(desktop) = &mut self.desktop else {
            return;
        };
        if !extend {
            desktop.chosen.clear();
        }
        if let Place::Special(id) = &place {
            desktop.chosen.insert(id.clone());
        }
        let file = match &place {
            Place::File(name) => Some(name.clone()),
            Place::Special(_) => None,
        };
        desktop.cursor = Some(place);
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            let pane = w.pane_mut();
            if !extend {
                pane.clear_selection();
            }
            let at = file.and_then(|name| {
                let entries = pane.visible_entries();
                let idx = entries.iter().position(|entry| entry.name == name)?;
                Some((idx, entries[idx].path.clone()))
            });
            if let Some((idx, path)) = at {
                if !pane.selection.is_chosen(idx) {
                    pane.selection_mut().press(idx, ctrl_held());
                }
                pane.cursor = Some(path);
            }
        }
        self.refresh_details_metadata(wid);
    }

    /// Gives `path` the permissions `mode` off the UI thread, and updates
    /// Properties or shows a toast when complete.
    fn set_mode(&mut self, wid: WindowId, path: &Path, mode: u32) {
        let path = path.to_path_buf();
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            use std::os::unix::fs::PermissionsExt;
            let res = blocking::unblock(move || {
                let ok = match fs::set_permissions(&path, fs::Permissions::from_mode(mode)) {
                    Ok(()) => true,
                    Err(err) => {
                        tracing::warn!(
                            "could not set the mode of {} to {mode:o}: {err}",
                            path.display()
                        );
                        false
                    }
                };
                (path, ok)
            })
            .await;
            sender.send(Message::ModeApplied(wid, res.0, mode, res.1));
        })
        .detach();
    }

    fn on_mode_applied(&mut self, wid: WindowId, path: PathBuf, mode: u32, ok: bool) {
        if !ok {
            self.toast(wid, tr!("could-not-change-the-permissions"), None);
            return;
        }
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Properties {
                entry, mode: shown, ..
            }) = &mut w.dialog
            && entry.path == path
        {
            *shown = mode;
        }
    }

    fn on_folder_mode_refreshed(&mut self, folder: PathBuf, new_mode: u32) {
        for w in &mut self.windows {
            if let Some(WindowDialog::Properties { entry, mode, .. }) = &mut w.dialog
                && entry.path == folder
            {
                *mode = new_mode;
            }
        }
    }

    /// Copies, moves or links `sources` into `dest`, as a drop asked.
    fn drop_as(&mut self, wid: WindowId, dest: PathBuf, sources: Vec<PathBuf>, choice: DropChoice) {
        let kind = match choice {
            DropChoice::Link => JobKind::Link {
                files: sources,
                dest,
            },
            DropChoice::Copy | DropChoice::Move => JobKind::Transfer {
                pairs: sources.into_iter().map(|s| (s, dest.clone())).collect(),
                is_move: choice == DropChoice::Move,
            },
        };
        self.start_job(wid, kind);
    }

    fn toast(&mut self, id: WindowId, message: impl Into<String>, action: Option<ToastAction>) {
        self.next_toast_id = self.next_toast_id.wrapping_add(1);
        let toast_id = self.next_toast_id;
        if let Some(w) = self.win_mut(id) {
            w.toast = Some(ToastNotice {
                id: toast_id,
                message: message.into(),
                action,
            });
        }
    }

    /// Tags made, coloured, renamed and removed, and put on files or taken off them.
    fn tags_message(&mut self, message: Message) {
        match message {
            Message::TagFiles(wid, paths, name, on) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                }
                let offered: Vec<String> = crate::tags::all().into_iter().map(|t| t.name).collect();
                let sender = self.sender.clone();
                meridian_loop::Task::start(async move {
                    let tagging = blocking::unblock(move || {
                        crate::tags::write_tag(&paths, &name, on, &offered)
                    })
                    .await;
                    sender.send(Message::Tagged(wid, Box::new(tagging)));
                })
                .detach();
            }
            Message::Tagged(wid, tagging) => {
                crate::tags::note_tagging(&tagging);
                if let Some(failed) = &tagging.failed {
                    let name = failed
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    self.toast(wid, tr!("could-not-tag-name", name = name), None);
                }
                let dirs: Vec<PathBuf> = tagging
                    .done
                    .iter()
                    .filter_map(|(p, ..)| p.parent().map(Path::to_path_buf))
                    .collect();
                self.reload_panes_in(&dirs);
            }
            Message::SetTagColour(wid, tag, color) => {
                crate::tags::set_color(&tag, &color);
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                }
                self.reload_panes_in(&[]);
            }
            Message::OpenTagColour(wid, tag) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                    match (tag, &mut w.dialog) {
                        (Some(tag), _) => {
                            let text = crate::tags::color_of(&tag)
                                .filter(|c| crate::tags::is_custom(c))
                                .unwrap_or_default();
                            w.dialog = Some(WindowDialog::TagColour { tag, text });
                        }
                        (None, Some(WindowDialog::NewTag { color, custom, .. })) => {
                            let text = if crate::tags::is_custom(color) {
                                color.clone()
                            } else {
                                String::new()
                            };
                            *custom = Some(text);
                        }
                        (None, _) => {}
                    }
                }
            }
            Message::TagColourInput(wid, typed) => {
                if let Some(w) = self.win_mut(wid) {
                    match &mut w.dialog {
                        Some(WindowDialog::TagColour { text, .. }) => *text = typed,
                        Some(WindowDialog::NewTag {
                            custom: Some(text), ..
                        }) => *text = typed,
                        _ => {}
                    }
                }
            }
            Message::TagColourPicked(wid, picked) => {
                let picked = meridian_toolkit::hex(picked);
                let Some(w) = self.win_mut(wid) else { return };
                match &mut w.dialog {
                    Some(WindowDialog::NewTag { color, custom, .. }) => {
                        *color = picked;
                        *custom = None;
                    }
                    Some(WindowDialog::TagColour { tag, .. }) => {
                        let tag = tag.clone();
                        w.dialog = None;
                        crate::tags::set_color(&tag, &picked);
                        self.reload_panes_in(&[]);
                    }
                    _ => {}
                }
            }
            Message::TagColourClosed(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    match &mut w.dialog {
                        Some(WindowDialog::NewTag { custom, .. }) => *custom = None,
                        _ => w.dialog = None,
                    }
                }
            }
            Message::OpenNewTag(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                    w.dialog = Some(WindowDialog::NewTag {
                        name: String::new(),
                        color: String::new(),
                        custom: None,
                    });
                }
            }
            Message::NewTagInput(wid, typed) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::NewTag { name, .. }) = &mut w.dialog
                {
                    *name = typed;
                }
            }
            Message::NewTagColour(wid, picked) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::NewTag { color, .. }) = &mut w.dialog
                {
                    *color = picked;
                }
            }
            Message::ConfirmNewTag(wid) => {
                let Some(w) = self.win_mut(wid) else { return };
                if let Some(WindowDialog::NewTag { name, color, .. }) = &w.dialog {
                    let name = name.trim();
                    if crate::tags::valid_name(name)
                        && !crate::tags::exists(name)
                        && !color.is_empty()
                    {
                        crate::tags::add(crate::tags::Tag {
                            name: name.to_owned(),
                            color: color.clone(),
                        });
                        w.dialog = None;
                    }
                }
            }
            Message::AskRemoveTag(wid, name) => {
                let (files, trashed) = crate::tags::carriers(&name);
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                    w.dialog = Some(WindowDialog::RemoveTag {
                        name,
                        carriers: files.len() + trashed.len(),
                    });
                }
            }
            Message::ConfirmRemoveTag(wid) => {
                let Some(w) = self.win_mut(wid) else { return };
                let Some(WindowDialog::RemoveTag { name, .. }) = w.dialog.take() else {
                    return;
                };
                self.retag(name, None);
            }
            Message::Retagged(old, new) => {
                crate::tags::retagged(&old, new.as_deref());
                if let Some(new) = new {
                    let (old, new) = (Location::Tag(old), Location::Tag(new));
                    for pane in self
                        .windows
                        .iter_mut()
                        .flat_map(|w| &mut w.tabs)
                        .flat_map(|t| &mut t.panes)
                    {
                        for location in std::iter::once(&mut pane.location).chain(&mut pane.history)
                        {
                            if *location == old {
                                location.clone_from(&new);
                            }
                        }
                    }
                }
                self.reload_panes_in(&[]);
            }
            Message::OpenRenamePlace(wid, place) => {
                let name = match &place {
                    NamedPlace::Tag(tag) => tag.clone(),
                    NamedPlace::Bookmark(location) => crate::bookmarks::load()
                        .into_iter()
                        .find(|(loc, _)| loc == location)
                        .and_then(|(_, label)| label)
                        .unwrap_or_default(),
                };
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                    w.dialog = Some(WindowDialog::RenamePlace { place, name });
                }
            }
            Message::RenamePlaceInput(wid, typed) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::RenamePlace { name, .. }) = &mut w.dialog
                {
                    *name = typed;
                }
            }
            Message::ConfirmRenamePlace(wid) => {
                let Some(w) = self.win_mut(wid) else { return };
                let Some(WindowDialog::RenamePlace { place, name }) = w.dialog.take() else {
                    return;
                };
                let name = name.trim().to_owned();
                match place {
                    NamedPlace::Bookmark(location) => {
                        crate::bookmarks::set_label(&location, (!name.is_empty()).then_some(name));
                    }
                    NamedPlace::Tag(old) => {
                        if name != old
                            && crate::tags::valid_name(&name)
                            && !crate::tags::exists(&name)
                        {
                            self.retag(old, Some(name));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Rewrite the files carrying `old` off the main thread, as renamed to `new` or with
    /// it taken off, then let the tag follow.
    fn retag(&self, old: String, new: Option<String>) {
        let (files, trashed) = crate::tags::carriers(&old);
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let (old, new) = blocking::unblock(move || {
                crate::tags::rewrite_files(&files, &trashed, &old, new.as_deref());
                (old, new)
            })
            .await;
            sender.send(Message::Retagged(old, new));
        })
        .detach();
    }

    fn load_pane(&mut self, win_id: WindowId, tab_idx: usize, pane_idx: usize) {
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
        let loaded = move |entries, error, finished| Message::FolderLoaded {
            win: win_id,
            tab: tab_idx,
            pane: pane_idx,
            generation,
            entries,
            error,
            finished,
        };
        let Some(dir) = location.as_path().map(Path::to_path_buf) else {
            meridian_loop::Task::start(async move {
                let listing = blocking::unblock(move || {
                    crate::folder::load(&location, show_hidden, sort_key, sort_reversed)
                })
                .await;
                sender.send(loaded(listing.entries, listing.error, true));
            })
            .detach();
            return;
        };
        let read_tags = crate::prefs::use_tags();
        let count_items = crate::prefs::counts_for(&location);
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
                            file_utils::sort_entries(
                                &mut chunk,
                                sort_key,
                                sort_reversed,
                                folders_first,
                            );
                            let _ = found.send_blocking(chunk);
                            handed = Instant::now();
                        }
                    },
                );
                file_utils::sort_entries(&mut held, sort_key, sort_reversed, folders_first);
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

    fn has_computer_page_open(&self) -> bool {
        self.windows.iter().any(|w| {
            w.tabs
                .iter()
                .any(|t| t.panes.iter().any(|p| p.location == Location::Computer))
        })
    }

    pub(super) fn refresh_devices_async(&mut self) {
        self.devices_generation = self.devices_generation.wrapping_add(1);
        if self.display.is_none() {
            return;
        }
        let generation = self.devices_generation;
        let read_remote_space = self.has_computer_page_open();
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let devs = disks::list_devices_async(read_remote_space).await;
            sender.send(Message::DevicesRefreshed(generation, devs));
        })
        .detach();
    }

    fn refresh_user_dirs_async(&self) {
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let changed = blocking::unblock(file_utils::refresh_user_dirs).await;
            if changed {
                sender.send(Message::Redraw);
            }
        })
        .detach();
    }

    fn refresh_trash_async(&self) {
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let full = blocking::unblock(crate::trash::is_full).await;
            sender.send(Message::TrashFullRefreshed(full));
        })
        .detach();
    }

    fn refresh_details_metadata(&mut self, win_id: WindowId) {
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

    /// What a pane's folder read handed over, when it is still the reading
    /// the pane waits for.
    #[expect(clippy::too_many_arguments, reason = "the message's fields")]
    fn folder_loaded(
        &mut self,
        win: WindowId,
        tab: usize,
        pane: usize,
        generation: u64,
        mut entries: Vec<FileEntry>,
        error: Option<String>,
        finished: bool,
    ) {
        let listed = self.win_mut(win).and_then(|w| {
            let p = w.tabs.get_mut(tab)?.panes.get_mut(pane)?;
            if p.load_gen != generation || !p.loading {
                return None;
            }
            let wanted = if p.listed {
                let mut wanted = p.selected_paths();
                wanted.extend(p.pending_select.iter().cloned());
                wanted
            } else {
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
            };
            for e in entries.iter_mut().filter(|e| e.thumbnail.is_none()) {
                if let Some((mtime, size, thumb)) = p.carried.get(&e.path)
                    && (*mtime, *size) == (crate::thumbnails::mtime_of(e), e.size)
                {
                    e.thumbnail = Some(thumb.clone());
                }
            }
            if !entries.is_empty() {
                let pane_entries = Rc::make_mut(&mut p.entries);
                if p.location.as_path().is_some() {
                    let current_sort = (p.sort_key, p.sort_reversed, crate::prefs::folders_first());
                    if p.load_sort != current_sort {
                        pane_entries.extend(entries);
                        file_utils::sort_entries(
                            pane_entries,
                            current_sort.0,
                            current_sort.1,
                            current_sort.2,
                        );
                        p.load_sort = current_sort;
                    } else {
                        file_utils::merge_sorted_entries(
                            pane_entries,
                            entries,
                            current_sort.0,
                            current_sort.1,
                            current_sort.2,
                        );
                    }
                } else {
                    pane_entries.extend(entries);
                }
            }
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
                self.sender.reveal(views::strip_end(win, pane));
            }
            if focus_files {
                self.focus_pane_files(win, pane);
            }
            if again {
                self.trigger_search(win, true);
            }
        }
    }

    /// What a pane's search found, when it is still the search the pane waits for.
    fn search_loaded(
        &mut self,
        win: WindowId,
        tab: usize,
        pane: usize,
        generation: u64,
        entries: Vec<FileEntry>,
        finished: bool,
    ) {
        let active = self.win_mut(win).is_some_and(|w| {
            let is_active = w.active_tab == tab && w.tab().active_pane == pane;
            let Some(p) = w.tabs.get_mut(tab).and_then(|t| t.panes.get_mut(pane)) else {
                return false;
            };
            if !p.search_open || p.search_gen != generation {
                return false;
            }
            let kept = p.selected_paths();
            let results = Rc::make_mut(p.search_results.get_or_insert_with(|| Rc::new(Vec::new())));
            let folders_first = crate::prefs::folders_first();
            crate::search::merge_results(
                results,
                entries,
                p.location.as_path(),
                &p.search,
                p.sort_key,
                p.sort_reversed,
                folders_first,
            );
            if finished {
                p.searching = false;
            }
            p.select_paths(&kept);
            // The first result is chosen until another is, so Return opens it.
            p.sync_search_cursor();
            is_active
        });
        if active {
            self.refresh_details_metadata(win);
        }
    }

    /// Takes out of the results a pane brought back what has gone since.
    fn prune_search(&self, win: WindowId, tab: usize, pane: usize) {
        let Some((generation, results)) = self
            .win(win)
            .and_then(|w| w.tabs.get(tab)?.panes.get(pane))
            .and_then(|p| Some((p.search_gen, p.search_results.as_ref()?)))
        else {
            return;
        };
        let paths: Vec<PathBuf> = results.iter().map(|e| e.path.clone()).collect();
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let gone: Vec<PathBuf> = blocking::unblock(move || {
                paths
                    .into_iter()
                    .filter(|p| {
                        p.symlink_metadata()
                            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                    })
                    .collect()
            })
            .await;
            if !gone.is_empty() {
                sender.send(Message::SearchGone {
                    win,
                    tab,
                    pane,
                    generation,
                    gone,
                });
            }
        })
        .detach();
    }

    /// Searches the active pane for its words and filters after a pause;
    /// with `keep`, the results it shows stay and what it finds joins them.
    fn trigger_search(&mut self, win_id: WindowId, keep: bool) {
        let Some(w) = self.win_mut(win_id) else {
            return;
        };
        let (tab, pane_idx) = (w.active_tab, w.tab().active_pane);
        let pane = w.pane_mut();
        let mut query = pane.search.clone();
        query.show_hidden = pane.show_hidden;
        query.recursive = crate::prefs::recursive_search_for(&pane.location);
        if query.is_empty() {
            pane.end_search();
            return;
        }
        pane.stop_search();
        pane.search_cancel = crate::search::CancelGuard::new();
        if !keep {
            pane.search_results = Some(Rc::new(Vec::new()));
        }
        let generation = pane.search_gen;
        let Some(root) = pane.location.as_path().map(Path::to_path_buf) else {
            // A list (favorites, tags, recent files, the trash): searched
            // among what it lists.
            let hits = (pane.entries.iter())
                .filter(|e| query.matches_name(e))
                .cloned()
                .collect();
            self.search_loaded(win_id, tab, pane_idx, generation, hits, true);
            return;
        };
        pane.searching = true;
        let cancel = pane.search_cancel.flag();
        let sender = self.sender.clone();
        crate::search::start(root, query, cancel, move |entries, finished| {
            sender.send(Message::SearchLoaded {
                win: win_id,
                tab,
                pane: pane_idx,
                generation,
                entries,
                finished,
            });
        });
    }

    fn reload_panes_in(&mut self, dirs: &[PathBuf]) {
        self.refresh_trash_async();
        let _ = self.reload_matching_panes(dirs);
    }

    /// Reloads matching panes in active tabs and marks matching background-tab
    /// panes stale for lazy reload on selection. Returns whether any visible
    /// pane or strip column was reloaded.
    fn reload_matching_panes(&mut self, dirs: &[PathBuf]) -> bool {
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

    /// Reads the picture the preview over `wid` shows ahead of drawing it, which then
    /// shows the card if it has not shown yet; a preview with no picture shows at once.
    fn read_preview_picture(&mut self, wid: WindowId) {
        let display = self.display.clone();
        let sender = self.sender.clone();
        let Some(w) = self.win_mut(wid) else {
            return;
        };
        let Some(WindowDialog::Preview(preview)) = &mut w.dialog else {
            return;
        };
        let (Some(path), Some(display)) = (preview.to_read(), display) else {
            preview.picture_read = true;
            preview.revealed = true;
            return;
        };
        preview.picture_read = false;
        let generation = preview.generation;
        let read = path.clone();
        let kept = display.read_picture(&path, move |_| {
            sender.send(Message::PreviewPictureRead {
                win: wid,
                generation,
                path: read,
            });
        });
        preview.reading = Some(preview::Reading::new(kept));
    }

    fn activate_entry(&mut self, win_id: WindowId, pane_idx: usize, entry: FileEntry) {
        if let Some(target) = entry.target_location() {
            self.navigate_pane(win_id, pane_idx, target);
            return;
        }
        if entry.target_uri.is_some() {
            return;
        }
        if entry.is_dir {
            self.navigate_pane(win_id, pane_idx, Location::Path(entry.path));
            return;
        }
        if entry.is_launchable_program() {
            self.run_program(win_id, entry);
            return;
        }
        let sender = self.sender.clone();
        file_utils::open_with_default_async(entry.path, entry.mime_type, move |err| {
            sender.send(Message::ShowToast(win_id, err));
        });
    }

    /// Runs `entry`, a program or a launcher; one not marked as a program yet is run
    /// once the user trusts it. A launcher is no exception: nothing downloaded, sent or
    /// unpacked comes marked, and a launcher among those runs whatever it names.
    fn run_program(&mut self, win_id: WindowId, entry: FileEntry) {
        if !crate::disks::is_local_path(&entry.path) {
            self.toast(win_id, tr!("cannot-run-remote-program"), None);
            return;
        }
        if entry.is_executable {
            if let Err(e) = file_utils::run_program(&entry.path) {
                self.toast(win_id, e, None);
            }
        } else if let Some(w) = self.win_mut(win_id) {
            let runs = file_utils::launcher_command(&entry.path);
            w.dialog = Some(WindowDialog::TrustExecutable {
                path: entry.path,
                name: entry.display_name,
                runs,
            });
        }
    }

    /// Opens each folder of the selection in a tab of its own, or a window.
    fn open_selected_folders(&mut self, wid: WindowId, windows: bool) {
        let (is_desktop, targets): (bool, Vec<Location>) = self
            .win_mut(wid)
            .map(|w| {
                w.context_menu = None;
                let targets = w
                    .pane()
                    .selected_entries()
                    .iter()
                    .filter_map(|e| e.target_location())
                    .collect();
                (w.kind == WindowKind::Desktop, targets)
            })
            .unwrap_or_default();
        if is_desktop {
            for target in targets {
                desktop::open_in_files(&target);
            }
            return;
        }
        for target in targets {
            let location = Some(target);
            self.sender.send(if windows {
                Message::NewWindow(location)
            } else {
                Message::NewTab(wid, location)
            });
        }
    }

    fn read_clipboard(&mut self, wid: WindowId, pasting: Pasting) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        if let Some(display) = &self.display {
            let sender = self.sender.clone();
            display.read_clipboard_files(move |files| {
                sender.send(Message::ClipboardFilesReady(wid, pasting, files));
            });
        }
    }

    /// Keeps where the desktop's icons stand, once its files are read.
    fn keep_desktop_places(&mut self) {
        let Some(id) = self.desktop.as_ref().map(|desktop| desktop.win) else {
            return;
        };
        let entries = match self.win(id) {
            Some(w) if !w.pane().loading => w.pane().visible_entries().to_vec(),
            _ => return,
        };
        if let Some(desktop) = &mut self.desktop {
            desktop.keep_places(&entries);
        }
    }

    fn close_menu(&mut self, win_id: WindowId) {
        if let Some(w) = self.win_mut(win_id) {
            w.context_menu = None;
        }
    }

    fn focus_pane_files(&self, win_id: WindowId, pane_idx: usize) {
        let Some(pane) = self.win(win_id).and_then(|w| w.tab().panes.get(pane_idx)) else {
            return;
        };
        if pane.location == Location::Computer || pane.visible_entries().is_empty() {
            self.sender.focus(views::pane_focus_key(win_id, pane_idx));
            return;
        }
        match pane.view_mode {
            ViewMode::Grid | ViewMode::Columns => {
                self.sender.focus(views::pane_focus_key(win_id, pane_idx));
            }
            ViewMode::List => {
                let entries = pane.visible_entries();
                let target = pane
                    .cursor
                    .as_ref()
                    .filter(|c| entries.iter().any(|e| &e.path == *c))
                    .cloned()
                    .or_else(|| {
                        #[expect(clippy::cast_precision_loss, reason = "clamped icon size")]
                        let icon_size = pane.list_zoom.clamp(16, 64) as f32;
                        let pitch = views::list_row_height(icon_size) + views::list_row_spacing();
                        let first_visible = ((pane.list_scroll_y / pitch).ceil().max(0.0) as usize)
                            .min(entries.len().saturating_sub(1));
                        entries.get(first_visible).map(|e| e.path.clone())
                    });
                if let Some(path) = target {
                    self.sender
                        .focus(views::list_row_key(win_id, pane_idx, &path));
                } else {
                    self.sender.focus(views::list_table_key(
                        pane.id,
                        pane.listed_at.clone(),
                        pane.search_results.is_some(),
                    ));
                }
            }
        }
    }

    fn navigate_pane(&mut self, win_id: WindowId, pane_idx: usize, loc: Location) {
        if self
            .win(win_id)
            .is_some_and(|w| w.kind == WindowKind::Desktop)
        {
            desktop::open_in_files(&loc);
            return;
        }
        let Some((tab_idx, closed_search)) = self.win_mut(win_id).map(|w| {
            let ti = w.active_tab;
            let mut closed_search = false;
            if let Some(tab) = w.tabs.get_mut(ti)
                && let Some(pane) = tab.panes.get_mut(pane_idx)
            {
                if pane.location == loc && pane.search_open {
                    pane.end_search();
                    pane.search_open = false;
                    pane.search = crate::search::SearchQuery::default();
                    closed_search = true;
                } else {
                    pane.push_location(loc);
                }
            }
            w.context_menu = None;
            (ti, closed_search)
        }) else {
            return;
        };
        if closed_search {
            self.refresh_details_metadata(win_id);
            self.focus_pane_files(win_id, pane_idx);
            return;
        }
        self.load_pane(win_id, tab_idx, pane_idx);
    }

    fn reveal_in_pane(
        &mut self,
        win_id: WindowId,
        pane_idx: usize,
        folder: PathBuf,
        files: Vec<PathBuf>,
    ) {
        let loc = Location::Path(folder);
        if self
            .win(win_id)
            .is_some_and(|w| w.kind == WindowKind::Desktop)
        {
            desktop::open_in_files(&loc);
            return;
        }
        let needs_hidden = files.iter().any(|p| is_hidden_path(p));
        let Some((tab_idx, needs_load)) = self.win_mut(win_id).map(|w| {
            let ti = w.active_tab;
            w.context_menu = None;
            let Some(pane) = w.tabs.get_mut(ti).and_then(|t| t.panes.get_mut(pane_idx)) else {
                return (ti, false);
            };
            let needs_load = if pane.location == loc {
                pane.record_search_step();
                pane.reveal_here(files, needs_hidden)
            } else {
                pane.push_location(loc);
                if needs_hidden {
                    pane.show_hidden = true;
                }
                pane.show_once_read(files);
                true
            };
            (ti, needs_load)
        }) else {
            return;
        };
        if needs_load {
            self.load_pane(win_id, tab_idx, pane_idx);
        } else {
            self.refresh_details_metadata(win_id);
            self.focus_pane_files(win_id, pane_idx);
        }
    }

    fn open_strip_menu(&mut self, target: StripMenuTarget) {
        let loc = Location::Path(target.dir.clone());
        let (needs_nav, cached) = self
            .win(target.win)
            .and_then(|w| w.tab().panes.get(target.pane))
            .map(|pane| {
                let cached = pane
                    .strip
                    .iter()
                    .chain(&pane.strip_next)
                    .find(|col| col.dir == target.dir)
                    .and_then(|col| col.entries.clone());
                (pane.location != loc, cached)
            })
            .unwrap_or((false, None));
        if needs_nav {
            self.navigate_pane(target.win, target.pane, loc);
        }
        let Some(w) = self.win_mut(target.win) else {
            return;
        };
        w.tab_mut().active_pane = target.pane;
        let pane = w.pane_mut();
        if needs_nav && let Some(entries) = cached {
            pane.entries = entries;
            pane.loading = false;
        }
        if let Some(path) = target.item {
            pane.select_paths(std::slice::from_ref(&path));
            pane.cursor = Some(path.clone());
            if needs_nav {
                pane.show_once_read(vec![path.clone()]);
            }
            w.context_menu = Some(ContextMenu::Item {
                at: target.at,
                paths: vec![path],
                by_finger: target.by_finger,
            });
        } else {
            w.context_menu = Some(ContextMenu::Background {
                at: target.at,
                dir: Some(target.dir),
            });
        }
    }

    fn resort_pane(&mut self, win_id: WindowId) {
        let folders_first = crate::prefs::folders_first();
        if let Some(w) = self.win_mut(win_id) {
            let pane = w.pane_mut();
            let selected = pane.selected_paths();
            file_utils::sort_entries(
                Rc::make_mut(&mut pane.entries).as_mut_slice(),
                pane.sort_key,
                pane.sort_reversed,
                folders_first,
            );
            pane.load_sort = (pane.sort_key, pane.sort_reversed, folders_first);
            if let Some(res) = &mut pane.search_results {
                crate::search::sort_results(
                    Rc::make_mut(res).as_mut_slice(),
                    pane.location.as_path(),
                    &pane.search,
                    pane.sort_key,
                    pane.sort_reversed,
                    folders_first,
                );
            }
            for children in pane.expanded_children.values_mut() {
                file_utils::sort_entries(
                    children,
                    pane.sort_key,
                    pane.sort_reversed,
                    folders_first,
                );
            }
            pane.relist_tree();
            pane.select_paths(&selected);
            if crate::prefs::remember_view() {
                crate::prefs::set_remembered_view(
                    &pane.location.to_uri(),
                    pane.view_mode,
                    pane.sort_key,
                    pane.sort_reversed,
                );
            }
        }
    }

    fn watched_dirs(&self) -> BTreeSet<PathBuf> {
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

    fn sync_watched_dirs(&mut self) {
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

    /// Keeps each pane's Columns view on the path to its folder and on the
    /// folder chosen in it, reading the folders it has not read yet.
    fn follow_strips(&mut self) {
        let (mut reads, mut nexts, mut moved) = (Vec::new(), Vec::new(), Vec::new());
        for w in &mut self.windows {
            let (wid, active) = (w.id, w.active_tab);
            for (ti, tab) in w.tabs.iter_mut().enumerate() {
                for (pi, pane) in tab.panes.iter_mut().enumerate() {
                    let chain = pane.strip_chain();
                    let kept = pane
                        .strip
                        .iter()
                        .zip(&chain)
                        .take_while(|(column, dir)| &column.dir == *dir)
                        .count();
                    let mut changed = kept != pane.strip.len() || kept != chain.len();
                    pane.strip.truncate(kept);
                    for dir in &chain[kept..] {
                        reads.push((wid, dir.clone(), pane.show_hidden));
                        pane.strip.push(StripColumn {
                            dir: dir.clone(),
                            entries: None,
                        });
                    }
                    let next = pane.strip_next_dir();
                    if next.as_ref() != pane.strip_next.as_ref().map(|column| &column.dir) {
                        changed = true;
                        pane.strip_next = next.map(|dir| {
                            nexts.push((wid, dir.clone()));
                            StripColumn { dir, entries: None }
                        });
                    }
                    if changed && ti == active && pane.view_mode == ViewMode::Columns {
                        moved.push((wid, pi));
                    }
                }
            }
        }
        for (wid, dir, hidden) in reads {
            self.read_strip_column(wid, dir, hidden);
        }
        for (wid, dir) in nexts {
            let sender = self.sender.clone();
            meridian_loop::Task::start(async move {
                meridian_loop::sleep(STRIP_NEXT_WAIT).await;
                sender.send(Message::StripNextDue(wid, dir));
            })
            .detach();
        }
        for (wid, pi) in moved {
            self.sender.reveal(views::strip_end(wid, pi));
        }
    }

    /// Reads `dir` for the Columns view in the order it opens in.
    fn read_strip_column(&self, wid: WindowId, dir: PathBuf, hidden: bool) {
        let views = crate::prefs::views();
        let (key, reversed) = crate::prefs::remember_view()
            .then(|| crate::prefs::remembered_view(&Location::Path(dir.clone()).to_uri()))
            .flatten()
            .map_or(
                (views.sort_key, views.sort_reversed),
                |(_, key, reversed)| (key, reversed),
            );
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let location = Location::Path(dir.clone());
            let listing =
                blocking::unblock(move || crate::folder::load(&location, hidden, key, reversed))
                    .await;
            sender.send(Message::StripLoaded {
                win: wid,
                dir,
                entries: listing.entries,
            });
        })
        .detach();
    }
}

impl SpiralApp {
    fn drop_files_on_desktop(
        &mut self,
        wid: WindowId,
        dest: &Location,
        uris: &[String],
        at: (f32, f32),
    ) {
        if !self
            .desktop
            .as_ref()
            .is_some_and(|desktop| desktop.win == wid)
        {
            return;
        }
        let Location::Path(dir) = dest else {
            return;
        };
        if self.win(wid).and_then(|w| w.pane().location.as_path()) != Some(dir.as_path()) {
            return;
        }
        let own: Vec<String> = uris
            .iter()
            .filter_map(|uri| path_of_uri(uri))
            .filter(|path| path.parent() == Some(dir.as_path()))
            .filter_map(|path| Some(path.file_name()?.to_string_lossy().into_owned()))
            .collect();
        if !own.is_empty() {
            let dragged_selected = self.win(wid).is_some_and(|w| {
                let selected = w.pane().selected_entries();
                own.iter()
                    .any(|name| selected.iter().any(|entry| entry.name == *name))
            });
            self.move_desktop_icons(own, at, dragged_selected);
        }
        let coming: Vec<String> = uris
            .iter()
            .filter_map(|uri| path_of_uri(uri))
            .filter(|path| path.parent() != Some(dir.as_path()) && path != dir)
            .filter_map(|path| Some(path.file_name()?.to_string_lossy().into_owned()))
            .collect();
        if let Some(desktop) = &mut self.desktop
            && let Some(on) = desktop.on.clone()
            && !coming.is_empty()
        {
            desktop.expect(coming, on, at);
        }
    }

    fn apply_drop_files(&mut self, dropped: Dropped) {
        let Dropped {
            win: wid,
            dest,
            uris,
            action,
            at,
        } = dropped;
        self.drop_files_on_desktop(wid, &dest, &uris, at);
        let files = uris.iter().filter_map(|u| path_of_uri(u));
        match dest {
            // Trashed whichever way they were dragged.
            Location::Trash => {
                self.trash_or_confirm_delete(wid, files.collect());
            }
            Location::Path(dest) => {
                let sources: Vec<PathBuf> = files
                    .filter(|p| p != &dest && p.parent() != Some(dest.as_path()))
                    .collect();
                if sources.is_empty() {
                    return;
                }
                match action {
                    DropAction::Copy => self.drop_as(wid, dest, sources, DropChoice::Copy),
                    DropAction::Move => self.drop_as(wid, dest, sources, DropChoice::Move),
                    DropAction::Ask => {
                        self.drop_check_gen += 1;
                        let check_gen = self.drop_check_gen;
                        let to_check = sources.clone();
                        if let Some(w) = self.win_mut(wid) {
                            w.context_menu = Some(ContextMenu::Drop {
                                at,
                                dest,
                                sources,
                                movable: false,
                                check_gen,
                            });
                        }
                        let sender = self.sender.clone();
                        meridian_loop::Task::start(async move {
                            let movable = blocking::unblock(move || {
                                to_check.iter().all(|source| {
                                    source.parent().is_some_and(|parent| {
                                        rustix::fs::access(parent, rustix::fs::Access::WRITE_OK)
                                            .is_ok()
                                    })
                                })
                            })
                            .await;
                            sender.send(Message::DropMovableChecked(wid, check_gen, movable));
                        })
                        .detach();
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn open_multi_properties(&mut self, wid: WindowId, selected: Vec<FileEntry>) {
        self.props_generation += 1;
        let summary_gen = self.props_generation;
        let paths: Vec<(PathBuf, bool, u64)> = selected
            .iter()
            .map(|e| (e.path.clone(), e.is_dir, e.size))
            .collect();
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            w.dialog = Some(WindowDialog::MultiProperties {
                entries: selected,
                summary: None,
                summary_gen,
            });
        }
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let (bytes, count) = blocking::unblock(move || {
                let mut total_bytes = 0u64;
                let mut total_items = 0usize;
                for (path, is_dir, size) in paths {
                    if is_dir {
                        let (b, c) = dir_size(&path);
                        total_bytes = total_bytes.saturating_add(b);
                        total_items = total_items.saturating_add(c);
                    } else {
                        total_bytes = total_bytes.saturating_add(size);
                        total_items = total_items.saturating_add(1);
                    }
                }
                (total_bytes, total_items)
            })
            .await;
            sender.send(Message::PropertiesSummaryReady(
                wid,
                summary_gen,
                bytes,
                count,
            ));
        })
        .detach();
    }

    fn spawn_single_properties_tasks(&self, wid: WindowId, summary_gen: u64, entry: FileEntry) {
        let sender = self.sender.clone();
        let path = entry.path.clone();
        if entry.is_dir {
            let (sizing, disk_sender) = (path.clone(), sender.clone());
            meridian_loop::Task::start(async move {
                let (bytes, count) = blocking::unblock(move || dir_size(&sizing)).await;
                sender.send(Message::PropertiesSummaryReady(
                    wid,
                    summary_gen,
                    bytes,
                    count,
                ));
            })
            .detach();
            meridian_loop::Task::start(async move {
                let on = path.clone();
                let facts = blocking::unblock(move || crate::disks::disk_facts(&on)).await;
                disk_sender.send(Message::PropertiesDiskReady(wid, path, facts));
            })
            .detach();
        } else {
            meridian_loop::Task::start(async move {
                let facts = crate::metadata::read(&entry).await;
                sender.send(Message::DetailsFactsReady {
                    win: wid,
                    path,
                    facts,
                });
            })
            .detach();
        }
    }

    fn open_properties(&mut self, wid: WindowId, explicit: Option<Box<FileEntry>>) {
        if explicit.is_none()
            && let Some(selected) = self.win(wid).map(|w| {
                w.pane()
                    .selected_entries()
                    .into_iter()
                    .cloned()
                    .collect::<Vec<_>>()
            })
            && selected.len() > 1
        {
            self.open_multi_properties(wid, selected);
            return;
        }
        let entry = explicit.map(|e| *e).or_else(|| {
            self.win(wid)?
                .pane()
                .selected_entries()
                .first()
                .copied()
                .cloned()
        });
        let Some(entry) = entry else {
            if let Some(path) = self
                .win(wid)
                .and_then(|w| w.pane().location.as_path().map(Path::to_path_buf))
            {
                self.open_properties_for_path(wid, path);
            }
            return;
        };
        self.open_single_properties(wid, entry);
    }

    fn open_properties_for_path(&mut self, wid: WindowId, path: PathBuf) {
        self.props_open_gen += 1;
        let gen_id = self.props_open_gen;
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let entry = blocking::unblock(move || file_utils::inspect_path(&path, false)).await;
            sender.send(Message::PropertiesTargetLoaded(
                wid,
                gen_id,
                entry.map(Box::new),
            ));
        })
        .detach();
    }

    fn open_single_properties(&mut self, wid: WindowId, mut entry: FileEntry) {
        self.thumbnails.attach_to(&mut entry);
        self.props_generation += 1;
        let summary_gen = self.props_generation;
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            w.dialog = Some(WindowDialog::Properties {
                mode: entry.mode,
                entry: entry.clone(),
                page: 0,
                facts: None,
                dir_summary: None,
                enclosed: None,
                disk: entry.is_dir.then_some(DiskPage::Reading),
                summary_gen,
            });
        }
        self.spawn_single_properties_tasks(wid, summary_gen, entry);
    }

    fn apply_desktop_output_message(
        desktop: &mut Desktop,
        entries: &[FileEntry],
        output: &str,
        message: &Message,
        pressed_unchosen: bool,
        dragging_chosen_files: bool,
    ) -> (Vec<String>, Option<Vec<usize>>) {
        let mut places_opened = Vec::new();
        let mut all_shown = None;
        desktop.on = Some(output.to_owned());
        match message {
            Message::ItemClick(_, _, idx, keys) => {
                desktop.cursor = entries
                    .get(*idx)
                    .map(|entry| Place::File(entry.name.clone()));
                if !keys.control && !keys.shift {
                    desktop.chosen.clear();
                }
            }
            Message::ClearSelection(_) => desktop.chosen.clear(),
            Message::OpenItemMenu(..) if pressed_unchosen => desktop.chosen.clear(),
            Message::DragBegan(_, at, _) => {
                desktop.grabbed = Some((output.to_owned(), *at));
                if dragging_chosen_files {
                    desktop.dragging_specials = desktop.chosen.clone();
                }
            }
            Message::OpenSelected(_) => {
                places_opened = desktop
                    .specials
                    .iter()
                    .filter(|special| desktop.chosen.contains(&special.id))
                    .map(|special| special.id.clone())
                    .collect();
            }
            Message::SelectAll(_) => {
                let (files, places) = desktop.shown_on(entries, output);
                desktop.chosen = places.into_iter().collect();
                all_shown = Some(files);
            }
            _ => {}
        }
        (places_opened, all_shown)
    }

    fn dispatch_desktop_on(&mut self, output: String, message: Message) {
        let Some(mut desktop) = self.desktop.take() else {
            return self.handle(message);
        };
        let wid = desktop.win;
        let entries = self
            .win(wid)
            .map_or(&[][..], |w| w.pane().visible_entries());
        let pressed_unchosen = match &message {
            Message::OpenItemMenu(_, _, idx, ..) => self
                .win(wid)
                .is_some_and(|w| !w.pane().selection.is_chosen(*idx)),
            _ => false,
        };
        let dragging_chosen_files = match &message {
            Message::DragBegan(_, _, uris) => self.win(wid).is_some_and(|w| {
                let pane = w.pane();
                pane.selection.chosen().any(|idx| {
                    entries
                        .get(idx)
                        .is_some_and(|e| uris.iter().any(|u| u == &e.uri()))
                })
            }),
            _ => false,
        };
        let (places_opened, all_shown) = Self::apply_desktop_output_message(
            &mut desktop,
            entries,
            &output,
            &message,
            pressed_unchosen,
            dragging_chosen_files,
        );
        self.desktop = Some(desktop);
        if let Some(files) = all_shown {
            if let Some(w) = self.win_mut(wid) {
                w.context_menu = None;
                let selection = w.pane_mut().selection_mut();
                selection.clear();
                for idx in files {
                    selection.press(idx, ctrl_held());
                }
            }
            self.refresh_details_metadata(wid);
            return;
        }
        for id in places_opened {
            self.activate_desktop_special(wid, &id);
        }
        self.handle(message);
    }

    fn resolve_desktop_context_menu(
        desktop: &Desktop,
        at: (f32, f32),
        paths: Vec<PathBuf>,
        dir: Option<PathBuf>,
    ) -> ContextMenu {
        if !paths.is_empty() {
            return ContextMenu::Item {
                at,
                paths,
                by_finger: false,
            };
        }
        if !desktop.chosen.is_empty() {
            let picked = desktop
                .cursor
                .as_ref()
                .and_then(|place| match place {
                    Place::Special(id) if desktop.chosen.contains(id) => Some(id.as_str()),
                    _ => None,
                })
                .or_else(|| desktop.chosen.iter().next().map(String::as_str));
            if let Some(special) = picked.and_then(|id| {
                desktop
                    .specials
                    .iter()
                    .find(|special| special.id == id)
                    .cloned()
            }) {
                return ContextMenu::DesktopPlace {
                    at,
                    special: Box::new(special),
                };
            }
        }
        ContextMenu::Background { at, dir }
    }

    fn open_desktop_context_menu_from_key(&mut self, wid: WindowId) {
        let Some((entries, paths, dir)) = self.win(wid).map(|w| {
            let pane = w.pane();
            (
                pane.visible_entries().to_vec(),
                pane.selected_paths(),
                pane.location.as_path().map(Path::to_path_buf),
            )
        }) else {
            return;
        };
        let Some(desktop) = &self.desktop else {
            return;
        };
        let has_selection = !paths.is_empty() || !desktop.chosen.is_empty();
        let Some(at) = desktop.menu_anchor(&entries, has_selection) else {
            return;
        };
        let menu = Self::resolve_desktop_context_menu(desktop, at, paths, dir);
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = Some(menu);
        }
    }

    fn desktop_window_surfaces(&self, win: &WindowState, clock_24h: bool) -> Vec<Surface<Message>> {
        let wid = win.id;
        let asking = self
            .asking
            .front()
            .filter(|_| self.asking_window() == Some(wid));
        let preview_size = self.desktop.as_ref().and_then(|d| d.preview_size);
        let (over, toast, cards) = dialogs::desktop_parts(
            win,
            asking,
            &self.devices,
            self.trash_full,
            preview_size,
            clock_24h,
        );
        let marks = views::FileMarks {
            cut: &self.cut,
            dragging: &self.dragging,
            thumbnails: &self.thumbnails,
            clock_24h,
        };
        let mut surfaces = self
            .desktop
            .as_ref()
            .map(|desktop| desktop.surfaces(win, over, marks))
            .unwrap_or_default();
        if let Some(toast) = toast
            && let Some(desktop) = &self.desktop
            && let Some(surface) = desktop.toast_surface(toast)
        {
            surfaces.push(surface);
        }
        surfaces.extend(
            cards
                .into_iter()
                .enumerate()
                .map(|(at, card)| desktop::card_window(wid, at, card)),
        );
        surfaces
    }

    fn window_app_menu(&self, win: &WindowState) -> Vec<Vec<MenuItem<Message>>> {
        let wid = win.id;
        vec![
            vec![
                MenuItem::new(tr!("new-window"), Message::NewWindow(None)),
                MenuItem::new(tr!("new-tab"), Message::NewTab(wid, None)),
                MenuItem::new(tr!("show-all-tabs"), Message::OpenTabOverview(wid)),
                MenuItem::new(tr!("restore-closed-tab"), Message::RestoreClosedTab(wid))
                    .enabled(!win.closed_tabs.is_empty()),
            ],
            vec![
                MenuItem::new(tr!("undo"), Message::Undo(wid)).enabled(self.jobs.can_undo()),
                MenuItem::new(tr!("redo"), Message::Redo(wid)).enabled(self.jobs.can_redo()),
            ],
            vec![MenuItem::new(
                tr!("preferences"),
                Message::OpenPreferences(wid),
            )],
        ]
    }

    fn file_window_body(&self, win: &WindowState) -> Body<Message> {
        let (wid, narrow) = (win.id, win.narrow);
        let taking_tab = self.tab_drag.is_some_and(|drag| drag.detached != Some(wid));
        let dragged_tab = self
            .tab_drag
            .filter(|drag| drag.at.0 == wid && drag.detached != Some(wid))
            .map(|drag| drag.at.1);
        let marks = views::FileMarks {
            cut: &self.cut,
            dragging: &self.dragging,
            thumbnails: &self.thumbnails,
            clock_24h: self.clock_24h,
        };
        let chrome = views::PaneChrome {
            top: meridian_toolkit::toolbar_height(self.corner_scale),
            bottom: if toolbar::has_selection_action_pill(win.pane()) {
                views::SELECTION_PILL_CLEARANCE
            } else {
                0.0
            },
        };
        let tab_drag = views::TabStripDrag {
            taking: taking_tab,
            dragged: dragged_tab,
        };
        let content = views::build_content(
            win,
            &self.devices,
            &self.busy_devices,
            narrow,
            marks,
            chrome,
            tab_drag,
        );
        let tab = win.tab();
        let visible_panes = if tab.panes.len() > 1 && !narrow {
            tab.panes.as_slice()
        } else {
            std::slice::from_ref(tab.pane())
        };
        let all_panes_have_top_banner = visible_panes.iter().all(|pane| {
            pane.location == Location::Network
                || (pane.location == Location::Trash && !pane.entries.is_empty())
        });
        let mut raw_page = Page::new(content).under_toolbar().key("files");
        if all_panes_have_top_banner {
            raw_page = raw_page.scrolled_past_top(false);
        }
        let page = toolbar::decorate(raw_page, win, &self.jobs, narrow);
        let asking = self
            .asking
            .front()
            .filter(|_| self.asking_window() == Some(wid));
        let overlays =
            dialogs::overlays(win, asking, &self.devices, self.trash_full, self.clock_24h);
        let sidebar_drag = self.sidebar_drag.as_ref().filter(|d| d.win == wid);
        let sidebar_view = sidebar::build(
            win,
            &self.devices,
            &self.busy_devices,
            &self.jobs,
            self.trash_full,
            sidebar_drag,
        );
        let details_view = if win.details_visible {
            details::build(win, &self.thumbnails, self.clock_24h)
        } else {
            meridian_toolkit::empty()
        };
        window_shortcuts(
            Body::sidebar(sidebar_view, page)
                .info(details_view)
                .info_open(win.details_visible, Message::ToggleDetails(wid))
                .menu(self.window_app_menu(win))
                .on_close(Message::CloseWindow(wid))
                .on_window_change(move |geom| Message::WindowChanged {
                    win: wid,
                    width: geom.width,
                    height: geom.height,
                    maximized: geom.state.maximized,
                    active: geom.state.active,
                }),
            win,
        )
        .over(overlays)
    }

    fn file_extra_window(&self, win: &WindowState, wp: (u32, u32, bool)) -> ExtraWindow<Message> {
        let wid = win.id;
        let title = format!("{} — Spiral", win.pane().location.display_name());
        let body = self.file_window_body(win);
        let options = WindowOptions::new()
            .title(&title)
            .app_id(APP_ID)
            .size(wp.0, wp.1)
            .min_size(360, 348)
            .maximized(wp.2);
        let clock_24h = self.clock_24h;
        let corner_scale = self.corner_scale;
        let sender = self.sender.clone();
        ExtraWindow::new(("spiral-win", wid.0), title, move |cx| {
            if cx.clock_24h() != clock_24h {
                sender.send(Message::ClockFormatChanged(cx.clock_24h()));
            }
            if (cx.style().corner_scale - corner_scale).abs() > 1e-4 {
                sender.send(Message::CornerScaleChanged(cx.style().corner_scale));
            }
            body
        })
        .independent()
        .options(options)
    }

    fn sync_narrow_split_tabs(tabs: &mut [TabState], was_narrow: bool, narrow: bool) -> bool {
        let mut switched = false;
        if !was_narrow && narrow {
            for tab in tabs.iter_mut().filter(|t| t.panes.len() > 1) {
                tab.narrow_restore_pane = Some(tab.active_pane);
                if tab.active_pane != 0 {
                    tab.pane_mut().cancel_location_edit();
                    tab.active_pane = 0;
                    switched = true;
                }
            }
        } else if was_narrow && !narrow {
            for tab in tabs {
                if let Some(prev) = tab.narrow_restore_pane.take()
                    && prev < tab.panes.len()
                    && tab.active_pane != prev
                {
                    tab.pane_mut().cancel_location_edit();
                    tab.active_pane = prev;
                    switched = true;
                }
            }
        }
        switched
    }

    fn on_window_changed(
        &mut self,
        wid: WindowId,
        width: f32,
        height: f32,
        maximized: bool,
        active: bool,
    ) -> bool {
        let mut save_maximized = None;
        let mut needs_redraw = false;
        let mut mark_active = false;
        let mut pane_switched = false;
        if let Some(w) = self.win_mut(wid) {
            let prev_narrow = w.narrow;
            w.window_size = Some((width, height));
            w.narrow = width < 600.0;
            pane_switched = Self::sync_narrow_split_tabs(&mut w.tabs, prev_narrow, w.narrow);
            needs_redraw = w.narrow != prev_narrow || w.dialog.is_some();
            if w.kind == WindowKind::Window {
                mark_active = active;
                if w.maximized != maximized {
                    w.maximized = maximized;
                    save_maximized = Some(maximized);
                }
                if !w.maximized {
                    let w_px = width.round().max(0.0) as u32;
                    let h_px = height.round().max(0.0) as u32;
                    if w_px >= 360 && h_px >= 348 {
                        w.last_size = Some((w_px, h_px));
                    }
                }
            }
        }
        if pane_switched {
            self.refresh_details_metadata(wid);
        }
        if mark_active {
            self.active_window = Some(wid);
        }
        if let Some(maximized) = save_maximized {
            crate::prefs::change_window(move |wp| wp.maximized = maximized);
        }
        needs_redraw
    }

    fn on_toggle_details(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.details_visible = !w.details_visible;
            let info = w.details_visible;
            crate::prefs::change_window(move |wp| wp.details_visible = info);
        }
        self.refresh_details_metadata(wid);
    }

    fn on_quit(&mut self) {
        if let Some(wid) = self
            .windows
            .iter()
            .rev()
            .find(|w| w.kind == WindowKind::Window)
            .map(|w| w.id)
        {
            self.persist_window_geometry(wid);
        }
        self.windows.clear();
        if self.desktop.is_some() {
            meridian_loop::quit();
            return;
        }
        self.quitting = true;
        self.sync_running_notification();
        if self.jobs.running() == 0 {
            self.request_quit();
        } else {
            self.jobs.cancel_all();
            self.quit_timer = Some(
                self.sender
                    .after(Duration::from_secs(10), Message::ForceQuit),
            );
        }
    }

    fn on_new_window(&mut self, loc: Option<Location>) {
        let target = loc.unwrap_or_else(Self::default_start_location);
        if self.desktop.is_some() {
            desktop::open_in_files(&target);
        } else {
            self.open_window(target);
        }
    }

    fn on_open_arguments(&mut self, args: Vec<String>) {
        let parsed = parse_launch_args(&args);
        if parsed.quit {
            self.pending_launch = parsed.has_positional.then_some(LaunchMode::Skip);
            self.on_quit();
            return;
        }
        if parsed.has_positional {
            self.pending_launch = Some(parsed.mode);
            return;
        }
        self.pending_launch = None;
        self.open_window(Self::default_start_location());
    }

    fn on_open_targets(&mut self, targets: Vec<OpenTarget>) {
        let mode = self.pending_launch.take().unwrap_or(LaunchMode::Tabs);
        if mode == LaunchMode::Skip {
            return;
        }
        let locs: Vec<Location> = targets.into_iter().filter_map(location_of_target).collect();
        if locs.is_empty() {
            if self.windows.is_empty() {
                self.open_window(Self::default_start_location());
            }
            return;
        }
        match mode {
            LaunchMode::Select => self.open_locations_selected(locs),
            LaunchMode::Windows => {
                for loc in locs {
                    self.open_location_in_window(loc);
                }
            }
            LaunchMode::Tabs => self.open_locations_in_tabs(locs),
            LaunchMode::Skip => {}
        }
    }

    fn open_location_in_window(&mut self, loc: Location) -> WindowId {
        self.open_window(loc)
    }

    fn open_locations_in_tabs(&mut self, locs: Vec<Location>) {
        let mut iter = locs.into_iter();
        let Some(first) = iter.next() else {
            return;
        };
        let wid = self.open_location_in_window(first);
        for loc in iter {
            self.on_new_tab(wid, Some(loc));
        }
    }

    fn open_locations_selected(&mut self, locs: Vec<Location>) {
        let mut paths = Vec::new();
        let mut other = Vec::new();
        for loc in locs {
            match loc {
                Location::Path(p) => paths.push(p),
                loc => other.push(loc),
            }
        }
        self.open_selected_paths_by_parent(paths);
        for loc in other {
            self.open_window(loc);
        }
    }

    fn open_selected_paths_by_parent(&mut self, paths: Vec<PathBuf>) {
        let mut groups: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
        for path in paths {
            let Some(parent) = path.parent() else {
                self.open_window(Location::Path(path));
                continue;
            };
            if let Some((_, items)) = groups.iter_mut().find(|(dir, _)| dir == parent) {
                items.push(path);
            } else {
                groups.push((parent.to_path_buf(), vec![path]));
            }
        }
        for (parent, items) in groups {
            self.open_window_with_select(Location::Path(parent), items);
        }
    }

    fn on_new_tab(&mut self, wid: WindowId, loc: Option<Location>) {
        let target = loc.unwrap_or_else(|| {
            self.win(wid)
                .map(|w| w.pane().location.clone())
                .unwrap_or_else(Self::default_start_location)
        });
        let (target, select) = split_file_target(target);
        self.new_tab_with_select(wid, target, select.into_iter().collect());
    }

    fn new_tab_with_select(&mut self, wid: WindowId, target: Location, select: Vec<PathBuf>) {
        if self.win(wid).is_some_and(|w| w.kind == WindowKind::Desktop) {
            desktop::open_in_files(&target);
            return;
        }
        let needs_hidden = select.iter().any(|p| is_hidden_path(p));
        let Some((tab_idx, is_split)) = self.win_mut(wid).map(|w| {
            if matches!(w.dialog, Some(WindowDialog::TabOverview)) {
                w.dialog = None;
            }
            let is_split = w.tabs.first().is_some_and(|t| t.panes.len() > 1);
            let mut tab = TabState::new(target.clone());
            if needs_hidden {
                tab.pane_mut().show_hidden = true;
            }
            if !select.is_empty() {
                tab.pane_mut().show_once_read(select);
            }
            if is_split {
                tab.panes.push(PaneState::new(target));
            }
            w.tabs.push(tab);
            w.active_tab = w.tabs.len() - 1;
            (w.active_tab, is_split)
        }) else {
            return;
        };
        self.load_pane(wid, tab_idx, 0);
        if is_split {
            self.load_pane(wid, tab_idx, 1);
        }
    }

    fn on_open_tab_overview(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            w.dialog = Some(WindowDialog::TabOverview);
        }
    }

    fn reload_stale_active_tab(&mut self, wid: WindowId) {
        let Some((tab_idx, stale_panes)) = self.win_mut(wid).map(|w| {
            let tab_idx = w.active_tab;
            let mut stale = Vec::new();
            if let Some(tab) = w.tabs.get_mut(tab_idx) {
                for (pi, pane) in tab.panes.iter_mut().enumerate() {
                    if pane.stale {
                        pane.stale = false;
                        pane.strip.clear();
                        pane.strip_next = None;
                        stale.push(pi);
                    }
                }
            }
            (tab_idx, stale)
        }) else {
            return;
        };
        for pi in stale_panes {
            self.load_pane(wid, tab_idx, pi);
        }
    }

    fn on_select_tab(&mut self, wid: WindowId, idx: usize) {
        let focus_target = self.win_mut(wid).and_then(|w| {
            if idx >= w.tabs.len() {
                return None;
            }
            w.active_tab = idx;
            w.context_menu = None;
            if matches!(w.dialog, Some(WindowDialog::TabOverview)) {
                w.dialog = None;
            }
            if w.kind != WindowKind::Window || w.dialog.is_some() {
                return None;
            }
            let pi = w.tab().active_pane;
            let pane = w.pane();
            if pane.location_editing {
                None
            } else if pane.search_open && pane.visible_entries().is_empty() {
                Some(Err(toolbar::search_bar_key(wid)))
            } else {
                Some(Ok(pi))
            }
        });
        self.reload_stale_active_tab(wid);
        self.refresh_details_metadata(wid);
        match focus_target {
            Some(Ok(pi)) => self.focus_pane_files(wid, pi),
            Some(Err(search_key)) => self.sender.focus(search_key),
            None => {}
        }
    }

    fn on_close_tab(&mut self, wid: WindowId, idx: usize) {
        let close_win = self.win_mut(wid).is_some_and(|w| {
            if w.tabs.len() <= 1 {
                return true;
            }
            if idx < w.tabs.len() {
                let removed = w.tabs.remove(idx);
                w.closed_tabs.push(removed.pane().location.clone());
                if w.active_tab >= w.tabs.len() {
                    w.active_tab = w.tabs.len() - 1;
                }
            }
            false
        });
        if close_win {
            self.close_window(wid);
        } else {
            self.reload_stale_active_tab(wid);
        }
    }

    fn on_copy_location(&mut self, wid: WindowId, location: Location) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        let text = location.editable_text();
        if let Some(display) = &self.display {
            display.copy(text);
        }
    }

    fn on_move_tab(&mut self, wid: WindowId, index: usize, right: bool) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            let to = if right {
                index + 1
            } else {
                index.wrapping_sub(1)
            };
            if index < w.tabs.len() && to < w.tabs.len() {
                w.tabs.swap(index, to);
                if w.active_tab == index {
                    w.active_tab = to;
                } else if w.active_tab == to {
                    w.active_tab = index;
                }
            }
        }
    }

    fn on_move_tab_to_new_window(&mut self, wid: WindowId, index: usize) {
        let moved = self.win_mut(wid).and_then(|w| {
            w.context_menu = None;
            if w.tabs.len() < 2 || index >= w.tabs.len() {
                return None;
            }
            let tab = w.tabs.remove(index);
            w.active_tab = w.active_tab.min(w.tabs.len() - 1);
            Some(tab)
        });
        if let Some(tab) = moved {
            let id = self.open_window_holding(tab, WindowKind::Window);
            self.read_again_where_moved(wid);
            self.reload_stale_active_tab(wid);
            self.read_again_where_moved(id);
            self.reload_stale_active_tab(id);
        }
    }

    fn on_drag_tab(&mut self, wid: WindowId, index: usize, phase: DragPhase) {
        match phase {
            DragPhase::Began => {
                self.close_menu(wid);
                let shown = self.win(wid).map_or(index, |w| w.active_tab);
                self.tab_drag = Some(TabDrag {
                    from: (wid, index),
                    shown,
                    at: (wid, index),
                    detached: None,
                });
            }
            DragPhase::Moved => {}
            DragPhase::Ended => self.tab_drag = None,
            DragPhase::Refused => {
                if let Some(drag) = self.tab_drag.take() {
                    self.move_tab_to(drag.at, drag.from);
                    if let Some(w) = self.win_mut(drag.from.0) {
                        w.active_tab = drag.shown.min(w.tabs.len() - 1);
                    }
                    self.reload_stale_active_tab(drag.from.0);
                }
            }
        }
    }

    fn on_tab_over(&mut self, wid: WindowId, before: usize) -> bool {
        let Some(mut drag) = self.tab_drag else {
            return false;
        };
        let to = if wid == drag.at.0 && before > drag.at.1 {
            before - 1
        } else {
            before
        };
        if (wid, to) != drag.at && self.move_tab_to(drag.at, (wid, to)) {
            drag.at = (wid, to);
            drag.detached = drag.detached.filter(|&id| self.win(id).is_some());
            self.tab_drag = Some(drag);
            true
        } else {
            false
        }
    }

    fn on_detach_tab(&mut self) {
        let Some(drag) = self.tab_drag.filter(|drag| drag.detached.is_none()) else {
            return;
        };
        let (wid, index) = drag.at;
        let moved = self.win_mut(wid).and_then(|w| {
            if w.tabs.len() < 2 || index >= w.tabs.len() {
                return None;
            }
            let tab = w.tabs.remove(index);
            if w.active_tab > index || w.active_tab >= w.tabs.len() {
                w.active_tab -= 1;
            }
            Some(tab)
        });
        if let Some(tab) = moved {
            let id = self.open_window_holding(tab, WindowKind::Window);
            self.read_again_where_moved(wid);
            self.reload_stale_active_tab(wid);
            self.read_again_where_moved(id);
            self.reload_stale_active_tab(id);
            self.refresh_details_metadata(wid);
            self.tab_drag = Some(TabDrag {
                at: (id, 0),
                detached: Some(id),
                ..drag
            });
            self.sender.carry_window(("spiral-win", id.0));
        }
    }

    fn on_close_other_tabs(&mut self, wid: WindowId, index: usize) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            if index < w.tabs.len() {
                let kept = w.tabs.remove(index);
                w.closed_tabs
                    .extend(w.tabs.drain(..).map(|t| t.pane().location.clone()));
                w.tabs = vec![kept];
                w.active_tab = 0;
            }
        }
        self.reload_stale_active_tab(wid);
    }

    fn on_toggle_split_pane(&mut self, wid: WindowId) {
        let (loads, focus_pane) = self
            .win_mut(wid)
            .map(|w| {
                let active_ti = w.active_tab;
                let was_split = w.tab().panes.len() > 1;
                let mut loads = Vec::new();
                if was_split {
                    for tab in &mut w.tabs {
                        tab.panes.truncate(1);
                        tab.active_pane = 0;
                        tab.narrow_restore_pane = None;
                    }
                    crate::prefs::change_window(|wp| wp.split_view = false);
                    (loads, Some(0))
                } else {
                    for (ti, tab) in w.tabs.iter_mut().enumerate() {
                        if tab.panes.len() < 2 {
                            let loc = tab.panes[0].location.clone();
                            tab.panes.push(PaneState::new(loc));
                            loads.push((ti, 1));
                        }
                        if ti == active_ti && !w.narrow {
                            tab.active_pane = 1;
                        }
                    }
                    crate::prefs::change_window(|wp| wp.split_view = true);
                    (loads, (!w.narrow).then_some(1))
                }
            })
            .unwrap_or_default();
        for (ti, pi) in loads {
            self.load_pane(wid, ti, pi);
        }
        self.refresh_details_metadata(wid);
        if let Some(pi) = focus_pane
            && self
                .win(wid)
                .is_some_and(|w| w.kind == WindowKind::Window && w.dialog.is_none())
        {
            self.focus_pane_files(wid, pi);
        }
    }

    fn activate_pane(&mut self, wid: WindowId, pane_idx: usize) {
        let changed = self.win_mut(wid).is_some_and(|w| {
            let tab = w.tab_mut();
            if pane_idx < tab.panes.len() && tab.active_pane != pane_idx {
                tab.pane_mut().cancel_location_edit();
                tab.active_pane = pane_idx;
                true
            } else {
                false
            }
        });
        if changed {
            self.refresh_details_metadata(wid);
        }
    }

    fn on_focus_pane(&mut self, wid: WindowId, pane_idx: usize) {
        self.activate_pane(wid, pane_idx);
        let should_focus = self.win(wid).is_some_and(|w| {
            w.kind == WindowKind::Window && w.dialog.is_none() && pane_idx < w.tab().panes.len()
        });
        if should_focus {
            self.focus_pane_files(wid, pane_idx);
        }
    }

    fn on_drag_split(&mut self, wid: WindowId, drag: DragStep) {
        let Some(w) = self.win_mut(wid) else {
            return;
        };
        let tab = w.tab_mut();
        match drag.phase {
            DragPhase::Began => tab.split_drag_from = Some(tab.split_ratio),
            DragPhase::Moved => {
                let available = tab.split_width - views::split_divider_width();
                if available > 0.0 {
                    let base = *tab.split_drag_from.get_or_insert(tab.split_ratio);
                    let min_ratio = (160.0 / available).clamp(0.15, 0.5);
                    let max_ratio = (1.0 - min_ratio).max(min_ratio);
                    tab.split_ratio = (base + drag.dx / available).clamp(min_ratio, max_ratio);
                }
            }
            DragPhase::Ended => tab.split_drag_from = None,
            DragPhase::Refused => {
                if let Some(prev) = tab.split_drag_from.take() {
                    tab.split_ratio = prev;
                }
            }
        }
    }

    fn on_go_back(&mut self, wid: WindowId) {
        self.step_pane_history(wid, false);
    }

    fn on_go_forward(&mut self, wid: WindowId) {
        self.step_pane_history(wid, true);
    }

    fn step_pane_history(&mut self, wid: WindowId, forward: bool) {
        let outcome = self.win_mut(wid).and_then(|w| {
            let ti = w.active_tab;
            let pi = w.tab().active_pane;
            let pane = w.pane_mut();
            let can_step = if forward {
                pane.can_go_forward()
            } else {
                pane.can_go_back()
            };
            if !can_step {
                return None;
            }
            let prev = pane.location.clone();
            pane.leave();
            if forward {
                pane.history_pos += 1;
            } else {
                pane.history_pos -= 1;
            }
            let target = pane.history[pane.history_pos].clone();
            let came_from = (!forward).then_some(&prev);
            if pane.location == target && pane.listed && !pane.loading {
                pane.stop_search();
                pane.clear_selection();
                pane.selection_mode = false;
                pane.search_open = false;
                pane.search_results = None;
                pane.search = crate::search::SearchQuery::default();
                pane.cursor = None;
                pane.cancel_location_edit();
                pane.come_back_from(came_from);
                let wanted = std::mem::take(&mut pane.pending_select);
                pane.select_read(&wanted);
                pane.reveal = false;
                let again = std::mem::take(&mut pane.search_again);
                return Some((ti, pi, false, again, true));
            }
            pane.switch_to(target);
            pane.come_back_from(came_from);
            Some((ti, pi, true, false, pane.search_results.is_some()))
        });
        if let Some((ti, pi, needs_load, search_again, focus_now)) = outcome {
            if needs_load {
                self.load_pane(wid, ti, pi);
            } else {
                self.refresh_details_metadata(wid);
            }
            if focus_now {
                self.focus_pane_files(wid, pi);
            }
            if search_again {
                self.trigger_search(wid, true);
            }
            self.prune_search(wid, ti, pi);
        }
    }

    fn on_back_or_up(&mut self, wid: WindowId) {
        let back = self.win(wid).is_some_and(|w| w.pane().opened_from_search());
        App::update(
            self,
            if back {
                Message::GoBack(wid)
            } else {
                Message::GoUp(wid)
            },
        );
    }

    fn on_go_up(&mut self, wid: WindowId) {
        let step = self.win(wid).and_then(|w| {
            let pane = w.pane();
            Some((
                w.tab().active_pane,
                pane.location.clone(),
                pane.location.parent()?,
            ))
        });
        match step {
            Some((pi, Location::Path(here), Location::Path(parent_dir))) => {
                self.reveal_in_pane(wid, pi, parent_dir, vec![here]);
            }
            Some((pi, _, parent)) => self.navigate_pane(wid, pi, parent),
            None => {}
        }
    }

    fn on_reload(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            pane.search_again = pane.search_open && !pane.search.is_empty();
            if pane.search_again {
                pane.stop_search();
                pane.search_results = Some(Rc::new(Vec::new()));
            }
        }
        if let Some((ti, pi)) = self.win(wid).map(|w| (w.active_tab, w.tab().active_pane)) {
            self.load_pane(wid, ti, pi);
        }
    }

    fn on_start_edit_location(&mut self, wid: WindowId) {
        let exited_selection = self.win_mut(wid).is_some_and(|w| {
            let pane = w.pane_mut();
            let exited = pane.selection_mode;
            if pane.selection_mode {
                pane.selection_mode = false;
                pane.clear_selection();
            }
            if pane.search_open {
                pane.end_search();
                pane.search_open = false;
                pane.search = crate::search::SearchQuery::default();
            }
            pane.location_editing = true;
            pane.location_input = pane.location.editable_text();
            pane.location_completion = None;
            exited
        });
        if exited_selection {
            self.refresh_details_metadata(wid);
        }
        self.sender.focus(toolbar::location_bar_key(wid));
    }

    fn on_edit_location_input(&mut self, wid: WindowId, text: String) {
        let sender = self.sender.clone();
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            // Completed after typing only, so deleting never fights the completion.
            let grew = text.len() > pane.location_input.len();
            pane.location_input = text;
            pane.location_completion = None;
            if grew {
                let typed = pane.location_input.clone();
                let current = pane.location.clone();
                meridian_loop::Task::start(async move {
                    let completing = typed.clone();
                    let suffix = blocking::unblock(move || {
                        crate::location::folder_completion(&completing, &current)
                    })
                    .await;
                    if let Some(suffix) = suffix {
                        sender.send(Message::LocationCompleted(wid, typed, suffix));
                    }
                })
                .detach();
            }
        }
    }

    fn on_location_completed(&mut self, wid: WindowId, typed: String, suffix: String) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            if pane.location_editing && pane.location_input == typed {
                pane.location_completion = Some(suffix);
            }
        }
    }

    fn on_cancel_edit_location(&mut self, wid: WindowId) {
        let pane_idx = self.win_mut(wid).map(|w| {
            let pi = w.tab().active_pane;
            w.pane_mut().cancel_location_edit();
            pi
        });
        if let Some(pi) = pane_idx {
            self.focus_pane_files(wid, pi);
        }
    }

    fn on_submit_location(&mut self, wid: WindowId) {
        let outcome = self.win_mut(wid).map(|w| {
            let pi = w.tab().active_pane;
            let pane = w.pane_mut();
            let current = pane.location.clone();
            let parsed = Location::from_user_input(&pane.location_input, &current);
            pane.cancel_location_edit();
            (pi, parsed)
        });
        match outcome {
            Some((pi, Some(loc))) => self.navigate_pane(wid, pi, loc),
            Some((pi, None)) => {
                self.toast(wid, tr!("location-does-not-exist"), None);
                self.focus_pane_files(wid, pi);
            }
            None => {}
        }
    }

    fn on_toggle_search(&mut self, wid: WindowId) {
        let outcome = self.win_mut(wid).and_then(|w| {
            let pane_idx = w.tab().active_pane;
            let pane = w.pane_mut();
            if pane.location == Location::Computer {
                return None;
            }
            pane.cancel_location_edit();
            if pane.selection_mode {
                pane.selection_mode = false;
                pane.clear_selection();
                pane.search_open = true;
                return Some((true, pane_idx, true));
            }
            pane.search_open = !pane.search_open;
            if pane.search_open {
                Some((true, pane_idx, false))
            } else {
                pane.end_search();
                pane.search_filters_height = None;
                pane.search = crate::search::SearchQuery::default();
                Some((false, pane_idx, false))
            }
        });
        match outcome {
            Some((true, _, exited_selection)) => {
                if exited_selection {
                    self.refresh_details_metadata(wid);
                }
                self.sender.focus(toolbar::search_bar_key(wid));
            }
            Some((false, pane_idx, _)) => {
                self.refresh_details_metadata(wid);
                self.focus_pane_files(wid, pane_idx);
            }
            None => {}
        }
    }

    fn on_search_input(&mut self, wid: WindowId, text: String) {
        let Some(w) = self.win_mut(wid) else {
            return;
        };
        let pane = w.pane_mut();
        pane.search.text = text;
        if pane.search.is_empty() {
            pane.end_search();
        } else {
            self.trigger_search(wid, false);
        }
    }

    fn on_search_kind_changed(&mut self, wid: WindowId, kind: SearchKind) {
        if let Some(w) = self.win_mut(wid) {
            w.pane_mut().search.kind = kind;
        }
        self.trigger_search(wid, false);
    }

    fn on_search_date_changed(&mut self, wid: WindowId, date: SearchDate) {
        if let Some(w) = self.win_mut(wid) {
            w.pane_mut().search.date = date;
        }
        self.trigger_search(wid, false);
    }

    fn on_search_match_changed(&mut self, wid: WindowId, mode: SearchMatch) {
        if let Some(w) = self.win_mut(wid) {
            w.pane_mut().search.match_mode = mode;
        }
        self.trigger_search(wid, false);
    }

    fn on_clear_search(&mut self, wid: WindowId) {
        let pane_idx = self.win_mut(wid).map(|w| {
            let pane_idx = w.tab().active_pane;
            let pane = w.pane_mut();
            pane.end_search();
            pane.search_open = false;
            pane.search_filters_height = None;
            pane.search = crate::search::SearchQuery::default();
            pane_idx
        });
        if let Some(pane_idx) = pane_idx {
            self.refresh_details_metadata(wid);
            self.focus_pane_files(wid, pane_idx);
        }
    }

    fn on_focus_search_results(&mut self, wid: WindowId) {
        let pane_idx = self.win_mut(wid).and_then(|w| {
            let pane_idx = w.tab().active_pane;
            let pane = w.pane_mut();
            if !pane.search_open || pane.visible_entries().is_empty() {
                return None;
            }
            pane.sync_search_cursor();
            Some(pane_idx)
        });
        if let Some(pane_idx) = pane_idx {
            self.focus_pane_files(wid, pane_idx);
        }
    }

    fn on_search_gone(
        &mut self,
        win: WindowId,
        tab: usize,
        pane: usize,
        generation: u64,
        gone: Vec<PathBuf>,
    ) {
        if let Some(p) = self
            .win_mut(win)
            .and_then(|w| w.tabs.get_mut(tab)?.panes.get_mut(pane))
            && p.search_open
            && p.search_gen == generation
            && let Some(results) = p.search_results.as_ref()
        {
            let kept = p.selected_paths();
            let left: Vec<FileEntry> = (results.iter())
                .filter(|e| !gone.contains(&e.path))
                .cloned()
                .collect();
            p.search_results = Some(Rc::new(left));
            p.select_paths(&kept);
            if p.cursor
                .as_ref()
                .is_some_and(|c| !p.visible_entries().iter().any(|e| &e.path == c))
            {
                p.cursor = p.selected_paths().into_iter().next();
            }
        }
    }

    fn on_stop(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            if pane.searching {
                pane.stop_search();
            } else if pane.loading {
                pane.stop_listing();
            }
        }
    }

    fn on_thumbnails_ready(&mut self, batch: Vec<(PathBuf, u64, PathBuf)>) -> bool {
        if batch.is_empty() {
            return false;
        }
        self.thumbnails.insert_batch(&batch);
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

    fn on_details_facts_ready(&mut self, win: WindowId, path: PathBuf, facts: Option<Arc<Facts>>) {
        if let Some(w) = self.win_mut(win) {
            if w.details_path.as_ref() == Some(&path) {
                w.details_facts = facts.clone();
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

    fn apply_view_mode(&mut self, wid: WindowId, mode: Option<ViewMode>) {
        let Some(w) = self.win_mut(wid) else {
            return;
        };
        let pane = w.pane_mut();
        if pane.location == Location::Computer {
            let next_list = match mode {
                Some(ViewMode::Grid) => false,
                Some(ViewMode::List) => true,
                Some(ViewMode::Columns) => return,
                None => !pane.computer_list_mode,
            };
            pane.computer_list_mode = next_list;
            if crate::prefs::remember_view() {
                let remembered = if next_list {
                    ViewMode::List
                } else {
                    ViewMode::Grid
                };
                crate::prefs::set_remembered_view(
                    &pane.location.to_uri(),
                    remembered,
                    pane.sort_key,
                    pane.sort_reversed,
                );
            }
            return;
        }
        let next_mode = mode.unwrap_or_else(|| pane.view_mode.next());
        pane.view_mode = next_mode;
        pane.unfold();
        if crate::prefs::remember_view() {
            crate::prefs::set_remembered_view(
                &pane.location.to_uri(),
                next_mode,
                pane.sort_key,
                pane.sort_reversed,
            );
        }
        crate::prefs::change_views(|v| v.view_mode = next_mode);
    }

    fn on_cycle_view_mode(&mut self, wid: WindowId) {
        self.apply_view_mode(wid, None);
    }

    fn on_set_view_mode(&mut self, wid: WindowId, mode: ViewMode) {
        self.apply_view_mode(wid, Some(mode));
    }

    fn on_set_sort(&mut self, wid: WindowId, key: SortKey, reversed: bool) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            pane.sort_key = key;
            pane.sort_reversed = reversed;
            w.context_menu = None;
        }
        self.resort_pane(wid);
    }

    fn on_toggle_sort_column(&mut self, wid: WindowId, key: SortKey) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            if pane.sort_key == key {
                pane.sort_reversed = !pane.sort_reversed;
            } else {
                pane.sort_key = key;
                pane.sort_reversed = false;
            }
        }
        self.resort_pane(wid);
    }

    fn on_toggle_hidden(&mut self, wid: WindowId) {
        if let Some((ti, pi)) = self.win_mut(wid).map(|w| {
            let pane = w.pane_mut();
            pane.show_hidden = !pane.show_hidden;
            pane.strip.clear();
            pane.strip_next = None;
            if pane.search_open && !pane.search.is_empty() {
                pane.stop_search();
                pane.search_again = true;
                pane.search_results = Some(Rc::new(Vec::new()));
            }
            let val = pane.show_hidden;
            crate::prefs::change_views(|v| v.show_hidden = val);
            w.context_menu = None;
            (w.active_tab, w.tab().active_pane)
        }) {
            self.load_pane(wid, ti, pi);
        }
    }

    fn on_zoom_pane(&mut self, wid: WindowId, pane_idx: usize, steps: i32) {
        if let Some(pane) = self
            .win_mut(wid)
            .and_then(|w| w.tab_mut().panes.get_mut(pane_idx))
        {
            zoom_pane_steps(pane, steps);
        }
    }

    fn on_zoom_reset(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            pane.grid_zoom = 96;
            pane.list_zoom = 32;
            crate::prefs::change_views(|v| {
                v.grid_zoom = 96;
                v.list_zoom = 32;
            });
        }
    }

    fn on_toggle_tree_dir(&mut self, wid: WindowId, pane_idx: usize, dir: PathBuf) {
        let read = self.win_mut(wid).and_then(|w| {
            let pane = w.tab_mut().panes.get_mut(pane_idx)?;
            if Rc::make_mut(&mut pane.expanded_dirs).remove(&dir) {
                pane.unfold();
                return None;
            }
            Rc::make_mut(&mut pane.expanded_dirs).insert(dir.clone());
            Some((pane.show_hidden, pane.sort_key, pane.sort_reversed))
        });
        if let Some((show_hidden, sort_key, sort_reversed)) = read {
            let sender = self.sender.clone();
            meridian_loop::Task::start(async move {
                let location = Location::Path(dir.clone());
                let listing = blocking::unblock(move || {
                    crate::folder::load(&location, show_hidden, sort_key, sort_reversed)
                })
                .await;
                sender.send(Message::TreeDirLoaded(wid, pane_idx, dir, listing.entries));
            })
            .detach();
        }
    }

    fn on_unfold_at_cursor(&mut self, wid: WindowId, pane_idx: usize, unfold: bool) {
        let Some(pane) = self.win(wid).and_then(|w| w.tab().panes.get(pane_idx)) else {
            return;
        };
        let rows = pane.visible_entries();
        let Some(at) = pane
            .cursor
            .as_ref()
            .and_then(|cursor| rows.iter().position(|entry| &entry.path == cursor))
        else {
            return;
        };
        let entry = &rows[at];
        let unfolded = pane.expanded_dirs.contains(&entry.path);
        let depth = pane.depth(at);
        let next = if entry.is_dir && unfold != unfolded {
            Message::ToggleTreeDir(wid, pane_idx, entry.path.clone())
        } else if !unfold && depth > 0 {
            let Some(holder) = (0..at).rev().find(|&row| pane.depth(row) < depth) else {
                return;
            };
            Message::Step(wid, pane_idx, holder, Modifiers::default())
        } else {
            return;
        };
        App::update(self, next);
    }

    fn on_tree_dir_loaded(
        &mut self,
        wid: WindowId,
        pane_idx: usize,
        dir: PathBuf,
        entries: Vec<FileEntry>,
    ) {
        if let Some(w) = self.win_mut(wid)
            && let Some(pane) = w.tab_mut().panes.get_mut(pane_idx)
            && pane.expanded_dirs.contains(&dir)
        {
            pane.expanded_children.insert(dir, entries);
            pane.unfold();
        }
    }

    fn on_navigate_choosing(
        &mut self,
        wid: WindowId,
        pane_idx: usize,
        location: Location,
        path: PathBuf,
    ) {
        if let Location::Path(folder) = location {
            self.reveal_in_pane(wid, pane_idx, folder, vec![path]);
            return;
        }
        self.navigate_pane(wid, pane_idx, location);
        if let Some(pane) = self
            .win_mut(wid)
            .and_then(|w| w.tab_mut().panes.get_mut(pane_idx))
        {
            pane.show_once_read(vec![path]);
        }
    }

    fn on_strip_loaded(&mut self, win: WindowId, dir: PathBuf, entries: Vec<FileEntry>) {
        if let Some(w) = self.win_mut(win) {
            let shared = Rc::new(entries);
            let panes = w.tabs.iter_mut().flat_map(|t| &mut t.panes);
            let columns = panes.flat_map(|p| p.strip.iter_mut().chain(&mut p.strip_next));
            for column in columns.filter(|c| c.dir == dir) {
                column.entries = Some(Rc::clone(&shared));
            }
        }
    }

    fn on_strip_next_due(&mut self, wid: WindowId, dir: PathBuf) {
        let hidden = self.win(wid).and_then(|w| {
            w.tabs
                .iter()
                .flat_map(|t| &t.panes)
                .find(|p| {
                    p.strip_next
                        .as_ref()
                        .is_some_and(|c| c.dir == dir && c.entries.is_none())
                })
                .map(|p| p.show_hidden)
        });
        if let Some(hidden) = hidden {
            self.read_strip_column(wid, dir, hidden);
        }
    }

    fn on_item_click(&mut self, wid: WindowId, pane_idx: usize, idx: usize, mods: Modifiers) {
        let single_click = crate::prefs::single_click();
        let mut activate: Option<FileEntry> = None;
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            let tab = w.tab_mut();
            if tab.active_pane != pane_idx {
                tab.pane_mut().cancel_location_edit();
            }
            tab.active_pane = pane_idx;
            let pane = tab.pane_mut();
            pane.cancel_location_edit();
            pane.cursor = pane
                .visible_entries()
                .get(idx)
                .map(|entry| entry.path.clone());
            if pane.selection_mode {
                let pick = Modifiers {
                    control: true,
                    shift: mods.shift,
                    ..Modifiers::default()
                };
                pane.selection_mut().press(idx, pick);
            } else if mods.control || mods.shift {
                pane.selection_mut().press(idx, mods);
            } else {
                let now = Instant::now();
                let is_double = pane.last_click.is_some_and(|(last_idx, at)| {
                    last_idx == idx && now.duration_since(at).as_millis() <= DOUBLE_CLICK_MS
                });
                pane.selection_mut().press(idx, Modifiers::default());
                pane.last_click = Some((idx, now));
                if single_click || is_double {
                    pane.last_click = None;
                    activate = pane.visible_entries().get(idx).cloned();
                }
            }
        }
        if let Some(entry) = activate {
            self.activate_entry(wid, pane_idx, entry);
        } else {
            self.refresh_details_metadata(wid);
        }
    }

    fn on_band_select(&mut self, wid: WindowId, pane_idx: usize, band: BandPick) -> bool {
        let mut changed = false;
        if let Some(w) = self.win_mut(wid) {
            if w.context_menu.take().is_some() {
                changed = true;
            }
            let tab = w.tab_mut();
            if tab.active_pane != pane_idx {
                tab.pane_mut().cancel_location_edit();
                tab.active_pane = pane_idx;
                changed = true;
            }
            let pane = tab.pane_mut();
            if pane.location_editing {
                pane.cancel_location_edit();
                changed = true;
            }
            let base = pane
                .band_base
                .get_or_insert_with(|| Rc::clone(&pane.selection));
            let mut selection = (**base).clone();
            let band_keys = if pane.selection_mode {
                Modifiers {
                    control: true,
                    ..band.keys
                }
            } else {
                band.keys
            };
            selection.band(band.cells, band_keys);
            if selection != *pane.selection {
                pane.selection = Rc::new(selection);
                changed = true;
            }
            if band.ended {
                pane.band_base = None;
            }
        }
        if changed {
            self.refresh_details_metadata(wid);
        }
        changed
    }

    fn on_column_resize(
        &mut self,
        wid: WindowId,
        pane_idx: usize,
        key: &'static str,
        width: f32,
        wider: f32,
        ended: bool,
    ) {
        if let Some(w) = self.win_mut(wid) {
            let tab = w.tab_mut();
            tab.active_pane = pane_idx;
            let pane = tab.pane_mut();
            let from = *pane.resized_from.get_or_insert(width);
            Rc::make_mut(&mut pane.column_widths).insert(key, (from + wider).max(COLUMN_LEAST));
            if ended {
                pane.resized_from = None;
            }
        }
    }

    fn on_step(&mut self, wid: WindowId, pane_idx: usize, to: usize, keys: Modifiers) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            let tab = w.tab_mut();
            if tab.active_pane != pane_idx {
                tab.pane_mut().cancel_location_edit();
            }
            tab.active_pane = pane_idx;
            let pane = tab.pane_mut();
            pane.cancel_location_edit();
            pane.cursor = pane
                .visible_entries()
                .get(to)
                .map(|entry| entry.path.clone());
            pane.stepped += 1;
            // Selection Mode preserves multi-selection across arrow steps; outside it,
            // Ctrl alone moves the cursor without altering selection.
            if pane.selection_mode {
                if keys.shift {
                    let pick = Modifiers {
                        control: true,
                        shift: true,
                        ..Modifiers::default()
                    };
                    pane.selection_mut().press(to, pick);
                }
            } else if keys.shift || !keys.control {
                pane.selection_mut().press(to, keys);
            }
        }
        self.refresh_details_metadata(wid);
    }

    fn on_toggle_cursor(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            let at = pane.cursor.as_ref().and_then(|cursor| {
                pane.visible_entries()
                    .iter()
                    .position(|entry| &entry.path == cursor)
            });
            if let Some(at) = at {
                let ctrl = Modifiers {
                    control: true,
                    ..Modifiers::default()
                };
                pane.selection_mut().press(at, ctrl);
            }
        }
        self.refresh_details_metadata(wid);
    }

    fn on_type_to_search(&mut self, wid: WindowId, typed: String) {
        let Some(w) = self.win_mut(wid) else {
            return;
        };
        let pane = w.pane_mut();
        if pane.location == Location::Computer || pane.selection_mode {
            return;
        }
        pane.cancel_location_edit();
        pane.search_open = true;
        pane.search.text.push_str(&typed);
        self.sender.focus_typing(toolbar::search_bar_key(wid));
        self.trigger_search(wid, false);
    }

    fn on_item_activate(&mut self, wid: WindowId, pane_idx: usize, idx: usize) {
        let entry = self
            .win(wid)
            .and_then(|w| w.tab().panes.get(pane_idx))
            .and_then(|p| p.visible_entries().get(idx).cloned());
        if let Some(entry) = entry {
            self.activate_entry(wid, pane_idx, entry);
        }
    }

    fn on_select_all(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            let entries = pane.visible_entries();
            let n = entries.len();
            let first = entries.first().map(|e| e.path.clone());
            pane.selection_mut().all(n);
            if pane.cursor.is_none() {
                pane.cursor = first;
            }
            w.context_menu = None;
        }
        self.refresh_details_metadata(wid);
    }

    fn on_invert_selection(&mut self, wid: WindowId) {
        let ctrl = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            let n = pane.visible_entries().len();
            let selection = pane.selection_mut();
            for i in 0..n {
                selection.press(i, ctrl);
            }
            let first = pane
                .selection
                .chosen()
                .next()
                .and_then(|i| pane.visible_entries().get(i))
                .map(|e| e.path.clone());
            pane.cursor = first;
        }
        self.refresh_details_metadata(wid);
    }

    fn on_clear_selection(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            pane.cancel_location_edit();
            pane.clear_selection();
            pane.selection_mode = false;
        }
        self.refresh_details_metadata(wid);
    }

    fn activate_selection_mode(pane: &mut PaneState) {
        pane.location_editing = false;
        pane.location_completion = None;
        pane.selection_mode = true;
    }

    fn on_enter_selection_mode(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            if w.kind != WindowKind::Desktop && w.pane().supports_selection_mode() {
                Self::activate_selection_mode(w.pane_mut());
            }
        }
    }

    fn on_exit_selection_mode(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            pane.selection_mode = false;
            pane.clear_selection();
        }
        self.refresh_details_metadata(wid);
    }

    fn on_toggle_selection_mode(&mut self, wid: WindowId) {
        let exited = self.win_mut(wid).is_some_and(|w| {
            w.context_menu = None;
            if w.kind == WindowKind::Desktop || !w.pane().supports_selection_mode() {
                return false;
            }
            let pane = w.pane_mut();
            if pane.selection_mode {
                pane.selection_mode = false;
                pane.clear_selection();
                true
            } else {
                Self::activate_selection_mode(pane);
                false
            }
        });
        if exited {
            self.refresh_details_metadata(wid);
        }
    }

    fn on_open_selected(&mut self, wid: WindowId) {
        let items: Vec<(usize, FileEntry)> = self
            .win_mut(wid)
            .map(|w| {
                w.context_menu = None;
                let pi = w.tab().active_pane;
                w.pane()
                    .selected_entries()
                    .into_iter()
                    .map(|e| (pi, e.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (pi, entry) in items {
            self.activate_entry(wid, pi, entry);
        }
    }

    fn on_open_item_menu(
        &mut self,
        wid: WindowId,
        pane_idx: usize,
        idx: usize,
        at: (f32, f32),
        by_finger: bool,
    ) {
        if let Some(w) = self.win_mut(wid) {
            w.tab_mut().active_pane = pane_idx;
            let pane = w.pane_mut();
            if !pane.selection.is_chosen(idx) {
                let pick = if pane.selection_mode {
                    ctrl_held()
                } else {
                    Modifiers::default()
                };
                pane.selection_mut().press(idx, pick);
            }
            pane.cursor = pane
                .visible_entries()
                .get(idx)
                .map(|entry| entry.path.clone());
            let paths = pane.selected_paths();
            if !paths.is_empty() {
                w.context_menu = Some(ContextMenu::Item {
                    at,
                    paths,
                    by_finger,
                });
            }
        }
    }

    fn on_open_bg_menu(&mut self, wid: WindowId, pane_idx: usize, at: (f32, f32)) {
        if let Some(w) = self.win_mut(wid) {
            w.tab_mut().active_pane = pane_idx;
            if w.pane().location != Location::Computer {
                let dir = w.pane().location.as_path().map(Path::to_path_buf);
                w.context_menu = Some(ContextMenu::Background { at, dir });
            }
        }
    }

    fn on_open_sidebar_place_menu(&mut self, target: SidebarMenuTarget) {
        if let Some(w) = self.win_mut(target.win) {
            w.context_menu = Some(ContextMenu::SidebarPlace {
                at: target.at,
                key: target.key,
                location: target.location,
                section: target.section,
                is_bookmark: target.is_bookmark,
                device_id: target.device_id,
                is_hidden: target.is_hidden,
            });
        }
    }

    fn on_open_computer_tile_menu(
        &mut self,
        wid: WindowId,
        device: Box<DiskDevice>,
        is_hidden: bool,
        at: (f32, f32),
    ) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = Some(ContextMenu::ComputerTile {
                at,
                device: *device,
                is_hidden,
            });
        }
    }

    fn on_copy_or_cut_selected(&mut self, wid: WindowId, cut: bool) {
        let uris: Vec<String> = self
            .win_mut(wid)
            .map(|w| {
                w.context_menu = None;
                w.pane()
                    .selected_paths()
                    .iter()
                    .map(|p| uri_of_path(p))
                    .collect()
            })
            .unwrap_or_default();
        if !uris.is_empty() {
            if let Some(display) = &self.display {
                display.copy_files(uris.clone(), cut);
            }
            self.cut = Rc::new(if cut {
                uris.iter().cloned().collect()
            } else {
                HashSet::new()
            });
            let n = uris.len();
            let msg = if cut {
                tr!("cut-count-item", count = n)
            } else {
                tr!("copied-count-item", count = n)
            };
            self.toast(wid, msg, None);
        }
    }

    fn on_clipboard_files_ready_some(
        &mut self,
        wid: WindowId,
        pasting: Pasting,
        clip: meridian_toolkit::ClipboardFiles,
    ) {
        let Some(here) = self
            .win(wid)
            .and_then(|w| w.pane().location.as_path().map(Path::to_path_buf))
        else {
            return;
        };
        let files: Vec<PathBuf> = clip.uris.iter().filter_map(|u| path_of_uri(u)).collect();
        if files.is_empty() {
            return;
        }
        let kind = match pasting {
            Pasting::Links => JobKind::Link { files, dest: here },
            Pasting::Here | Pasting::Into(_) => {
                let dest = match pasting {
                    Pasting::Into(folder) => folder,
                    _ => here,
                };
                JobKind::Transfer {
                    pairs: files.into_iter().map(|f| (f, dest.clone())).collect(),
                    is_move: clip.cut,
                }
            }
        };
        self.start_job(wid, kind);
    }

    fn on_clipboard_files_ready_none(&mut self, wid: WindowId, pasting: Pasting) {
        let here = self
            .win(wid)
            .and_then(|w| w.pane().location.as_path().map(Path::to_path_buf));
        let dest = match pasting {
            Pasting::Into(folder) => Some(folder),
            Pasting::Here => here,
            Pasting::Links => None,
        };
        if let (Some(dest), Some(display)) = (dest, &self.display)
            && display.has_clipboard_image()
        {
            let sender = self.sender.clone();
            display.read_clipboard_image(move |image| {
                sender.send(Message::ClipboardImageReady(wid, dest, image));
            });
        }
    }

    fn on_clipboard_image_ready(
        &mut self,
        wid: WindowId,
        parent: PathBuf,
        image: Option<meridian_toolkit::ClipboardImage>,
    ) {
        match image {
            Some(image) => {
                let extension = crate::ops::walk::image_extension(&image.mime);
                self.start_job(
                    wid,
                    JobKind::SaveImage {
                        parent,
                        image: image.bytes.into(),
                        extension,
                    },
                );
            }
            None => self.toast(wid, tr!("could-not-paste-image"), None),
        }
    }

    fn on_transfer_to_other_pane(&mut self, wid: WindowId, is_move: bool) {
        let Some((dest, sources)) = self.win_mut(wid).and_then(|w| {
            w.context_menu = None;
            let tab = w.tab();
            if w.narrow || tab.panes.len() < 2 || w.pane().location == Location::Trash {
                return None;
            }
            let other = tab.panes.get(1 - tab.active_pane.min(1))?;
            let dest = other.location.as_path()?.to_path_buf();
            Some((dest, w.pane().selected_paths()))
        }) else {
            return;
        };
        let pairs: Vec<(PathBuf, PathBuf)> = sources
            .into_iter()
            .filter(|s| !is_move || (s != &dest && s.parent() != Some(dest.as_path())))
            .map(|s| (s, dest.clone()))
            .collect();
        if !pairs.is_empty() {
            self.start_job(wid, JobKind::Transfer { pairs, is_move });
        }
    }

    fn on_open_item_location(&mut self, wid: WindowId, new_tab: bool) {
        let Some(file) = self.win_mut(wid).and_then(|w| {
            w.context_menu = None;
            if w.pane().location == Location::Trash {
                return None;
            }
            match w.pane().selected_paths().as_slice() {
                [file] => Some(file.clone()),
                _ => None,
            }
        }) else {
            return;
        };
        let Some(folder) = file.parent().map(Path::to_path_buf) else {
            return;
        };
        if new_tab {
            self.new_tab_with_select(wid, Location::Path(folder), vec![file]);
        } else {
            let pane_idx = self.win(wid).map_or(0, |w| w.tab().active_pane);
            self.reveal_in_pane(wid, pane_idx, folder, vec![file]);
        }
    }

    fn on_run_selected(&mut self, wid: WindowId) {
        let entry = self.win_mut(wid).and_then(|w| {
            w.context_menu = None;
            match w.pane().selected_entries().as_slice() {
                [entry] => Some((*entry).clone()),
                _ => None,
            }
        });
        if let Some(entry) = entry {
            self.run_program(wid, entry);
        }
    }

    fn reload_favorites_panes(&mut self) {
        let mut to_reload = Vec::new();
        for win in &self.windows {
            for (ti, tab) in win.tabs.iter().enumerate() {
                for (pi, pane) in tab.panes.iter().enumerate() {
                    if pane.location == Location::Favorites && !pane.stopped {
                        to_reload.push((win.id, ti, pi));
                    }
                }
            }
        }
        for (wid, ti, pi) in to_reload {
            self.load_pane(wid, ti, pi);
        }
    }

    fn on_set_starred(&mut self, wid: WindowId, paths: Vec<PathBuf>, starred: bool) {
        for path in &paths {
            crate::starred::set_starred(path, starred);
        }
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        for w in &mut self.windows {
            for tab in &mut w.tabs {
                for pane in &mut tab.panes {
                    mark_starred(pane, |p| paths.iter().any(|x| x == p), starred);
                }
            }
        }
        self.reload_favorites_panes();
    }

    fn on_open_new_folder_with_selection(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            let names: Vec<String> = w
                .pane()
                .selected_entries()
                .iter()
                .map(|e| e.name.clone())
                .collect();
            let files = w.pane().selected_paths();
            if let Some(dir) = w.pane().location.as_path().map(Path::to_path_buf)
                && files.len() > 1
            {
                w.dialog = Some(WindowDialog::NewFolder {
                    dir,
                    name: crate::naming::common_name(&names),
                    files,
                });
            }
        }
    }

    fn trash_or_confirm_delete(&mut self, wid: WindowId, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        if files.iter().all(|path| crate::disks::is_managed_path(path)) {
            if let Some(w) = self.win_mut(wid) {
                w.dialog = Some(WindowDialog::ConfirmDelete { paths: files });
            }
            return;
        }
        self.start_job(wid, JobKind::Trash { files });
    }

    fn on_trash_selected(&mut self, wid: WindowId) {
        let (in_trash, paths) = self
            .win_mut(wid)
            .map(|w| {
                w.context_menu = None;
                let pane = w.pane();
                if matches!(
                    pane.location,
                    Location::Computer | Location::Network | Location::RemoteHost(_)
                ) {
                    return (false, Vec::new());
                }
                (pane.location == Location::Trash, pane.selected_paths())
            })
            .unwrap_or((false, Vec::new()));
        if paths.is_empty() {
            return;
        }
        if in_trash {
            if let Some(w) = self.win_mut(wid) {
                w.dialog = Some(WindowDialog::ConfirmDelete { paths });
            }
            return;
        }
        self.trash_or_confirm_delete(wid, paths);
    }

    fn on_restore_selected(&mut self, wid: WindowId) {
        let entries: Vec<FileEntry> = self
            .win_mut(wid)
            .map(|w| {
                w.context_menu = None;
                w.pane().selected_entries().into_iter().cloned().collect()
            })
            .unwrap_or_default();
        let pairs: Vec<(PathBuf, PathBuf)> = entries
            .into_iter()
            .filter_map(|e| Some((e.path, e.trash_original?)))
            .collect();
        if !pairs.is_empty() {
            self.start_job(wid, JobKind::Restore { pairs });
        }
    }

    fn on_ask_delete_selected(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            let pane = w.pane();
            if matches!(
                pane.location,
                Location::Computer | Location::Network | Location::RemoteHost(_)
            ) {
                return;
            }
            let paths = pane.selected_paths();
            if !paths.is_empty() {
                w.dialog = Some(WindowDialog::ConfirmDelete { paths });
            }
        }
    }

    fn on_confirm_delete(&mut self, wid: WindowId) {
        let paths = self.win_mut(wid).and_then(|w| {
            if let Some(WindowDialog::ConfirmDelete { paths }) = w.dialog.take() {
                Some(paths)
            } else {
                None
            }
        });
        if let Some(paths) = paths {
            self.start_job(wid, JobKind::Delete { files: paths });
        }
    }

    fn on_confirm_empty_trash(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.dialog = None;
        }
        // Everything in the trash goes, hidden items and those a view leaves out
        // too.
        let files: Vec<PathBuf> = crate::trash::folders()
            .into_iter()
            .filter_map(|trash| fs::read_dir(trash.join("files")).ok())
            .flat_map(|read| read.flatten().map(|item| item.path()))
            .collect();
        if !files.is_empty() {
            self.start_job(wid, JobKind::Delete { files });
        }
    }

    fn on_create_link(&mut self, wid: WindowId) {
        let Some((dir, paths)) = self.win_mut(wid).and_then(|w| {
            w.context_menu = None;
            Some((
                w.pane().location.as_path()?.to_path_buf(),
                w.pane().selected_paths(),
            ))
        }) else {
            return;
        };
        if !paths.is_empty() {
            self.start_job(
                wid,
                JobKind::Link {
                    files: paths,
                    dest: dir,
                },
            );
        }
    }

    fn on_open_terminal(&mut self, wid: WindowId, dir: Option<PathBuf>) {
        let target = dir.or_else(|| {
            self.win(wid)
                .and_then(|w| w.pane().location.as_path().map(Path::to_path_buf))
        });
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        if let Some(dir) = target
            && let Err(e) = crate::terminal::open_in(&dir)
        {
            self.toast(wid, e, None);
        }
    }

    fn on_toggle_star(&mut self, wid: WindowId, path: PathBuf) {
        let now_starred = crate::starred::toggle(&path);
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        for w in &mut self.windows {
            for tab in &mut w.tabs {
                for pane in &mut tab.panes {
                    mark_starred(pane, |p| p == path.as_path(), now_starred);
                }
            }
        }
        self.reload_favorites_panes();
    }

    fn on_pick_icon(&mut self, wid: WindowId, folder: PathBuf) {
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            match blocking::unblock(crate::custom_icon::pick).await {
                Ok(Some(picture)) => {
                    sender.send(Message::SetIcon(wid, folder, Some(picture)));
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(
                        "no file chooser to pick an icon for {}: {error}",
                        folder.display()
                    );
                    sender.send(Message::IconSet(wid, folder, false));
                }
            }
        })
        .detach();
    }

    fn on_set_icon(&mut self, wid: WindowId, folder: PathBuf, picture: Option<PathBuf>) {
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let (folder, set) = blocking::unblock(move || {
                let set = crate::custom_icon::set(&folder, picture.as_deref());
                if let Err(error) = &set {
                    tracing::warn!("could not set the icon of {}: {error}", folder.display());
                }
                (folder, set.is_ok())
            })
            .await;
            sender.send(Message::IconSet(wid, folder, set));
        })
        .detach();
    }

    fn on_icon_set(&mut self, wid: WindowId, folder: PathBuf, set: bool) {
        if set {
            let picture = crate::custom_icon::of(&folder);
            for w in &mut self.windows {
                if let Some(WindowDialog::Properties { entry, .. }) = &mut w.dialog
                    && entry.path == folder
                {
                    entry.thumbnail.clone_from(&picture);
                }
            }
            self.reload_panes_in(&[folder]);
        } else {
            self.toast(wid, tr!("could-not-change-icon"), None);
        }
    }

    fn on_add_bookmark(&mut self, wid: WindowId, loc: Location) {
        crate::bookmarks::add(&loc);
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
    }

    fn on_drag_sidebar_item(
        &mut self,
        wid: WindowId,
        section: SidebarSection,
        item: String,
        index: usize,
        phase: DragPhase,
    ) {
        match phase {
            DragPhase::Began => {
                self.close_menu(wid);
                self.sidebar_drag = Some(SidebarDrag {
                    win: wid,
                    section,
                    item,
                    at: index,
                });
            }
            DragPhase::Moved => {}
            DragPhase::Ended | DragPhase::Refused => {
                self.sidebar_drag = None;
            }
        }
    }

    fn on_sidebar_item_over(
        &mut self,
        wid: WindowId,
        section: SidebarSection,
        before: usize,
    ) -> bool {
        if let Some(drag) = self
            .sidebar_drag
            .as_mut()
            .filter(|d| d.win == wid && d.section == section)
        {
            let to = if before > drag.at { before - 1 } else { before };
            if to != drag.at {
                drag.at = to;
                return true;
            }
        }
        false
    }

    fn on_split_sized(&mut self, wid: WindowId, width: f32) -> bool {
        if let Some(w) = self.win_mut(wid)
            && (w.tab().split_width - width).abs() > 0.5
        {
            w.tab_mut().split_width = width;
            return true;
        }
        false
    }

    fn on_search_filters_sized(&mut self, wid: WindowId, pane_idx: usize, height: f32) -> bool {
        if let Some(pane) = self
            .win_mut(wid)
            .and_then(|w| w.tab_mut().panes.get_mut(pane_idx))
            && height > 0.0
            && pane
                .search_filters_height
                .is_none_or(|prev| (prev - height).abs() > 0.5)
        {
            pane.search_filters_height = Some(height);
            return true;
        }
        false
    }

    fn on_edit_left_out(&mut self, wid: WindowId, out: bool) -> bool {
        if let Some(w) = self.win_mut(wid) {
            let changed = w.edit_left_out != out;
            w.edit_left_out = out;
            changed
        } else {
            false
        }
    }

    fn on_drop_sidebar_item(
        &mut self,
        wid: WindowId,
        section: SidebarSection,
        slot: Option<usize>,
        fallback: Option<Box<Message>>,
    ) {
        let Some(mut drag) = self
            .sidebar_drag
            .take()
            .filter(|d| d.win == wid && d.section == section)
        else {
            if let Some(msg) = fallback {
                self.handle(*msg);
            }
            return;
        };
        if let Some(before) = slot {
            drag.at = if before > drag.at { before - 1 } else { before };
        }
        let show_hidden = self.win(wid).is_some_and(|w| w.sidebar_show_hidden);
        Self::commit_sidebar_drop(&drag, show_hidden);
    }

    fn on_bookmark_folders(&mut self, wid: WindowId, paths: Vec<PathBuf>) {
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            // A share that stopped answering would hold the window up.
            let folders = blocking::unblock(move || {
                paths
                    .into_iter()
                    .filter(|path| path.is_dir())
                    .collect::<Vec<_>>()
            })
            .await;
            for folder in folders {
                sender.send(Message::AddBookmark(wid, Location::Path(folder)));
            }
        })
        .detach();
    }

    fn on_remove_bookmark(&mut self, wid: WindowId, loc: Location) {
        crate::bookmarks::remove(&loc);
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
    }

    fn on_extract_selected(&mut self, wid: WindowId) {
        let Some((dest, paths)) = self.win_mut(wid).and_then(|w| {
            w.context_menu = None;
            Some((
                w.pane().location.as_path()?.to_path_buf(),
                w.pane().selected_paths(),
            ))
        }) else {
            return;
        };
        if !paths.is_empty() {
            self.start_job(
                wid,
                JobKind::Extract {
                    archives: paths,
                    dest,
                },
            );
        }
    }

    fn on_run_drop_in(&mut self, wid: WindowId, entry: DesktopEntry, paths: Vec<PathBuf>) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        file_utils::open_with_entry(entry, paths);
    }

    fn on_create_from_template(&mut self, wid: WindowId, template: PathBuf) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            if let Some(dir) = w.pane().location.as_path().map(Path::to_path_buf) {
                let name = template
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                w.dialog = Some(WindowDialog::NewFile {
                    dir,
                    name,
                    template: Some(template),
                });
            }
        }
    }

    fn on_drop_as(
        &mut self,
        wid: WindowId,
        dest: PathBuf,
        sources: Vec<PathBuf>,
        choice: DropChoice,
    ) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        self.drop_as(wid, dest, sources, choice);
    }

    fn on_hide_sidebar_place(&mut self, wid: WindowId, key: String, hide: bool) {
        crate::prefs::set_place_hidden(&key, hide);
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
    }

    fn on_toggle_sidebar_show_hidden(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.sidebar_show_hidden = !w.sidebar_show_hidden;
            w.context_menu = None;
        }
    }

    fn on_hide_computer_place(&mut self, wid: WindowId, key: String, hide: bool) {
        crate::prefs::set_hidden_on_computer(&key, hide);
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
    }

    fn on_activate_device(&mut self, wid: WindowId, dev: Box<DiskDevice>) {
        let dev = *dev;
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        if dev.busy_op(&self.busy_devices).is_some() {
            return;
        }
        if let Some(mp) = dev.mount_point {
            let pi = self.win(wid).map_or(0, |w| w.tab().active_pane);
            self.navigate_pane(wid, pi, Location::Path(mp));
        } else if dev.is_encrypted {
            if let Some(obj) = dev.object_path
                && let Some(w) = self.win_mut(wid)
            {
                let (ti, pi) = (w.active_tab, w.tab().active_pane);
                w.dialog = Some(WindowDialog::UnlockDevice {
                    object_path: obj.clone(),
                    name: dev.name,
                    passphrase: meridian_toolkit::Secret::default(),
                });
                self.device_mount_targets.insert(obj, (wid, ti, pi));
            }
        } else if let Some(obj) = dev.object_path {
            if let Some(w) = self.win(wid) {
                self.device_mount_targets
                    .insert(obj.clone(), (wid, w.active_tab, w.tab().active_pane));
            }
            self.set_device_busy(obj.clone(), disks::DeviceOp::Mounting);
            let sender = self.sender.clone();
            meridian_loop::Task::start(async move {
                let res = disks::mount_device(&obj).await;
                sender.send(Message::DeviceMounted(wid, obj, res));
            })
            .detach();
        } else if let Some(remote_uri) = dev.remote_uri
            && let Some(target) = Location::from_uri(&remote_uri)
        {
            let pi = self.win(wid).map_or(0, |w| w.tab().active_pane);
            self.navigate_pane(wid, pi, target);
        }
    }

    fn dismiss_device_dialog(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            if matches!(
                w.dialog,
                Some(WindowDialog::DeviceBusy { .. } | WindowDialog::DeviceTransfers { .. })
            ) {
                w.dialog = None;
            }
        }
    }

    fn check_active_transfers_for_device(
        &mut self,
        wid: WindowId,
        dev: &DiskDevice,
        action: state::DeviceBusyAction,
    ) -> bool {
        let active = self.jobs.active_jobs_on(&dev.mount_points());
        if active.is_empty() {
            return false;
        }
        let jobs = active
            .into_iter()
            .map(|snap| {
                (
                    snap.id,
                    snap.description,
                    snap.status == crate::ops::JobStatus::Paused,
                )
            })
            .collect();
        if let Some(w) = self.win_mut(wid) {
            w.dialog = Some(WindowDialog::DeviceTransfers {
                device: Box::new(dev.clone()),
                action,
                jobs,
            });
        }
        true
    }

    fn begin_device_slow_timer(&mut self, wid: WindowId, busy_key: &str, name: String) {
        self.next_device_op_token = self.next_device_op_token.wrapping_add(1);
        let token = self.next_device_op_token;
        self.device_op_tokens.insert(busy_key.to_owned(), token);
        self.device_slow_notified.remove(busy_key);
        let timer = self.sender.after(
            SLOW_DEVICE_OP,
            Message::DeviceOpSlow(wid, busy_key.to_owned(), token, name),
        );
        self.device_slow_timers.insert(busy_key.to_owned(), timer);
    }

    pub(super) fn finish_device_op_tracking(&mut self, busy_key: &str) -> Option<String> {
        self.device_op_tokens.remove(busy_key);
        self.device_slow_timers.remove(busy_key);
        self.device_slow_notified.remove(busy_key)
    }

    fn on_device_op_slow(&mut self, wid: WindowId, busy_key: String, token: u64, name: String) {
        if self.device_op_tokens.get(&busy_key) != Some(&token) {
            return;
        }
        self.device_slow_timers.remove(&busy_key);
        self.device_slow_notified.insert(busy_key, name.clone());
        self.toast(wid, tr!("drive-writing-data", name = name.as_str()), None);
    }

    fn run_device_action(
        &mut self,
        wid: WindowId,
        dev: DiskDevice,
        action: state::DeviceBusyAction,
        force: bool,
    ) {
        match action {
            state::DeviceBusyAction::Eject => self.eject_device(wid, dev, force),
            state::DeviceBusyAction::Lock => self.lock_device(wid, dev, force),
        }
    }

    fn queue_device_action(
        &mut self,
        wid: WindowId,
        dev: DiskDevice,
        action: state::DeviceBusyAction,
    ) {
        self.dismiss_device_dialog(wid);
        let mounts = dev.mount_points();
        if self.jobs.active_jobs_on(&mounts).is_empty() {
            self.run_device_action(wid, dev, action, false);
            return;
        }
        let busy_key = dev.busy_key().to_owned();
        let name = dev.name.clone();
        self.pending_device_actions.insert(
            busy_key.clone(),
            PendingDeviceAction {
                win_id: wid,
                device: dev,
                action,
                cancel_requested: false,
            },
        );
        self.set_device_busy(busy_key, disks::DeviceOp::WaitingForTransfers);
        let notice = match action {
            state::DeviceBusyAction::Eject => tr!("drive-eject-queued", name = name.as_str()),
            state::DeviceBusyAction::Lock => tr!("drive-lock-queued", name = name.as_str()),
        };
        self.toast(wid, notice, None);
    }

    fn cancel_transfers_and_device_action(
        &mut self,
        wid: WindowId,
        dev: DiskDevice,
        action: state::DeviceBusyAction,
    ) {
        self.dismiss_device_dialog(wid);
        let active = self.jobs.active_jobs_on(&dev.mount_points());
        if active.is_empty() {
            self.run_device_action(wid, dev, action, false);
            return;
        }
        for job in active {
            self.jobs.cancel(job.id);
        }
        let busy_key = dev.busy_key().to_owned();
        let op = match action {
            state::DeviceBusyAction::Eject => disks::DeviceOp::Ejecting,
            state::DeviceBusyAction::Lock => disks::DeviceOp::Locking,
        };
        self.pending_device_actions.insert(
            busy_key.clone(),
            PendingDeviceAction {
                win_id: wid,
                device: dev,
                action,
                cancel_requested: true,
            },
        );
        self.set_device_busy(busy_key, op);
    }

    pub(super) fn advance_pending_device_actions(
        &mut self,
        ended: &crate::ops::Ended,
    ) -> Vec<WindowId> {
        if self.pending_device_actions.is_empty() {
            return Vec::new();
        }
        let mut notified = Vec::new();
        let keys: Vec<String> = self.pending_device_actions.keys().cloned().collect();
        for key in keys {
            if let Some(wid) = self.advance_one_pending_device_action(&key, ended) {
                notified.push(wid);
            }
        }
        notified
    }

    fn advance_one_pending_device_action(
        &mut self,
        key: &str,
        ended: &crate::ops::Ended,
    ) -> Option<WindowId> {
        let pending = self.pending_device_actions.get(key)?;
        let mounts = pending.device.mount_points();
        if !ended.kind.touches_any_mount(&mounts) {
            return None;
        }
        let aborted = !pending.cancel_requested && ended.status != crate::ops::JobStatus::Done;
        if aborted {
            let pending = self.pending_device_actions.remove(key)?;
            return Some(self.abort_pending_device_action(key, pending, ended.failure.as_deref()));
        }
        if !self.jobs.active_jobs_on(&mounts).is_empty() {
            return None;
        }
        let pending = self.pending_device_actions.remove(key)?;
        self.clear_device_busy(&[key.to_owned()]);
        let live = self
            .devices
            .iter()
            .find(|d| d.busy_key() == key)
            .cloned()
            .unwrap_or(pending.device);
        let wid = self.preferred_window_for(pending.win_id);
        self.run_device_action(wid, live, pending.action, false);
        None
    }

    fn abort_pending_device_action(
        &mut self,
        key: &str,
        pending: PendingDeviceAction,
        failure: Option<&str>,
    ) -> WindowId {
        self.clear_device_busy(&[key.to_owned()]);
        let wid = self.preferred_window_for(pending.win_id);
        let base = match pending.action {
            state::DeviceBusyAction::Eject => tr!(
                "drive-eject-queue-aborted",
                name = pending.device.name.as_str()
            ),
            state::DeviceBusyAction::Lock => tr!(
                "drive-lock-queue-aborted",
                name = pending.device.name.as_str()
            ),
        };
        let msg = match failure {
            Some(err) => format!("{base}: {err}"),
            None => base,
        };
        self.toast(wid, msg, None);
        wid
    }

    fn preferred_window_for(&self, preferred: WindowId) -> WindowId {
        if self.win(preferred).is_some() {
            preferred
        } else {
            self.preferred_window().unwrap_or(preferred)
        }
    }

    fn eject_device(&mut self, wid: WindowId, dev: DiskDevice, force: bool) {
        self.dismiss_device_dialog(wid);
        if dev.busy_op(&self.busy_devices).is_some() {
            return;
        }
        if self.check_active_transfers_for_device(wid, &dev, state::DeviceBusyAction::Eject) {
            return;
        }
        let busy_key = dev.busy_key().to_owned();
        self.set_device_busy(busy_key.clone(), disks::DeviceOp::Ejecting);
        self.begin_device_slow_timer(wid, &busy_key, dev.name.clone());
        if self.display.is_none() {
            return;
        }
        let force_target = (!force)
            .then(|| {
                dev.vfs_mount_id
                    .as_ref()
                    .map(|id| (id.clone(), dev.name.clone()))
            })
            .flatten();
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let res = disks::unmount_device(&dev, force).await;
            let retry_dev = (!force).then(|| Box::new(dev));
            sender.send(Message::DeviceUnmounted(
                wid,
                Some(busy_key),
                force_target,
                retry_dev,
                res,
            ));
        })
        .detach();
    }

    fn lock_device(&mut self, wid: WindowId, dev: DiskDevice, force: bool) {
        self.dismiss_device_dialog(wid);
        if dev.busy_op(&self.busy_devices).is_some() {
            return;
        }
        if self.check_active_transfers_for_device(wid, &dev, state::DeviceBusyAction::Lock) {
            return;
        }
        let busy_key = dev.busy_key().to_owned();
        self.set_device_busy(busy_key.clone(), disks::DeviceOp::Locking);
        self.begin_device_slow_timer(wid, &busy_key, dev.name.clone());
        if self.display.is_none() {
            return;
        }
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let res = disks::lock_device(&dev, force).await;
            sender.send(Message::DeviceLocked(wid, Box::new(dev), force, res));
        })
        .detach();
    }

    fn on_device_mounted(&mut self, wid: WindowId, busy_key: String, res: Result<PathBuf, String>) {
        let target = self.device_mount_targets.remove(&busy_key);
        self.clear_device_busy(&[busy_key]);
        self.refresh_devices_async();
        match res {
            Ok(mp) => {
                if self.desktop.is_some() {
                    desktop::open_in_files(&Location::Path(mp));
                } else if let Some((target_wid, ti, pi)) = target
                    && target_wid == wid
                    && let Some(w) = self.win(wid)
                    && ti < w.tabs.len()
                    && pi < w.tabs[ti].panes.len()
                {
                    if ti == w.active_tab {
                        self.navigate_pane(wid, pi, Location::Path(mp));
                    } else {
                        if let Some(w) = self.win_mut(wid) {
                            w.tabs[ti].panes[pi].push_location(Location::Path(mp));
                        }
                        self.load_pane(wid, ti, pi);
                    }
                } else {
                    let pi = self.win(wid).map_or(0, |w| w.tab().active_pane);
                    self.navigate_pane(wid, pi, Location::Path(mp));
                }
            }
            Err(e) => self.toast(wid, e, None),
        }
    }

    fn mount_desktop_device(&mut self, wid: WindowId, dev: DiskDevice, open: bool) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        if dev.busy_op(&self.busy_devices).is_some() {
            return;
        }
        let Some(obj) = dev.object_path else {
            return;
        };
        self.set_device_busy(obj.clone(), disks::DeviceOp::Mounting);
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let res = disks::mount_device(&obj).await;
            sender.send(Message::DesktopDeviceMounted(wid, obj, open, res));
        })
        .detach();
    }

    fn on_desktop_device_mounted(
        &mut self,
        wid: WindowId,
        object_path: String,
        open: bool,
        res: Result<PathBuf, String>,
    ) {
        self.clear_device_busy(&[object_path]);
        self.refresh_devices_async();
        match res {
            Ok(mp) if open => desktop::open_in_files(&Location::Path(mp)),
            Ok(_) => {}
            Err(e) => self.toast(wid, e, None),
        }
    }

    fn activate_desktop_special(&mut self, wid: WindowId, id: &str) {
        let Some(special) = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.specials.iter().find(|item| item.id == id))
            .cloned()
        else {
            return;
        };
        if let Some(device) = special
            .device_id
            .as_ref()
            .and_then(|dev_id| self.devices.iter().find(|dev| &dev.id == dev_id))
            .cloned()
        {
            if device.busy_op(&self.busy_devices).is_some() {
                return;
            }
            if let Some(mp) = device.mount_point {
                desktop::open_in_files(&Location::Path(mp));
            } else if device.is_encrypted {
                self.on_activate_device(wid, Box::new(device));
            } else if device.object_path.is_some() {
                self.mount_desktop_device(wid, device, true);
            } else if let Some(uri) = device.remote_uri
                && let Some(target) = Location::from_uri(&uri)
            {
                desktop::open_in_files(&target);
            }
            return;
        }
        if let Some(location) = special.location {
            desktop::open_in_files(&location);
        }
    }

    fn on_open_preferences_at(&mut self, wid: WindowId, page: usize) {
        let terminals = crate::terminal::installed();
        let mut displays = crate::desktop::displays::Displays::open(
            &crate::desktop::displays::Displays::default_path(),
        )
        .known_keys();
        if let Some(desktop) = &self.desktop {
            for key in desktop.displays.known_keys() {
                if !displays.contains(&key) {
                    displays.push(key);
                }
            }
        }
        let chosen_display = crate::prefs::desktop().main_display;
        if !chosen_display.is_empty() && !displays.contains(&chosen_display) {
            displays.push(chosen_display);
        }
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            w.dialog = Some(WindowDialog::Preferences {
                page,
                query: String::new(),
                terminals,
                displays,
            });
        }
    }

    fn on_set_preferences_page(&mut self, wid: WindowId, page: usize) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Preferences { page: slot, .. }) = &mut w.dialog
        {
            *slot = page;
        }
    }

    fn on_set_preferences_search(&mut self, wid: WindowId, query: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Preferences { query: slot, .. }) = &mut w.dialog
        {
            *slot = query;
        }
    }

    fn on_set_properties_page(&mut self, wid: WindowId, page: usize) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Properties { page: slot, .. }) = &mut w.dialog
        {
            *slot = page;
        }
    }

    fn on_properties_disk_ready(
        &mut self,
        wid: WindowId,
        path: PathBuf,
        facts: Option<crate::disks::DiskFacts>,
    ) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Properties { entry, disk, .. }) = &mut w.dialog
            && entry.path == path
        {
            *disk = Some(facts.map_or(DiskPage::Unknown, |facts| DiskPage::Read(Arc::new(facts))));
        }
    }

    fn on_open_in_disks(&mut self, device: String) {
        let tool = crate::disks::DISK_TOOL;
        if let Some(program) = file_utils::find_program_in_path(tool)
            && let Err(e) = std::process::Command::new(program)
                .args(["--block-device", &device])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
        {
            tracing::warn!("cannot start {tool} for {device}: {e}");
        }
    }

    fn on_properties_summary_ready(
        &mut self,
        wid: WindowId,
        generation: u64,
        bytes: u64,
        count: usize,
    ) {
        if let Some(w) = self.win_mut(wid) {
            match &mut w.dialog {
                Some(WindowDialog::Properties {
                    dir_summary,
                    summary_gen,
                    ..
                }) if *summary_gen == generation => {
                    *dir_summary = Some((bytes, count));
                }
                Some(WindowDialog::MultiProperties {
                    summary,
                    summary_gen,
                    ..
                }) if *summary_gen == generation => {
                    *summary = Some((bytes, count));
                }
                _ => {}
            }
        }
    }

    fn on_reveal_from_properties(&mut self, wid: WindowId, dir: PathBuf, select: Option<PathBuf>) {
        let (is_desktop, pane_idx) = self
            .win(wid)
            .map(|w| (w.kind == WindowKind::Desktop, w.tab().active_pane))
            .unwrap_or((false, 0));
        if let Some(w) = self.win_mut(wid) {
            w.dialog = None;
        }
        if is_desktop {
            desktop::open_in_files(&Location::Path(dir));
        } else if let Some(target) = select {
            self.handle(Message::NavigateChoosing(
                wid,
                pane_idx,
                Location::Path(dir),
                target,
            ));
        } else {
            self.navigate_pane(wid, pane_idx, Location::Path(dir));
        }
    }

    fn on_toggle_executable_bit(&mut self, wid: WindowId, path: PathBuf) {
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            use std::os::unix::fs::PermissionsExt;
            let outcome = blocking::unblock(move || {
                let meta = fs::metadata(&path).ok()?;
                let mode = meta.permissions().mode();
                let next = if (mode & 0o111) != 0 {
                    mode & !0o111
                } else {
                    mode | ((mode & 0o444) >> 2) | 0o100
                };
                let ok = match fs::set_permissions(&path, fs::Permissions::from_mode(next)) {
                    Ok(()) => true,
                    Err(err) => {
                        tracing::warn!(
                            "could not set the mode of {} to {next:o}: {err}",
                            path.display()
                        );
                        false
                    }
                };
                Some((path, next, ok))
            })
            .await;
            if let Some((path, next, ok)) = outcome {
                sender.send(Message::ModeApplied(wid, path, next, ok));
            }
        })
        .detach();
    }

    fn on_set_access_level(&mut self, wid: WindowId, shift: u32, level: usize) {
        if let Some(w) = self.win(wid)
            && let Some(WindowDialog::Properties { entry, mode, .. }) = &w.dialog
        {
            let next = file_utils::with_access_level(*mode, shift, level, entry.is_dir);
            let path = entry.path.clone();
            self.set_mode(wid, &path, next);
        }
    }

    fn on_open_enclosed_access(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Properties { enclosed, .. }) = &mut w.dialog
        {
            *enclosed = Some([[0; 3]; 2]);
        }
    }

    fn on_set_enclosed_access(
        &mut self,
        wid: WindowId,
        folders: bool,
        class: usize,
        choice: usize,
    ) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Properties {
                enclosed: Some(picked),
                ..
            }) = &mut w.dialog
        {
            picked[usize::from(folders)][class] = choice;
        }
    }

    fn on_dismiss_enclosed_access(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Properties { enclosed, .. }) = &mut w.dialog
        {
            *enclosed = None;
        }
    }

    fn on_confirm_enclosed_access(&mut self, wid: WindowId) {
        let Some(w) = self.win_mut(wid) else {
            return;
        };
        let Some(WindowDialog::Properties {
            entry, enclosed, ..
        }) = &mut w.dialog
        else {
            return;
        };
        let Some([files, folders]) = enclosed.take() else {
            return;
        };
        // (value, mask) over the three classes, owner first; a class
        // left at 0 is left as it is.
        let bits = |picked: [usize; 3], levels: &[u32], mask: u32| {
            picked
                .into_iter()
                .zip([6, 3, 0])
                .filter(|(choice, _)| *choice > 0)
                .fold((0, 0), |(value, all), (choice, shift)| {
                    (value | levels[choice - 1] << shift, all | mask << shift)
                })
        };
        // A file keeps its execute bits; the levels speak of reading
        // and writing only.
        let files = bits(files, &file_utils::FILE_LEVELS, 6);
        let folders = bits(folders, &file_utils::DIR_LEVELS, 7);
        if files.1 != 0 || folders.1 != 0 {
            let folder = entry.path.clone();
            self.start_job(
                wid,
                JobKind::SetPermissions {
                    folder,
                    files,
                    folders,
                },
            );
        }
    }

    fn on_open_preview(&mut self, wid: WindowId) {
        self.close_menu(wid);
        if self
            .win(wid)
            .is_some_and(|w| matches!(w.dialog, Some(WindowDialog::Preview(_))))
        {
            if let Some(w) = self.win_mut(wid) {
                w.dialog = None;
            }
            if let Some(desktop) = &mut self.desktop
                && desktop.win == wid
            {
                desktop.preview_size = None;
            }
            return;
        }
        let Some(mut entry) = self
            .win(wid)
            .and_then(|w| w.pane().selected_entries().first().copied().cloned())
        else {
            return;
        };
        if entry.is_dir {
            return;
        }
        self.thumbnails.attach_to(&mut entry);
        self.preview_generation += 1;
        let generation = self.preview_generation;
        if let Some(w) = self.win_mut(wid) {
            w.dialog = Some(WindowDialog::Preview(preview::Preview::of(
                entry, generation,
            )));
        }
        App::update(self, Message::PreviewSettled(wid, generation));
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            meridian_loop::sleep(preview::REVEAL_DELAY).await;
            sender.send(Message::PreviewReveal(wid, generation));
        })
        .detach();
    }

    fn on_preview_step(&mut self, wid: WindowId, delta: isize) {
        self.preview_generation += 1;
        let generation = self.preview_generation;
        let thumbs = self.thumbnails.clone();
        let Some(w) = self.win_mut(wid) else {
            return;
        };
        let Some(WindowDialog::Preview(shown)) = &w.dialog else {
            return;
        };
        let pane = w.pane();
        let Some(mut next) =
            preview::stepped(pane.visible_entries(), &shown.entry.path, delta).cloned()
        else {
            return;
        };
        thumbs.attach_to(&mut next);
        let path = next.path.clone();
        w.dialog = Some(WindowDialog::Preview(shown.stepped_to(next, generation)));
        let pane = w.pane_mut();
        pane.select_paths(std::slice::from_ref(&path));
        pane.cursor = Some(path);
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            meridian_loop::sleep(preview::LOAD_DELAY).await;
            sender.send(Message::PreviewSettled(wid, generation));
        })
        .detach();
    }

    fn on_preview_settled(&mut self, wid: WindowId, generation: u64) {
        let Some(entry) = self.win(wid).and_then(|w| match &w.dialog {
            Some(WindowDialog::Preview(shown)) if shown.generation == generation => {
                Some(shown.entry.clone())
            }
            _ => None,
        }) else {
            return;
        };
        if preview::is_mp4_video(&entry.mime_type)
            && let Some(display) = &self.display
        {
            let notify = self.sender.clone();
            if let Some(video) = preview::Video::open(&entry.path, display, move || {
                notify.send(Message::PreviewVideoTick(wid, generation));
            }) {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::Preview(preview)) = &mut w.dialog
                    && preview.generation == generation
                {
                    preview.video = Some(video);
                    preview.loading = false;
                    preview.revealed = true;
                }
                return;
            }
        }
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let shown = blocking::unblock(move || preview::load(&entry)).await;
            sender.send(Message::PreviewLoaded {
                win: wid,
                generation,
                shown,
            });
        })
        .detach();
    }

    fn on_preview_loaded(
        &mut self,
        win: WindowId,
        generation: u64,
        shown: crate::ui::preview::Shown,
    ) {
        if let Some(w) = self.win_mut(win)
            && let Some(WindowDialog::Preview(preview)) = &mut w.dialog
            && preview.generation == generation
        {
            preview.apply_loaded(shown);
            self.read_preview_picture(win);
        }
    }

    fn on_preview_reveal(&mut self, wid: WindowId, generation: u64) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Preview(preview)) = &mut w.dialog
            && preview.generation == generation
        {
            preview.revealed = true;
        }
    }

    fn on_preview_picture_read(&mut self, win: WindowId, generation: u64, path: PathBuf) {
        if let Some(w) = self.win_mut(win)
            && let Some(WindowDialog::Preview(preview)) = &mut w.dialog
            && preview.generation == generation
            && preview.to_read().as_ref() == Some(&path)
        {
            preview.picture_read = true;
            preview.revealed = true;
        }
    }

    fn on_preview_open(&mut self, wid: WindowId) {
        let Some(w) = self.win_mut(wid) else {
            return;
        };
        let Some(WindowDialog::Preview(preview)) = w.dialog.take() else {
            return;
        };
        let pane_idx = w.tab().active_pane;
        if let Some(desktop) = &mut self.desktop
            && desktop.win == wid
        {
            desktop.preview_size = None;
        }
        self.activate_entry(wid, pane_idx, preview.entry);
    }

    fn on_preview_page(&mut self, wid: WindowId, delta: isize) {
        let Some(w) = self.win_mut(wid) else {
            return;
        };
        let Some(WindowDialog::Preview(preview)) = &mut w.dialog else {
            return;
        };
        let preview::Shown::Pages { pages, .. } = &preview.shown else {
            return;
        };
        let last = pages.len().saturating_sub(1);
        let page = preview.page.saturating_add_signed(delta).min(last);
        if page == preview.page {
            return;
        }
        let drawn = pages[page].is_some();
        preview.page = page;
        preview.zoom = None;
        preview.pan = (0.0, 0.0);
        if drawn {
            self.read_preview_picture(wid);
            return;
        }
        let (pdf, generation) = (preview.entry.path.clone(), preview.generation);
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let drawn = blocking::unblock(move || preview::draw_page(&pdf, page)).await;
            sender.send(Message::PreviewPageDrawn {
                win: wid,
                generation,
                page,
                drawn,
            });
        })
        .detach();
    }

    fn on_preview_page_drawn(
        &mut self,
        win: WindowId,
        generation: u64,
        page: usize,
        drawn: Option<preview::RenderedPage>,
    ) {
        if let Some(w) = self.win_mut(win)
            && let Some(WindowDialog::Preview(preview)) = &mut w.dialog
            && preview.generation == generation
            && let preview::Shown::Pages { pages, .. } = &mut preview.shown
            && let Some(slot) = pages.get_mut(page)
        {
            *slot = drawn;
            if preview.page == page {
                self.read_preview_picture(win);
            }
        }
    }

    fn on_preview_zoom(&mut self, wid: WindowId, step: f32) {
        if let Some(w) = self.win_mut(wid) {
            let room = preview::room(w.window_size);
            if let Some(WindowDialog::Preview(preview)) = &mut w.dialog {
                let shape = preview.shape(room);
                let before = preview.zoom;
                preview.zoom = preview.zoomed(step, shape);
                // Zoomed around the middle: what was there stays there.
                preview.pan = match (before, preview.zoom) {
                    (Some(from), Some(to)) => {
                        let ratio = to / from;
                        (preview.pan.0 * ratio, preview.pan.1 * ratio)
                    }
                    _ => (0.0, 0.0),
                };
            }
        }
    }

    fn on_preview_zoom_toggle(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            let room = preview::room(w.window_size);
            if let Some(WindowDialog::Preview(preview)) = &mut w.dialog {
                preview.zoom = preview.toggled(preview.shape(room));
                preview.pan = (0.0, 0.0);
            }
        }
    }

    fn on_preview_pinch(&mut self, wid: WindowId, pinch: meridian_toolkit::Pinch) {
        if let Some(w) = self.win_mut(wid) {
            let size = w.window_size;
            let room = preview::room(size);
            if let Some(WindowDialog::Preview(preview)) = &mut w.dialog {
                let shape = preview.shape(room);
                preview.pinch(pinch, shape, size);
            }
        }
    }

    fn on_preview_scroll(&mut self, wid: WindowId, delta: meridian_toolkit::ScrollDelta) {
        if let Some(w) = self.win_mut(wid) {
            let room = preview::room(w.window_size);
            if let Some(WindowDialog::Preview(preview)) = &mut w.dialog {
                let shape = preview.shape(room);
                preview.scroll(delta, shape);
            }
        }
    }

    fn on_preview_pan(&mut self, wid: WindowId, drag: DragStep) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Preview(preview)) = &mut w.dialog
        {
            preview::panned(preview, drag);
        }
    }

    fn on_preview_video(&mut self, wid: WindowId, event: VideoEvent) {
        if let Some(w) = self.win(wid)
            && let Some(WindowDialog::Preview(preview)) = &w.dialog
            && let Some(video) = &preview.video
        {
            video.apply(event);
        }
    }

    fn on_preview_video_tick(&mut self, wid: WindowId, generation: u64) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Preview(preview)) = &mut w.dialog
            && preview.generation == generation
        {
            preview.video_tick = preview.video_tick.wrapping_add(1);
        }
    }

    fn on_open_new_folder(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            if let Some(dir) = w.pane().location.as_path().map(Path::to_path_buf) {
                w.dialog = Some(WindowDialog::NewFolder {
                    dir,
                    name: String::new(),
                    files: Vec::new(),
                });
            }
        }
    }

    fn on_new_folder_input(&mut self, wid: WindowId, name: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::NewFolder { name: slot, .. }) = &mut w.dialog
        {
            *slot = name;
        }
    }

    fn on_confirm_new_folder(&mut self, wid: WindowId) {
        let data = self.win_mut(wid).and_then(|w| {
            if let Some(WindowDialog::NewFolder { dir, name, files }) = w.dialog.take() {
                Some((dir, name, files))
            } else {
                None
            }
        });
        if let Some((parent, name, files)) = data {
            let name = name.trim().to_owned();
            let kind = if files.is_empty() {
                JobKind::CreateFolder { parent, name }
            } else {
                JobKind::NewFolderWith {
                    parent,
                    name,
                    files,
                }
            };
            self.start_job(wid, kind);
        }
    }

    fn on_open_new_file(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            if let Some(dir) = w.pane().location.as_path().map(Path::to_path_buf) {
                w.dialog = Some(WindowDialog::NewFile {
                    dir,
                    name: tr!("untitled-document"),
                    template: None,
                });
            }
        }
    }

    fn on_new_file_input(&mut self, wid: WindowId, name: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::NewFile { name: slot, .. }) = &mut w.dialog
        {
            *slot = name;
        }
    }

    fn on_confirm_new_file(&mut self, wid: WindowId) {
        let data = self.win_mut(wid).and_then(|w| {
            if let Some(WindowDialog::NewFile {
                dir,
                name,
                template,
            }) = w.dialog.take()
            {
                Some((dir, name, template))
            } else {
                None
            }
        });
        if let Some((dir, name, template)) = data {
            let name = name.trim().to_owned();
            self.start_job(
                wid,
                JobKind::CreateFile {
                    parent: dir,
                    name,
                    template,
                },
            );
        }
    }

    fn on_open_rename(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            if matches!(
                w.pane().location,
                Location::Trash | Location::Computer | Location::Network | Location::RemoteHost(_)
            ) {
                return;
            }
            let selected: Vec<FileEntry> =
                w.pane().selected_entries().into_iter().cloned().collect();
            match selected.len() {
                0 => {}
                1 => {
                    let entry = selected[0].clone();
                    let name = entry.name.clone();
                    w.dialog = Some(WindowDialog::Rename { entry, name });
                }
                _ => {
                    w.dialog = Some(WindowDialog::BatchRename {
                        entries: selected,
                        mode: 0,
                        find: String::new(),
                        replace: String::new(),
                        add_text: String::new(),
                        at_end: true,
                        prefix: String::new(),
                        start: 1,
                        pad: 3,
                    });
                }
            }
        }
    }

    fn on_rename_input(&mut self, wid: WindowId, name: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Rename { name: slot, .. }) = &mut w.dialog
        {
            *slot = name;
        }
    }

    fn on_confirm_rename(&mut self, wid: WindowId) {
        let data = self.win_mut(wid).and_then(|w| {
            if let Some(WindowDialog::Rename { entry, name }) = w.dialog.take() {
                Some((entry, name))
            } else {
                None
            }
        });
        if let Some((entry, name)) = data
            && name.trim() != entry.name
        {
            let renames = vec![(entry.path, name.trim().to_owned())];
            self.start_job(wid, JobKind::Rename { renames });
        }
    }

    fn on_batch_rename_mode(&mut self, wid: WindowId, m: usize) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::BatchRename { mode, .. }) = &mut w.dialog
        {
            *mode = m;
        }
    }

    fn on_batch_rename_find(&mut self, wid: WindowId, s: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::BatchRename { find, .. }) = &mut w.dialog
        {
            *find = s;
        }
    }

    fn on_batch_rename_replace(&mut self, wid: WindowId, s: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::BatchRename { replace, .. }) = &mut w.dialog
        {
            *replace = s;
        }
    }

    fn on_batch_rename_add(&mut self, wid: WindowId, s: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::BatchRename { add_text, .. }) = &mut w.dialog
        {
            *add_text = s;
        }
    }

    fn on_batch_rename_at_end(&mut self, wid: WindowId, v: bool) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::BatchRename { at_end, .. }) = &mut w.dialog
        {
            *at_end = v;
        }
    }

    fn on_batch_rename_prefix(&mut self, wid: WindowId, s: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::BatchRename { prefix, .. }) = &mut w.dialog
        {
            *prefix = s;
        }
    }

    fn on_batch_rename_start(&mut self, wid: WindowId, v: f64) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::BatchRename { start, .. }) = &mut w.dialog
        {
            *start = v.max(0.0) as u32;
        }
    }

    fn on_batch_rename_pad(&mut self, wid: WindowId, v: f64) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::BatchRename { pad, .. }) = &mut w.dialog
        {
            *pad = v.clamp(1.0, 6.0) as usize;
        }
    }

    fn on_confirm_batch_rename(&mut self, wid: WindowId) {
        let dlg = self.win_mut(wid).and_then(|w| w.dialog.take());
        if let Some(WindowDialog::BatchRename {
            entries,
            mode,
            find,
            replace,
            add_text,
            at_end,
            prefix,
            start,
            pad,
        }) = dlg
        {
            let pairs = dialogs::compute_batch_renames(
                &entries, mode, &find, &replace, &add_text, at_end, &prefix, start, pad,
            );
            if dialogs::validate_batch_renames(&entries, &pairs).is_some() {
                return;
            }
            let renames: Vec<(PathBuf, String)> = entries
                .into_iter()
                .zip(pairs)
                .filter(|(entry, (_, new_name))| *new_name != entry.name)
                .map(|(entry, (_, new_name))| (entry.path, new_name))
                .collect();
            if !renames.is_empty() {
                self.start_job(wid, JobKind::Rename { renames });
            }
        }
    }

    fn on_open_compress(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            let sources = w.pane().selected_paths();
            if let Some(dir) = w.pane().location.as_path().map(Path::to_path_buf)
                && !sources.is_empty()
            {
                let default_name = if sources.len() == 1 {
                    sources[0]
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| tr!("archive"))
                } else {
                    tr!("archive")
                };
                w.dialog = Some(WindowDialog::Compress {
                    sources,
                    dir,
                    name: default_name,
                    format_idx: 0,
                });
            }
        }
    }

    fn on_compress_name(&mut self, wid: WindowId, name: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Compress { name: slot, .. }) = &mut w.dialog
        {
            *slot = name;
        }
    }

    fn on_compress_format(&mut self, wid: WindowId, idx: usize) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Compress { format_idx, .. }) = &mut w.dialog
        {
            *format_idx = idx;
        }
    }

    fn on_confirm_compress(&mut self, wid: WindowId) {
        let dlg = self.win_mut(wid).and_then(|w| w.dialog.take());
        if let Some(WindowDialog::Compress {
            sources,
            dir,
            name,
            format_idx,
        }) = dlg
        {
            let formats = crate::ops::archive::creatable_formats();
            if let Some(fmt) = formats.get(format_idx).or_else(|| formats.first()) {
                if matches!(
                    dialogs::validate_archive_name(&dir, &name, fmt.extension),
                    crate::naming::Verdict::Error(_)
                ) {
                    return;
                }
                let file_name = format!("{}{}", name.trim(), fmt.extension);
                self.start_job(
                    wid,
                    JobKind::Compress {
                        files: sources,
                        dest: dir,
                        file_name,
                        password: None,
                    },
                );
            }
        }
    }

    fn spawn_folder_chooser_load(&mut self, wid: WindowId, dir: PathBuf) -> u64 {
        self.folder_chooser_gen += 1;
        let generation = self.folder_chooser_gen;
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let read_dir = dir.clone();
            let listing = blocking::unblock(move || {
                crate::folder::load(&Location::Path(read_dir), false, SortKey::Name, false)
            })
            .await;
            sender.send(Message::FolderChooserLoaded {
                win: wid,
                generation,
                dir,
                entries: listing.entries,
            });
        })
        .detach();
        generation
    }

    fn on_open_folder_chooser(&mut self, wid: WindowId, purpose: Choosing) {
        let opened = self.win_mut(wid).and_then(|w| {
            w.context_menu = None;
            let sources = w.pane().selected_paths();
            if sources.is_empty() {
                return None;
            }
            let current = w
                .pane()
                .location
                .as_path()
                .map(Path::to_path_buf)
                .unwrap_or_else(meridian_dirs::home);
            Some((sources, current))
        });
        let Some((sources, current)) = opened else {
            return;
        };
        let generation = self.spawn_folder_chooser_load(wid, current.clone());
        if let Some(w) = self.win_mut(wid) {
            w.dialog = Some(WindowDialog::FolderChooser {
                purpose,
                sources,
                current,
                entries: Vec::new(),
                selected: None,
                loading: true,
                generation,
            });
        }
    }

    fn on_folder_chooser_open(&mut self, wid: WindowId, dir: PathBuf) {
        let is_open = self
            .win(wid)
            .is_some_and(|w| matches!(w.dialog, Some(WindowDialog::FolderChooser { .. })));
        if !is_open {
            return;
        }
        let generation = self.spawn_folder_chooser_load(wid, dir.clone());
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::FolderChooser {
                current,
                entries,
                selected,
                loading,
                generation: slot_gen,
                ..
            }) = &mut w.dialog
        {
            *current = dir;
            entries.clear();
            *selected = None;
            *loading = true;
            *slot_gen = generation;
        }
    }

    fn on_folder_chooser_loaded(
        &mut self,
        wid: WindowId,
        generation: u64,
        dir: PathBuf,
        loaded_entries: Vec<FileEntry>,
    ) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::FolderChooser {
                current,
                entries,
                loading,
                generation: slot_gen,
                ..
            }) = &mut w.dialog
            && *slot_gen == generation
            && *current == dir
        {
            *entries = loaded_entries;
            *loading = false;
        }
    }

    fn on_folder_chooser_select(&mut self, wid: WindowId, idx: usize) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::FolderChooser { selected, .. }) = &mut w.dialog
        {
            *selected = Some(idx);
        }
    }

    fn on_confirm_folder_chooser(&mut self, wid: WindowId) {
        let dlg = self.win_mut(wid).and_then(|w| w.dialog.take());
        if let Some(WindowDialog::FolderChooser {
            purpose,
            sources,
            current,
            entries,
            selected,
            ..
        }) = dlg
        {
            let destination = selected
                .and_then(|i| entries.get(i))
                .filter(|e| e.is_dir)
                .map(|e| e.path.clone())
                .unwrap_or(current);
            let kind = match purpose {
                Choosing::ExtractTo => JobKind::Extract {
                    archives: sources,
                    dest: destination,
                },
                Choosing::CopyTo | Choosing::MoveTo => JobKind::Transfer {
                    pairs: sources
                        .into_iter()
                        .map(|s| (s, destination.clone()))
                        .collect(),
                    is_move: purpose == Choosing::MoveTo,
                },
            };
            self.start_job(wid, kind);
        }
    }

    fn on_open_with_dialog(&mut self, wid: WindowId, paths: Vec<PathBuf>, mime: String) {
        let (mut apps, assoc) = file_utils::load_apps();
        apps.retain(|a| a.shows());
        apps.sort_by_key(|a| a.name().to_lowercase());
        let db = file_utils::mime_db();
        let fitting: Vec<String> = assoc
            .all_for(&mime, &apps, &db)
            .into_iter()
            .map(|app| app.id().to_owned())
            .collect();
        let default = assoc
            .default_for(&mime, &apps, &db)
            .map(|app| app.id().to_owned());
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            w.dialog = Some(WindowDialog::OpenWith {
                paths,
                mime,
                search: String::new(),
                apps,
                show_all: fitting.is_empty(),
                fitting,
                picked: default.clone(),
                default,
                set_default: false,
            });
        }
    }

    fn on_open_with_search(&mut self, wid: WindowId, s: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::OpenWith { search, .. }) = &mut w.dialog
        {
            *search = s;
        }
    }

    fn on_open_with_toggle_default(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::OpenWith { set_default, .. }) = &mut w.dialog
        {
            *set_default = !*set_default;
        }
    }

    fn on_open_with_toggle_all(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::OpenWith { show_all, .. }) = &mut w.dialog
        {
            *show_all = !*show_all;
        }
    }

    fn on_open_with_choose(&mut self, wid: WindowId, id: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::OpenWith { picked, .. }) = &mut w.dialog
        {
            *picked = Some(id);
        }
    }

    fn on_open_with_pick(&mut self, wid: WindowId, app: DesktopEntry) {
        let (paths, mime_to_set) = self
            .win_mut(wid)
            .map(|w| {
                w.context_menu = None;
                match w.dialog.take() {
                    Some(WindowDialog::OpenWith {
                        paths,
                        mime,
                        set_default,
                        ..
                    }) => (paths, set_default.then_some(mime)),
                    _ => (w.pane().selected_paths(), None),
                }
            })
            .unwrap_or_default();
        if let Some(mime) = mime_to_set {
            let app_id = app.id().to_owned();
            report_default_app_save(self.sender.clone(), wid, move || {
                meridian_desktop::defaults::set_default(&[mime.as_str()], &app_id)
            });
        }
        if !paths.is_empty() {
            file_utils::open_with_entry(app, paths);
        }
    }

    fn on_confirm_trust_executable(&mut self, wid: WindowId, path: PathBuf) {
        if let Some(w) = self.win_mut(wid) {
            w.dialog = None;
        }
        if !crate::disks::is_local_path(&path) {
            return;
        }
        if let Err(e) = file_utils::mark_executable(&path) {
            self.toast(wid, e.to_string(), None);
        } else if let Err(e) = file_utils::run_program(&path) {
            self.toast(wid, e, None);
        }
    }

    fn on_unlock_passphrase(&mut self, wid: WindowId, secret: Secret) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::UnlockDevice { passphrase, .. }) = &mut w.dialog
        {
            *passphrase = secret;
        }
    }

    fn on_confirm_unlock(&mut self, wid: WindowId) {
        let dlg = self.win_mut(wid).and_then(|w| w.dialog.take());
        if let Some(WindowDialog::UnlockDevice {
            object_path,
            passphrase,
            ..
        }) = dlg
        {
            if self.busy_devices.contains_key(&object_path) {
                return;
            }
            self.set_device_busy(object_path.clone(), disks::DeviceOp::Unlocking);
            let sender = self.sender.clone();
            meridian_loop::Task::start(async move {
                let res = disks::unlock_and_mount_device(&object_path, passphrase.as_str()).await;
                sender.send(Message::DeviceMounted(wid, object_path, res));
            })
            .detach();
        }
    }

    fn on_open_visible_columns(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            w.dialog = Some(WindowDialog::VisibleColumns);
        }
    }

    fn on_toggle_column(&mut self, key: &'static str) {
        let order: Vec<&str> = file_utils::optional_columns()
            .iter()
            .map(|(key, _)| *key)
            .chain(["star"])
            .collect();
        crate::prefs::change_views(|v| {
            match v.visible_columns.iter().position(|shown| shown == key) {
                Some(at) => {
                    v.visible_columns.remove(at);
                }
                None => v.visible_columns.push(key.to_owned()),
            }
            v.visible_columns
                .sort_by_key(|shown| order.iter().position(|key| key == shown));
        });
    }

    fn on_open_captions(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            w.dialog = Some(WindowDialog::Captions);
        }
    }

    fn on_set_caption(&mut self, line: usize, key: &'static str) {
        crate::prefs::change_views(|v| {
            v.captions.resize(3, "none".to_owned());
            if let Some(caption) = v.captions.get_mut(line) {
                *caption = key.to_owned();
            }
        });
    }

    fn on_open_select_pattern(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            w.dialog = Some(WindowDialog::SelectPattern {
                pattern: String::new(),
            });
        }
    }

    fn on_select_pattern_input(&mut self, wid: WindowId, p: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::SelectPattern { pattern }) = &mut w.dialog
        {
            *pattern = p;
        }
    }

    fn on_confirm_select_pattern(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::SelectPattern { pattern }) = w.dialog.take()
        {
            let pane = w.pane_mut();
            pane.clear_selection();
            let entries = pane.visible_entries();
            let matched: Vec<usize> = entries
                .iter()
                .enumerate()
                .filter(|(_, e)| crate::glob::matches(&pattern, &e.display_name))
                .map(|(i, _)| i)
                .collect();
            let first = matched
                .first()
                .and_then(|&i| entries.get(i))
                .map(|e| e.path.clone());
            let ctrl = Modifiers {
                control: true,
                ..Modifiers::default()
            };
            let selection = pane.selection_mut();
            for idx in matched {
                selection.press(idx, ctrl);
            }
            if let Some(path) = first {
                pane.cursor = Some(path);
                pane.stepped += 1;
            }
        }
        self.refresh_details_metadata(wid);
    }

    fn on_dismiss_dialog(&mut self, wid: WindowId) {
        self.cancel_active_vfs_prompt(wid);
        if let Some(w) = self.win_mut(wid) {
            w.dialog = None;
        }
        if let Some(desktop) = &mut self.desktop
            && desktop.win == wid
        {
            desktop.preview_size = None;
        }
    }

    fn on_pref_folders_first(&mut self) {
        crate::prefs::change_general(|g| g.folders_first = !g.folders_first);
        let ids: Vec<WindowId> = self.windows.iter().map(|w| w.id).collect();
        for wid in ids {
            self.resort_pane(wid);
        }
    }

    fn on_pref_tree_view(&mut self) {
        crate::prefs::change_views(|v| v.use_tree_view = !v.use_tree_view);
        for pane in self
            .windows
            .iter_mut()
            .flat_map(|w| &mut w.tabs)
            .flat_map(|t| &mut t.panes)
        {
            pane.unfold();
        }
    }

    fn on_settings_reloaded(&mut self) {
        crate::prefs::invalidate();
        if let Some(id) = self.desktop.as_ref().map(|desktop| desktop.win) {
            self.sync_desktop_specials();
            let prefs = crate::prefs::desktop();
            if prefs.show_drives {
                self.refresh_devices_async();
            }
            let sorted = self
                .win(id)
                .map(|w| (w.pane().sort_key, w.pane().sort_reversed));
            if sorted.is_some_and(|sorted| sorted != (prefs.sort_key, prefs.sort_reversed)) {
                self.handle(Message::SetSort(id, prefs.sort_key, prefs.sort_reversed));
            }
        }
    }

    fn on_desktop_place_facts(
        &mut self,
        facts: HashMap<String, crate::ui::desktop::PlaceFacts>,
    ) -> bool {
        let Some(desktop) = &mut self.desktop else {
            return false;
        };
        if desktop.facts == facts {
            return false;
        }
        desktop.facts = facts;
        true
    }

    fn on_desktop_places_dropped(&mut self, wid: WindowId, at: (f32, f32)) {
        let names: Vec<String> = self
            .win(wid)
            .map(|w| {
                let pane = w.pane();
                pane.selection
                    .chosen()
                    .filter_map(|idx| pane.visible_entries().get(idx))
                    .map(|entry| entry.name.clone())
                    .collect()
            })
            .unwrap_or_default();
        self.move_desktop_icons(names, at, true);
    }

    fn on_desktop_step(&mut self, wid: WindowId, step: (f64, f64), extend: bool) {
        let next = self
            .desktop
            .as_ref()
            .zip(self.win(wid))
            .and_then(|(desktop, w)| desktop.neighbour(w.pane().visible_entries(), step));
        if let Some(place) = next {
            self.desktop_go_to(wid, place, extend);
        }
    }

    fn on_desktop_type(&mut self, wid: WindowId, text: String) {
        let Some(mut desktop) = self.desktop.take() else {
            return;
        };
        let found = self.win(wid).and_then(|w| {
            let entries = w.pane().visible_entries();
            let idx = desktop.typed_ahead(entries, &text)?;
            Some(entries[idx].name.clone())
        });
        self.desktop = Some(desktop);
        if let Some(name) = found {
            self.desktop_go_to(wid, Place::File(name), false);
        }
    }

    fn on_desktop_special_click(&mut self, wid: WindowId, id: String, keys: Modifiers) {
        self.close_menu(wid);
        let Some(desktop) = &mut self.desktop else {
            return;
        };
        desktop.cursor = Some(Place::Special(id.clone()));
        let mut open = None;
        if keys.control {
            if !desktop.chosen.remove(&id) {
                desktop.chosen.insert(id);
            }
        } else if keys.shift {
            desktop.chosen.insert(id);
        } else {
            let now = Instant::now();
            let is_double = desktop.last_click.as_ref().is_some_and(|(last, at)| {
                *last == id && now.duration_since(*at).as_millis() <= DOUBLE_CLICK_MS
            });
            desktop.last_click = Some((id.clone(), now));
            if crate::prefs::single_click() || is_double {
                desktop.last_click = None;
                open = Some(id.clone());
            }
            desktop.chosen = HashSet::from([id]);
            if let Some(w) = self.win_mut(wid) {
                w.pane_mut().clear_selection();
            }
        }
        if let Some(special_id) = open {
            self.activate_desktop_special(wid, &special_id);
        }
    }

    fn on_desktop_special_menu(&mut self, wid: WindowId, id: String, at: (f32, f32)) {
        let Some(desktop) = &mut self.desktop else {
            return;
        };
        let special = desktop
            .specials
            .iter()
            .find(|special| special.id == id)
            .cloned();
        let is_drive = special
            .as_ref()
            .is_some_and(|item| item.device_id.is_some());
        let alone = is_drive || !desktop.chosen.contains(&id);
        if alone {
            desktop.chosen = HashSet::from([id]);
        }
        if let Some(w) = self.win_mut(wid) {
            if alone {
                w.pane_mut().clear_selection();
            }
            let paths = w.pane().selected_paths();
            w.context_menu = if is_drive || paths.is_empty() {
                special.map(|special| ContextMenu::DesktopPlace {
                    at,
                    special: Box::new(special),
                })
            } else {
                Some(ContextMenu::Item {
                    at,
                    paths,
                    by_finger: false,
                })
            };
        }
    }

    fn on_toggle_desktop_sort_reversed(&mut self, wid: WindowId) {
        self.close_menu(wid);
        crate::prefs::change_desktop(|desktop| desktop.sort_reversed = !desktop.sort_reversed);
        self.handle(Message::SettingsReloaded);
    }

    fn on_sort_desktop_now(&mut self, wid: WindowId) {
        self.close_menu(wid);
        let entries = self
            .win(wid)
            .map(|w| w.pane().visible_entries().to_vec())
            .unwrap_or_default();
        if let Some(desktop) = &mut self.desktop {
            desktop.sort_now(&entries);
        }
    }

    fn on_desktop_preview_sized(&mut self, wid: WindowId, size: (f32, f32)) {
        if let Some(desktop) = &mut self.desktop
            && desktop.win == wid
            && size.0 > 0.0
            && size.1 > 0.0
        {
            let changed = desktop.preview_size.is_none_or(|prev| {
                (prev.0 - size.0).abs() >= 1.0 || (prev.1 - size.1).abs() >= 1.0
            });
            if changed {
                desktop.preview_size = Some(size);
            }
        }
    }

    fn on_show_files(&mut self, wid: WindowId, folder: PathBuf, files: Vec<PathBuf>) {
        let pane_idx = self.win(wid).map_or(0, |w| w.tab().active_pane);
        if let Some(w) = self.win_mut(wid) {
            w.toast = None;
        }
        self.reveal_in_pane(wid, pane_idx, folder, files);
    }

    fn on_file_manager1(&mut self, req: FileManager1Request) {
        match req {
            FileManager1Request::Folders(locs) => {
                for loc in locs {
                    self.open_window(loc);
                }
            }
            FileManager1Request::Items(paths) => {
                self.open_selected_paths_by_parent(paths);
            }
            FileManager1Request::ItemProperties(paths) => {
                if paths.is_empty() {
                    return;
                }
                let sender = self.sender.clone();
                meridian_loop::Task::start(async move {
                    let entries = blocking::unblock(move || {
                        paths
                            .iter()
                            .filter_map(|p| file_utils::inspect_path(p, false))
                            .collect::<Vec<_>>()
                    })
                    .await;
                    if !entries.is_empty() {
                        sender.send(Message::FileManager1PropertiesLoaded { entries });
                    }
                })
                .detach();
            }
        }
    }

    fn on_file_manager1_properties_loaded(&mut self, entries: Vec<FileEntry>) {
        let mut iter = entries.into_iter();
        let Some(first) = iter.next() else {
            return;
        };
        let wid = self
            .preferred_window()
            .unwrap_or_else(|| self.open_window(Self::default_start_location()));
        if let Some(second) = iter.next() {
            let mut all = vec![first, second];
            all.extend(iter);
            self.open_multi_properties(wid, all);
        } else {
            self.open_properties(wid, Some(Box::new(first)));
        }
    }

    fn route_window_and_tabs(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::Noop | Message::Redraw => {}
            Message::ShowToast(wid, text) => self.toast(wid, text, None),
            Message::DropMovableChecked(wid, gen_id, movable) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(ContextMenu::Drop {
                        movable: slot,
                        check_gen,
                        ..
                    }) = &mut w.context_menu
                    && *check_gen == gen_id
                {
                    *slot = movable;
                }
            }
            Message::ConflictFilesLoaded(id, files) => {
                if let Some(asking) = self.asking.iter_mut().find(|a| a.id == id) {
                    asking.files = files.map(|pair| *pair);
                }
            }
            Message::WindowChanged {
                win,
                width,
                height,
                maximized,
                active,
            } => {
                let _ = self.on_window_changed(win, width, height, maximized, active);
            }
            Message::ClockFormatChanged(clock_24h) => {
                self.clock_24h = clock_24h;
            }
            Message::CornerScaleChanged(corner_scale) => {
                self.corner_scale = corner_scale;
            }
            Message::ToggleDetails(wid) => self.on_toggle_details(wid),
            Message::CloseWindow(wid) => self.close_window(wid),
            Message::Quit => self.on_quit(),
            Message::ForceQuit => {
                self.quit_timer = None;
                if self.quitting {
                    self.request_quit();
                }
            }
            Message::ShowOperations => self.on_show_operations(None),
            Message::NewWindow(loc) => self.on_new_window(loc),
            Message::OpenArguments(args) => self.on_open_arguments(args),
            Message::OpenTargets(targets) => self.on_open_targets(targets),
            Message::NewTab(wid, loc) => self.on_new_tab(wid, loc),
            Message::OpenTabOverview(wid) => self.on_open_tab_overview(wid),
            Message::SelectTab(wid, idx) => self.on_select_tab(wid, idx),
            Message::CloseTab(wid, idx) => self.on_close_tab(wid, idx),
            Message::OpenTabMenu(wid, index, at) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = Some(ContextMenu::Tab { at, index });
                }
            }
            Message::OpenCrumbMenu(wid, location, at) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = Some(ContextMenu::Crumb { at, location });
                }
            }
            Message::CopyLocation(wid, location) => self.on_copy_location(wid, location),
            other => return Some(other),
        }
        None
    }

    fn route_tab_reordering(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::MoveTab(wid, index, right) => self.on_move_tab(wid, index, right),
            Message::MoveTabToNewWindow(wid, index) => self.on_move_tab_to_new_window(wid, index),
            Message::DragTab(wid, index, phase) => self.on_drag_tab(wid, index, phase),
            Message::TabOver(wid, before) => {
                let _ = self.on_tab_over(wid, before);
            }
            Message::DetachTab => self.on_detach_tab(),
            Message::CloseOtherTabs(wid, index) => self.on_close_other_tabs(wid, index),
            Message::CloseActiveTab(wid) => {
                if let Some(active) = self.win(wid).map(|w| w.active_tab) {
                    App::update(self, Message::CloseTab(wid, active));
                }
            }
            Message::RestoreClosedTab(wid) => {
                if let Some(loc) = self.win_mut(wid).and_then(|w| w.closed_tabs.pop()) {
                    App::update(self, Message::NewTab(wid, Some(loc)));
                }
            }
            Message::ToggleSplitPane(wid) => self.on_toggle_split_pane(wid),
            Message::FocusPane(wid, pane_idx) => self.on_focus_pane(wid, pane_idx),
            Message::SplitSized(wid, width) => {
                let _ = self.on_split_sized(wid, width);
            }
            Message::DragSplit(wid, drag) => self.on_drag_split(wid, drag),
            other => return Some(other),
        }
        None
    }

    fn route_navigation(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::Navigate(wid, pane_idx, loc) => {
                self.navigate_pane(wid, pane_idx, loc);
            }
            Message::GoBack(wid) if self.win(wid).is_some_and(|w| w.pane().search_open) => {
                App::update(self, Message::ClearSearch(wid));
            }
            Message::GoBack(wid) => self.on_go_back(wid),
            Message::GoForward(wid) => self.on_go_forward(wid),
            Message::BackOrUp(wid) => self.on_back_or_up(wid),
            Message::GoUp(wid) => self.on_go_up(wid),
            Message::Reload(wid) => self.on_reload(wid),
            other => return Some(other),
        }
        None
    }

    fn route_location_and_search(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::StartEditLocation(wid) => self.on_start_edit_location(wid),
            Message::EditLocationInput(wid, text) => self.on_edit_location_input(wid, text),
            Message::LocationCompleted(wid, typed, suffix) => {
                self.on_location_completed(wid, typed, suffix)
            }
            Message::SubmitLocation(wid) => self.on_submit_location(wid),
            Message::CancelEditLocation(wid) => self.on_cancel_edit_location(wid),
            Message::ToggleSearch(wid) => self.on_toggle_search(wid),
            Message::SearchInput(wid, text) => self.on_search_input(wid, text),
            Message::SearchKindChanged(wid, kind) => self.on_search_kind_changed(wid, kind),
            Message::SearchDateChanged(wid, date) => self.on_search_date_changed(wid, date),
            Message::SearchMatchChanged(wid, mode) => self.on_search_match_changed(wid, mode),
            Message::SearchFiltersSized(wid, pane_idx, height) => {
                let _ = self.on_search_filters_sized(wid, pane_idx, height);
            }
            Message::ClearSearch(wid) => self.on_clear_search(wid),
            Message::FocusSearchResults(wid) => self.on_focus_search_results(wid),
            other => return Some(other),
        }
        None
    }

    fn route_background_loads(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::FolderLoaded {
                win,
                tab,
                pane,
                generation,
                entries,
                error,
                finished,
            } => self.folder_loaded(win, tab, pane, generation, entries, error, finished),
            Message::SearchLoaded {
                win,
                tab,
                pane,
                generation,
                entries,
                finished,
            } => self.search_loaded(win, tab, pane, generation, entries, finished),
            Message::SearchGone {
                win,
                tab,
                pane,
                generation,
                gone,
            } => self.on_search_gone(win, tab, pane, generation, gone),
            Message::Stop(wid) => self.on_stop(wid),
            Message::ThumbnailsReady(batch) => {
                let _ = self.on_thumbnails_ready(batch);
            }
            Message::DetailsFactsReady { win, path, facts } => {
                self.on_details_facts_ready(win, path, facts)
            }
            Message::DevicesChanged => self.refresh_devices_async(),
            Message::DevicesRefreshed(generation, devs) => {
                self.on_devices_refreshed(generation, devs);
            }
            Message::TrashFullRefreshed(full) => {
                self.on_trash_full_refreshed(full);
            }
            Message::DirWatchedChanged(dir) => {
                if dir == meridian_dirs::home() {
                    self.refresh_user_dirs_async();
                }
                if self.reload_matching_panes(&[dir]) {
                    self.refresh_trash_async();
                }
            }
            other => return Some(other),
        }
        None
    }

    fn route_view_and_zoom(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::CycleViewMode(wid) => self.on_cycle_view_mode(wid),
            Message::SetViewMode(wid, mode) => self.on_set_view_mode(wid, mode),
            Message::SetSort(wid, key, reversed) => self.on_set_sort(wid, key, reversed),
            Message::ToggleSortColumn(wid, key) => self.on_toggle_sort_column(wid, key),
            Message::ToggleHidden(wid) => self.on_toggle_hidden(wid),
            Message::ZoomIn(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    zoom_pane(w.pane_mut(), true);
                }
            }
            Message::ZoomOut(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    zoom_pane(w.pane_mut(), false);
                }
            }
            Message::ZoomPane(wid, pane_idx, steps) => self.on_zoom_pane(wid, pane_idx, steps),
            Message::ZoomReset(wid) => self.on_zoom_reset(wid),
            Message::ListScrolled(wid, pane_idx, offset) => {
                if let Some(pane) = self
                    .win_mut(wid)
                    .and_then(|w| w.tab_mut().panes.get_mut(pane_idx))
                {
                    pane.list_scroll_y = offset;
                }
            }
            other => return Some(other),
        }
        None
    }

    fn route_tree_and_columns(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::ToggleTreeDir(wid, pane_idx, dir) => {
                self.on_toggle_tree_dir(wid, pane_idx, dir)
            }
            Message::UnfoldAtCursor(wid, pane_idx, unfold) => {
                self.on_unfold_at_cursor(wid, pane_idx, unfold)
            }
            Message::TreeDirLoaded(wid, pane_idx, dir, entries) => {
                self.on_tree_dir_loaded(wid, pane_idx, dir, entries)
            }
            Message::NavigateChoosing(wid, pane_idx, location, path) => {
                self.on_navigate_choosing(wid, pane_idx, location, path)
            }
            Message::StripLoaded { win, dir, entries } => self.on_strip_loaded(win, dir, entries),
            Message::StripNextDue(wid, dir) => self.on_strip_next_due(wid, dir),
            other => return Some(other),
        }
        None
    }

    fn route_selection(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::ItemClick(wid, pane_idx, idx, mods) => {
                self.on_item_click(wid, pane_idx, idx, mods)
            }
            Message::BandSelect(wid, pane_idx, band) => {
                let _ = self.on_band_select(wid, pane_idx, band);
            }
            Message::ColumnResize(wid, pane_idx, key, width, wider, ended) => {
                self.on_column_resize(wid, pane_idx, key, width, wider, ended)
            }
            Message::Step(wid, pane_idx, to, keys) => self.on_step(wid, pane_idx, to, keys),
            Message::ToggleCursor(wid) => self.on_toggle_cursor(wid),
            Message::TypeToSearch(wid, typed) => self.on_type_to_search(wid, typed),
            Message::ItemActivate(wid, pane_idx, idx) => self.on_item_activate(wid, pane_idx, idx),
            Message::SelectAll(wid) => self.on_select_all(wid),
            Message::InvertSelection(wid) => self.on_invert_selection(wid),
            Message::ClearSelection(wid) => self.on_clear_selection(wid),
            Message::EnterSelectionMode(wid) => self.on_enter_selection_mode(wid),
            Message::ExitSelectionMode(wid) => self.on_exit_selection_mode(wid),
            Message::ToggleSelectionMode(wid) => self.on_toggle_selection_mode(wid),
            other => return Some(other),
        }
        None
    }

    fn route_context_menus(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::OpenSelected(wid) => self.on_open_selected(wid),
            Message::OpenItemMenu(wid, pane_idx, idx, at, by_finger) => {
                self.on_open_item_menu(wid, pane_idx, idx, at, by_finger)
            }
            Message::OpenBgMenu(wid, pane_idx, at) => self.on_open_bg_menu(wid, pane_idx, at),
            Message::OpenStripMenu(target) => {
                self.open_strip_menu(*target);
            }
            Message::OpenSidebarPlaceMenu(target) => self.on_open_sidebar_place_menu(*target),
            Message::OpenSidebarEmptyMenu(wid, at) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = Some(ContextMenu::SidebarEmpty { at });
                }
            }
            Message::OpenComputerTileMenu(wid, device, is_hidden, at) => {
                self.on_open_computer_tile_menu(wid, device, is_hidden, at)
            }
            Message::EditLeftOut(wid, out) => {
                let _ = self.on_edit_left_out(wid, out);
            }
            Message::DismissMenu(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                }
            }
            other => return Some(other),
        }
        None
    }

    fn route_clipboard(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::CopySelected(wid) => self.on_copy_or_cut_selected(wid, false),
            Message::CutSelected(wid) => self.on_copy_or_cut_selected(wid, true),
            Message::Paste(wid) => self.read_clipboard(wid, Pasting::Here),
            Message::PasteInto(wid, folder) => self.read_clipboard(wid, Pasting::Into(folder)),
            Message::PasteLinks(wid) => self.read_clipboard(wid, Pasting::Links),
            Message::ClipboardFilesReady(wid, pasting, Some(clip)) => {
                self.on_clipboard_files_ready_some(wid, pasting, clip)
            }
            Message::ClipboardFilesReady(wid, pasting, None) => {
                self.on_clipboard_files_ready_none(wid, pasting)
            }
            Message::ClipboardImageReady(wid, parent, image) => {
                self.on_clipboard_image_ready(wid, parent, image)
            }
            Message::ClipboardFilesLost => {
                if !self.cut.is_empty() {
                    self.cut = Rc::new(HashSet::new());
                }
            }
            Message::TransferToOtherPane(wid, is_move) => {
                self.on_transfer_to_other_pane(wid, is_move)
            }
            other => return Some(other),
        }
        None
    }

    fn route_file_actions(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::OpenInNewTabs(wid) => self.open_selected_folders(wid, false),
            Message::OpenInNewWindows(wid) => self.open_selected_folders(wid, true),
            Message::OpenItemLocation(wid, new_tab) => self.on_open_item_location(wid, new_tab),
            Message::RunSelected(wid) => self.on_run_selected(wid),
            Message::SetStarred(wid, paths, starred) => self.on_set_starred(wid, paths, starred),
            Message::OpenNewFolderWithSelection(wid) => self.on_open_new_folder_with_selection(wid),
            other => return Some(other),
        }
        None
    }

    fn route_delete_and_links(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::TrashSelected(wid) => self.on_trash_selected(wid),
            Message::RestoreSelected(wid) => self.on_restore_selected(wid),
            Message::AskDeleteSelected(wid) => self.on_ask_delete_selected(wid),
            Message::ConfirmDelete(wid) => self.on_confirm_delete(wid),
            Message::AskEmptyTrash(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.dialog = Some(WindowDialog::ConfirmEmptyTrash);
                }
            }
            Message::ConfirmEmptyTrash(wid) => self.on_confirm_empty_trash(wid),
            Message::CreateLink(wid) => self.on_create_link(wid),
            Message::OpenTerminal(wid, dir) => self.on_open_terminal(wid, dir),
            Message::ToggleStar(wid, path) => self.on_toggle_star(wid, path),
            other => return Some(other),
        }
        None
    }

    fn route_icons_and_tags(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::PickIcon(wid, folder) => self.on_pick_icon(wid, folder),
            Message::SetIcon(wid, folder, picture) => self.on_set_icon(wid, folder, picture),
            Message::IconSet(wid, folder, set) => self.on_icon_set(wid, folder, set),
            message @ (Message::TagFiles(..)
            | Message::Tagged(..)
            | Message::SetTagColour(..)
            | Message::OpenTagColour(..)
            | Message::TagColourInput(..)
            | Message::TagColourPicked(..)
            | Message::TagColourClosed(..)
            | Message::OpenNewTag(..)
            | Message::NewTagInput(..)
            | Message::NewTagColour(..)
            | Message::ConfirmNewTag(..)
            | Message::AskRemoveTag(..)
            | Message::ConfirmRemoveTag(..)
            | Message::Retagged(..)
            | Message::OpenRenamePlace(..)
            | Message::RenamePlaceInput(..)
            | Message::ConfirmRenamePlace(..)) => self.tags_message(message),
            other => return Some(other),
        }
        None
    }

    fn route_sidebar_and_bookmarks(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::AddBookmark(wid, loc) => self.on_add_bookmark(wid, loc),
            Message::MoveBookmark(moved, anchor, after) => {
                crate::bookmarks::move_to(&moved, Some((&anchor, after)));
            }
            Message::MoveTag(moved, anchor, after) => {
                crate::tags::move_to(&moved, Some((&anchor, after)));
            }
            Message::DragSidebarItem(wid, section, item, index, phase) => {
                self.on_drag_sidebar_item(wid, section, item, index, phase)
            }
            Message::SidebarItemOver(wid, section, before) => {
                let _ = self.on_sidebar_item_over(wid, section, before);
            }
            Message::DropSidebarItem(wid, section, slot, fallback) => {
                self.on_drop_sidebar_item(wid, section, slot, fallback)
            }
            Message::BookmarkFolders(wid, paths) => self.on_bookmark_folders(wid, paths),
            Message::RemoveBookmark(wid, loc) => self.on_remove_bookmark(wid, loc),
            Message::ExtractSelected(wid) => self.on_extract_selected(wid),
            Message::RunDropIn(wid, entry, paths) => self.on_run_drop_in(wid, *entry, paths),
            Message::CreateFromTemplate(wid, template) => {
                self.on_create_from_template(wid, template)
            }
            Message::DropFiles(dropped) => self.apply_drop_files(*dropped),
            Message::DropAs(wid, dest, sources, choice) => {
                self.on_drop_as(wid, dest, sources, choice)
            }
            Message::Undo(wid) => self.undo(wid),
            Message::Redo(wid) => self.redo(wid),
            other => return Some(other),
        }
        None
    }

    fn route_devices_and_prefs_dialog(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::HideSidebarPlace(wid, key, hide) => self.on_hide_sidebar_place(wid, key, hide),
            Message::ToggleSidebarShowHidden(wid) => self.on_toggle_sidebar_show_hidden(wid),
            Message::HideComputerPlace(wid, key, hide) => {
                self.on_hide_computer_place(wid, key, hide)
            }
            Message::ToggleComputerShowHidden(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.pane_mut().computer_show_hidden = !w.pane().computer_show_hidden;
                }
            }
            Message::ActivateDevice(wid, dev) => self.on_activate_device(wid, dev),
            Message::EjectDevice(wid, dev) => self.eject_device(wid, *dev, false),
            Message::ForceEjectDevice(wid, dev) => self.eject_device(wid, *dev, true),
            Message::LockDevice(wid, dev) => self.lock_device(wid, *dev, false),
            Message::ForceLockDevice(wid, dev) => self.lock_device(wid, *dev, true),
            Message::QueueDeviceAction(wid, dev, action) => {
                self.queue_device_action(wid, *dev, action)
            }
            Message::CancelTransfersAndDeviceAction(wid, dev, action) => {
                self.cancel_transfers_and_device_action(wid, *dev, action)
            }
            Message::DeviceOpSlow(wid, busy_key, token, name) => {
                self.on_device_op_slow(wid, busy_key, token, name)
            }
            Message::DeviceMounted(wid, busy_key, res) => {
                self.on_device_mounted(wid, busy_key, res)
            }
            Message::DesktopDeviceMounted(wid, object_path, open, res) => {
                self.on_desktop_device_mounted(wid, object_path, open, res)
            }
            Message::DeviceLocked(wid, device, forced, res) => {
                self.on_device_locked(wid, device, forced, res)
            }
            Message::DeviceUnmounted(wid, busy_key, force_target, device, res) => {
                self.on_device_unmounted_with_force(wid, busy_key, force_target, device, res)
            }
            Message::ForceDisconnect(wid, mount_id, _name) => {
                self.on_force_disconnect(wid, mount_id)
            }
            Message::ForgetServer(wid, uri) => self.on_forget_server(wid, uri),
            Message::OpenConnectServer(wid) => self.on_open_connect_server(wid),
            Message::ConnectServerAction(wid, action) => self.on_connect_server_action(wid, action),
            Message::VfsPromptRequested(wid, request, reply) => {
                self.on_vfs_prompt_requested(wid, *request, reply)
            }
            Message::VfsPromptAction(wid, action) => self.on_vfs_prompt_action(wid, action),
            Message::VfsMounted {
                win,
                tab,
                pane,
                generation,
                target,
                from_connect,
                outcome,
            } => self.on_vfs_mounted(win, tab, pane, generation, target, from_connect, outcome),
            Message::VfsDiscoveredRefreshed(entries) => self.on_vfs_discovered_refreshed(entries),
            Message::VfsEventReceived(event) => self.on_vfs_event(event),
            Message::OpenPreferences(wid) => self.handle(Message::OpenPreferencesAt(wid, 0)),
            Message::OpenPreferencesAt(wid, page) => self.on_open_preferences_at(wid, page),
            Message::SetPreferencesPage(wid, page) => self.on_set_preferences_page(wid, page),
            Message::SetPreferencesSearch(wid, query) => {
                self.on_set_preferences_search(wid, query);
            }
            other => return Some(other),
        }
        None
    }

    fn route_properties(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::OpenProperties(wid, explicit) => self.open_properties(wid, explicit),
            Message::OpenPropertiesForPath(wid, path) => self.open_properties_for_path(wid, path),
            Message::PropertiesTargetLoaded(wid, gen_id, entry) => {
                if gen_id == self.props_open_gen
                    && let Some(entry) = entry
                {
                    self.open_single_properties(wid, *entry);
                }
            }
            Message::SetPropertiesPage(wid, page) => self.on_set_properties_page(wid, page),
            Message::PropertiesDiskReady(wid, path, facts) => {
                self.on_properties_disk_ready(wid, path, facts)
            }
            Message::OpenInDisks(device) => self.on_open_in_disks(device),
            Message::PropertiesSummaryReady(wid, generation, bytes, count) => {
                self.on_properties_summary_ready(wid, generation, bytes, count)
            }
            Message::RevealFromProperties(wid, dir, select) => {
                self.on_reveal_from_properties(wid, dir, select)
            }
            other => return Some(other),
        }
        None
    }

    fn route_permissions(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::ToggleExecutableBit(wid, path) => self.on_toggle_executable_bit(wid, path),
            Message::ModeApplied(wid, path, mode, ok) => self.on_mode_applied(wid, path, mode, ok),
            Message::FolderModeRefreshed(folder, mode) => {
                self.on_folder_mode_refreshed(folder, mode)
            }
            Message::SetAccessLevel(wid, shift, level) => {
                self.on_set_access_level(wid, shift, level)
            }
            Message::OpenEnclosedAccess(wid) => self.on_open_enclosed_access(wid),
            Message::SetEnclosedAccess(wid, folders, class, choice) => {
                self.on_set_enclosed_access(wid, folders, class, choice)
            }
            Message::DismissEnclosedAccess(wid) => self.on_dismiss_enclosed_access(wid),
            Message::ConfirmEnclosedAccess(wid) => self.on_confirm_enclosed_access(wid),
            other => return Some(other),
        }
        None
    }

    fn route_preview(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::OpenPreview(wid) => self.on_open_preview(wid),
            Message::PreviewStep(wid, delta) => self.on_preview_step(wid, delta),
            Message::PreviewSettled(wid, generation) => self.on_preview_settled(wid, generation),
            Message::PreviewLoaded {
                win,
                generation,
                shown,
            } => self.on_preview_loaded(win, generation, shown),
            Message::PreviewReveal(wid, generation) => self.on_preview_reveal(wid, generation),
            Message::PreviewPictureRead {
                win,
                generation,
                path,
            } => self.on_preview_picture_read(win, generation, path),
            Message::PreviewOpen(wid) => self.on_preview_open(wid),
            other => return Some(other),
        }
        None
    }

    fn route_preview_viewport(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::PreviewPage(wid, delta) => self.on_preview_page(wid, delta),
            Message::PreviewPageDrawn {
                win,
                generation,
                page,
                drawn,
            } => self.on_preview_page_drawn(win, generation, page, drawn),
            Message::PreviewZoom(wid, step) => self.on_preview_zoom(wid, step),
            Message::PreviewZoomToggle(wid) => self.on_preview_zoom_toggle(wid),
            Message::PreviewPinch(wid, pinch) => self.on_preview_pinch(wid, pinch),
            Message::PreviewScroll(wid, delta) => self.on_preview_scroll(wid, delta),
            Message::PreviewPan(wid, drag) => self.on_preview_pan(wid, drag),
            Message::PreviewVideo(wid, event) => self.on_preview_video(wid, event),
            Message::PreviewVideoTick(wid, generation) => {
                self.on_preview_video_tick(wid, generation)
            }
            other => return Some(other),
        }
        None
    }

    fn route_create_and_rename(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::OpenNewFolder(wid) => self.on_open_new_folder(wid),
            Message::NewFolderInput(wid, name) => self.on_new_folder_input(wid, name),
            Message::ConfirmNewFolder(wid) => self.on_confirm_new_folder(wid),
            Message::OpenNewFile(wid) => self.on_open_new_file(wid),
            Message::NewFileInput(wid, name) => self.on_new_file_input(wid, name),
            Message::ConfirmNewFile(wid) => self.on_confirm_new_file(wid),
            Message::OpenRename(wid) => self.on_open_rename(wid),
            Message::RenameInput(wid, name) => self.on_rename_input(wid, name),
            Message::ConfirmRename(wid) => self.on_confirm_rename(wid),
            other => return Some(other),
        }
        None
    }

    fn route_batch_rename(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::BatchRenameMode(wid, m) => self.on_batch_rename_mode(wid, m),
            Message::BatchRenameFind(wid, s) => self.on_batch_rename_find(wid, s),
            Message::BatchRenameReplace(wid, s) => self.on_batch_rename_replace(wid, s),
            Message::BatchRenameAdd(wid, s) => self.on_batch_rename_add(wid, s),
            Message::BatchRenameAtEnd(wid, v) => self.on_batch_rename_at_end(wid, v),
            Message::BatchRenamePrefix(wid, s) => self.on_batch_rename_prefix(wid, s),
            Message::BatchRenameStart(wid, v) => self.on_batch_rename_start(wid, v),
            Message::BatchRenamePad(wid, v) => self.on_batch_rename_pad(wid, v),
            Message::ConfirmBatchRename(wid) => self.on_confirm_batch_rename(wid),
            other => return Some(other),
        }
        None
    }

    fn route_compress(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::OpenCompress(wid) => self.on_open_compress(wid),
            Message::CompressName(wid, name) => self.on_compress_name(wid, name),
            Message::CompressFormat(wid, idx) => self.on_compress_format(wid, idx),
            Message::ConfirmCompress(wid) => self.on_confirm_compress(wid),
            other => return Some(other),
        }
        None
    }

    fn route_folder_chooser(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::OpenFolderChooser(wid, purpose) => self.on_open_folder_chooser(wid, purpose),
            Message::FolderChooserOpen(wid, dir) => self.on_folder_chooser_open(wid, dir),
            Message::FolderChooserLoaded {
                win,
                generation,
                dir,
                entries,
            } => self.on_folder_chooser_loaded(win, generation, dir, entries),
            Message::FolderChooserSelect(wid, idx) => self.on_folder_chooser_select(wid, idx),
            Message::ConfirmFolderChooser(wid) => self.on_confirm_folder_chooser(wid),
            other => return Some(other),
        }
        None
    }

    fn route_open_with_and_unlock(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::OpenWithDialog(wid, paths, mime) => self.on_open_with_dialog(wid, paths, mime),
            Message::OpenWithSearch(wid, s) => self.on_open_with_search(wid, s),
            Message::OpenWithToggleDefault(wid) => self.on_open_with_toggle_default(wid),
            Message::OpenWithToggleAll(wid) => self.on_open_with_toggle_all(wid),
            Message::OpenWithChoose(wid, id) => self.on_open_with_choose(wid, id),
            Message::OpenWithPick(wid, app) => self.on_open_with_pick(wid, *app),
            Message::ConfirmTrustExecutable(wid, path) => {
                self.on_confirm_trust_executable(wid, path)
            }
            Message::UnlockPassphrase(wid, secret) => self.on_unlock_passphrase(wid, secret),
            Message::ConfirmUnlock(wid) => self.on_confirm_unlock(wid),
            other => return Some(other),
        }
        None
    }

    fn route_view_dialogs(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::OpenVisibleColumns(wid) => self.on_open_visible_columns(wid),
            Message::ToggleColumn(key) => self.on_toggle_column(key),
            Message::OpenCaptions(wid) => self.on_open_captions(wid),
            Message::SetCaption(line, key) => self.on_set_caption(line, key),
            Message::OpenSelectPattern(wid) => self.on_open_select_pattern(wid),
            Message::SelectPatternInput(wid, p) => self.on_select_pattern_input(wid, p),
            Message::ConfirmSelectPattern(wid) => self.on_confirm_select_pattern(wid),
            Message::PauseJob(id) => self.pause_job(id),
            Message::ResumeJob(id) => self.resume_job(id),
            Message::CancelJob(id) => {
                self.jobs.cancel(id);
            }
            Message::DismissDialog(wid) => self.on_dismiss_dialog(wid),
            Message::DismissToast(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.toast = None;
                }
            }
            other => return Some(other),
        }
        None
    }

    fn route_general_preferences(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::PrefSizeUnits(u) => crate::prefs::change_general(|g| g.size_units = u),
            Message::PrefClickPolicy(p) => crate::prefs::change_general(|g| g.click_policy = p),
            Message::PrefDateFormat(f) => crate::prefs::change_general(|g| g.date_format = f),
            Message::PrefFoldersFirst => self.on_pref_folders_first(),
            Message::PrefTreeView => self.on_pref_tree_view(),
            Message::PrefColumnView => {
                crate::prefs::change_views(|v| v.use_column_view = !v.use_column_view);
            }
            Message::PrefRememberView => {
                crate::prefs::change_views(|v| v.remember_view = !v.remember_view);
            }
            Message::PrefGuessView => crate::prefs::change_views(|v| v.guess_view = !v.guess_view),
            Message::PrefShowRoot => crate::prefs::change_views(|v| v.show_root = !v.show_root),
            Message::PrefShowFavorites => {
                crate::prefs::change_views(|v| v.show_favorites = !v.show_favorites);
            }
            Message::PrefShowComputer => {
                crate::prefs::change_views(|v| v.show_computer = !v.show_computer);
            }
            Message::PrefShowComputerSummary => {
                crate::prefs::change_views(|v| v.show_computer_summary = !v.show_computer_summary);
            }
            Message::PrefUseNetwork => {
                crate::prefs::change_views(|v| v.use_network = !v.use_network);
                self.refresh_devices_async();
            }
            Message::PrefStartLocation(s) => crate::prefs::change_views(|v| v.start_location = s),
            Message::PrefUseTags => crate::prefs::change_views(|v| v.use_tags = !v.use_tags),
            Message::PrefThumbnails(s) => crate::prefs::change_general(|g| g.thumbnails = s),
            Message::PrefRecursiveSearch(s) => {
                crate::prefs::change_general(|g| g.recursive_search = s);
                let active: Vec<WindowId> = self
                    .windows
                    .iter()
                    .filter(|w| {
                        let pane = w.pane();
                        pane.search_open && !pane.search.is_empty()
                    })
                    .map(|w| w.id)
                    .collect();
                for wid in active {
                    self.trigger_search(wid, false);
                }
            }
            Message::PrefItemCounts(s) => crate::prefs::change_general(|g| g.item_counts = s),
            Message::PrefThumbnailLimit(mb) => {
                crate::prefs::change_general(|g| g.thumbnail_limit = mb.clamp(1.0, 500.0) as u32);
            }
            Message::PrefAskOnDrop => {
                crate::prefs::change_general(|g| g.ask_on_drop = !g.ask_on_drop)
            }
            other => return Some(other),
        }
        None
    }

    fn route_menu_preferences(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::PrefShowDeletePerm => {
                crate::prefs::change_general(|g| {
                    g.show_delete_permanently = !g.show_delete_permanently;
                });
            }
            Message::PrefShowCreateLink => {
                crate::prefs::change_general(|g| g.show_create_link = !g.show_create_link);
            }
            Message::PrefShowOpenNewTab => {
                crate::prefs::change_general(|g| g.show_open_new_tab = !g.show_open_new_tab);
            }
            Message::PrefShowOpenNewWindow => {
                crate::prefs::change_general(|g| g.show_open_new_window = !g.show_open_new_window);
            }
            Message::PrefShowCopyTo => {
                crate::prefs::change_general(|g| g.show_copy_to = !g.show_copy_to);
            }
            Message::PrefShowMoveTo => {
                crate::prefs::change_general(|g| g.show_move_to = !g.show_move_to);
            }
            Message::PrefTerminal(term) => {
                crate::prefs::change_general(|g| g.terminal = term);
            }
            other => return Some(other),
        }
        None
    }

    fn route_desktop_preferences(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::PrefDesktopArrangement(a) => {
                crate::prefs::change_desktop(|d| d.arrangement = a);
            }
            Message::PrefDesktopSortKey(key) => {
                crate::prefs::change_desktop(|d| d.sort_key = key);
            }
            Message::PrefDesktopSortReversed => {
                crate::prefs::change_desktop(|d| d.sort_reversed = !d.sort_reversed);
            }
            Message::PrefDesktopAlignment(a) => {
                crate::prefs::change_desktop(|d| d.alignment = a);
            }
            Message::PrefDesktopIconSize(v) => {
                crate::prefs::change_desktop(|d| d.icon_size = v.clamp(32.0, 128.0) as u32);
            }
            Message::PrefDesktopIconSpacing(v) => {
                crate::prefs::change_desktop(|d| d.icon_spacing = v.clamp(0.0, 64.0) as u32);
            }
            Message::PrefDesktopShowHome => {
                crate::prefs::change_desktop(|d| d.show_home = !d.show_home);
            }
            Message::PrefDesktopShowTrash => {
                crate::prefs::change_desktop(|d| d.show_trash = !d.show_trash);
            }
            Message::PrefDesktopShowDrives => {
                crate::prefs::change_desktop(|d| d.show_drives = !d.show_drives);
            }
            Message::PrefDesktopEveryDisplay => {
                crate::prefs::change_desktop(|d| d.every_display = !d.every_display);
            }
            Message::PrefDesktopMainDisplay(display) => {
                crate::prefs::change_desktop(|d| d.main_display = display);
            }
            Message::PrefDesktopShowCaptions => {
                crate::prefs::change_desktop(|d| d.show_captions = !d.show_captions);
            }
            Message::SettingsReloaded => {
                self.on_settings_reloaded();
                self.refresh_user_dirs_async();
            }
            other => return Some(other),
        }
        None
    }

    fn route_desktop_events(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::DesktopOutputs(outputs) => {
                if let Some(desktop) = &mut self.desktop {
                    desktop.set_outputs(outputs);
                }
            }
            Message::DesktopPlaceFacts(facts) => {
                self.on_desktop_place_facts(facts);
            }
            Message::DesktopOn(output, message) => self.dispatch_desktop_on(output, *message),
            Message::DragBegan(wid, _, uris) => {
                self.close_menu(wid);
                self.dragging_win = Some(wid);
                self.dragging = Rc::new(uris.iter().cloned().collect());
            }
            Message::DragEnded(_, refused) => self.clear_drag_marks(refused),
            Message::DesktopPlaceDrag(wid, id, drag) => self.drag_desktop_place(wid, id, drag),
            Message::DesktopPlacesDropped(wid, at) => self.on_desktop_places_dropped(wid, at),
            Message::DesktopBand(wid, drag) => self.band_desktop(wid, drag),
            Message::DesktopStep(wid, step, extend) => self.on_desktop_step(wid, step, extend),
            Message::DesktopType(wid, text) => self.on_desktop_type(wid, text),
            Message::DesktopSpecialClick(wid, id, keys) => {
                self.on_desktop_special_click(wid, id, keys)
            }
            other => return Some(other),
        }
        None
    }

    fn route_desktop_menus_and_jobs(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::DesktopSpecialMenu(wid, id, at) => self.on_desktop_special_menu(wid, id, at),
            Message::DesktopOpenSpecial(wid, id) => self.activate_desktop_special(wid, &id),
            Message::DesktopMountDevice(wid, dev, open) => {
                self.mount_desktop_device(wid, *dev, open)
            }
            Message::SetDesktopArrangement(wid, arrangement) => {
                self.close_menu(wid);
                crate::prefs::change_desktop(|desktop| desktop.arrangement = arrangement);
            }
            Message::SetDesktopSort(wid, key) => {
                self.close_menu(wid);
                crate::prefs::change_desktop(|desktop| desktop.sort_key = key);
                self.handle(Message::SettingsReloaded);
            }
            Message::ToggleDesktopSortReversed(wid) => self.on_toggle_desktop_sort_reversed(wid),
            Message::SortDesktopNow(wid) => self.on_sort_desktop_now(wid),
            Message::DesktopPreviewSized(wid, size) => self.on_desktop_preview_sized(wid, size),
            Message::DesktopContextMenuKey(wid) => self.open_desktop_context_menu_from_key(wid),
            Message::DesktopBehind(output, light) => {
                if let Some(desktop) = &mut self.desktop {
                    let _ = desktop.set_behind(output, light);
                }
            }
            Message::QuestionName(name) => self.edit_question(|asking| asking.rename = name),
            Message::QuestionApplyAll => {
                self.edit_question(|asking| asking.apply_all = !asking.apply_all)
            }
            Message::QuestionPassword(password) => {
                self.edit_question(|asking| asking.password = password);
            }
            Message::Answer(reply) => self.answer(reply),
            Message::ForgetFinishedJobs => self.forget_finished_jobs(),
            Message::ShowFiles(wid, folder, files) => self.on_show_files(wid, folder, files),
            Message::JobEventReceived(slot) => {
                if let Some(event) = slot.lock().ok().and_then(|mut g| g.take()) {
                    self.job_event(event);
                }
            }
            Message::TransferEvent(event) => self.on_transfer_event(event),
            Message::TransfersFlushed => self.on_transfers_flushed(),
            Message::NotificationAction(action) => self.on_notification_action(action),
            Message::BackgroundNotifyDone => self.on_background_notify_done(),
            other => return Some(other),
        }
        None
    }

    fn route_file_manager1(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::FileManager1(req) => self.on_file_manager1(req),
            Message::FileManager1PropertiesLoaded { entries } => {
                self.on_file_manager1_properties_loaded(entries);
            }
            other => return Some(other),
        }
        None
    }

    fn route_workspace_messages(&mut self, message: Message) -> Option<Message> {
        let message = self.route_window_and_tabs(message)?;
        let message = self.route_tab_reordering(message)?;
        let message = self.route_navigation(message)?;
        let message = self.route_location_and_search(message)?;
        let message = self.route_background_loads(message)?;
        let message = self.route_view_and_zoom(message)?;
        let message = self.route_tree_and_columns(message)?;
        Some(message)
    }

    fn route_interaction_messages(&mut self, message: Message) -> Option<Message> {
        let message = self.route_selection(message)?;
        let message = self.route_context_menus(message)?;
        let message = self.route_clipboard(message)?;
        let message = self.route_file_actions(message)?;
        let message = self.route_delete_and_links(message)?;
        let message = self.route_icons_and_tags(message)?;
        let message = self.route_sidebar_and_bookmarks(message)?;
        let message = self.route_devices_and_prefs_dialog(message)?;
        Some(message)
    }

    fn route_dialog_and_preview_messages(&mut self, message: Message) -> Option<Message> {
        let message = self.route_properties(message)?;
        let message = self.route_permissions(message)?;
        let message = self.route_preview(message)?;
        let message = self.route_preview_viewport(message)?;
        let message = self.route_create_and_rename(message)?;
        let message = self.route_batch_rename(message)?;
        let message = self.route_compress(message)?;
        let message = self.route_folder_chooser(message)?;
        let message = self.route_open_with_and_unlock(message)?;
        let message = self.route_view_dialogs(message)?;
        Some(message)
    }

    fn route_settings_and_desktop_messages(&mut self, message: Message) -> Option<Message> {
        let message = self.route_general_preferences(message)?;
        let message = self.route_menu_preferences(message)?;
        let message = self.route_desktop_preferences(message)?;
        let message = self.route_desktop_events(message)?;
        let message = self.route_desktop_menus_and_jobs(message)?;
        let message = self.route_file_manager1(message)?;
        Some(message)
    }

    fn handle(&mut self, message: Message) {
        if let Message::InPane(wid, pane_idx, inner) = message {
            self.activate_pane(wid, pane_idx);
            self.handle(*inner);
            return;
        }
        let Some(message) = self.route_workspace_messages(message) else {
            return;
        };
        let Some(message) = self.route_interaction_messages(message) else {
            return;
        };
        let Some(message) = self.route_dialog_and_preview_messages(message) else {
            return;
        };
        let remaining = self.route_settings_and_desktop_messages(message);
        debug_assert!(remaining.is_none(), "unhandled spiral message");
    }
    fn build_subscriptions(&self) -> Vec<Subscription<Message>> {
        let s = crate::prefs::settings();
        let mut subs = vec![
            s.followed::<General>().map(|_| Message::SettingsReloaded),
            s.followed::<Views>().map(|_| Message::SettingsReloaded),
            s.followed::<DesktopPrefs>()
                .map(|_| Message::SettingsReloaded),
        ];
        if let Some(notifier) = &self.notifier {
            subs.push(notifier.actions().map(Message::NotificationAction));
        }
        subs
    }
}

impl App for SpiralApp {
    type Message = Message;

    fn shows(&self) -> bool {
        false
    }

    fn update(&mut self, message: Message) {
        self.handle(message);
        self.sync_discovery_lease();
        self.follow_strips();
        self.keep_desktop_places();
        self.sync_watched_dirs();
    }

    fn update_changed(&mut self, message: Message) -> bool {
        match message {
            Message::Noop => false,
            Message::DesktopOn(output, inner) => match *inner {
                Message::Noop => false,
                Message::DesktopPlaceDrag(_, _, drag)
                    if drag.phase == meridian_toolkit::DragPhase::Moved =>
                {
                    false
                }
                other => {
                    App::update(self, Message::DesktopOn(output, Box::new(other)));
                    true
                }
            },
            Message::DesktopPlaceDrag(_, _, drag)
                if drag.phase == meridian_toolkit::DragPhase::Moved =>
            {
                false
            }
            Message::DesktopBehind(output, light) => self
                .desktop
                .as_mut()
                .is_some_and(|desktop| desktop.set_behind(output, light)),
            Message::WindowChanged {
                win,
                width,
                height,
                maximized,
                active,
            } => self.on_window_changed(win, width, height, maximized, active),
            Message::ClockFormatChanged(clock_24h) => {
                let changed = self.clock_24h != clock_24h;
                self.clock_24h = clock_24h;
                changed
            }
            Message::CornerScaleChanged(corner_scale) => {
                let changed = (self.corner_scale - corner_scale).abs() > 1e-4;
                self.corner_scale = corner_scale;
                changed
            }
            Message::ListScrolled(wid, pane_idx, offset) => {
                if let Some(pane) = self
                    .win_mut(wid)
                    .and_then(|w| w.tab_mut().panes.get_mut(pane_idx))
                {
                    pane.list_scroll_y = offset;
                }
                false
            }
            Message::DevicesChanged => {
                self.refresh_devices_async();
                false
            }
            Message::DevicesRefreshed(generation, devs) => {
                if self.on_devices_refreshed(generation, devs) {
                    self.keep_desktop_places();
                    true
                } else {
                    false
                }
            }
            Message::TrashFullRefreshed(full) => {
                if self.on_trash_full_refreshed(full) {
                    self.keep_desktop_places();
                    true
                } else {
                    false
                }
            }
            Message::DesktopPlaceFacts(facts) => self.on_desktop_place_facts(facts),
            Message::ThumbnailsReady(batch) => self.on_thumbnails_ready(batch),
            Message::DragTab(_, _, DragPhase::Moved)
            | Message::DragSidebarItem(_, _, _, _, DragPhase::Moved) => false,
            Message::TabOver(wid, before) => {
                if self.on_tab_over(wid, before) {
                    self.sync_discovery_lease();
                    self.follow_strips();
                    self.keep_desktop_places();
                    self.sync_watched_dirs();
                    true
                } else {
                    false
                }
            }
            Message::SidebarItemOver(wid, section, before) => {
                self.on_sidebar_item_over(wid, section, before)
            }
            Message::SplitSized(wid, width) => self.on_split_sized(wid, width),
            Message::SearchFiltersSized(wid, pane_idx, height) => {
                self.on_search_filters_sized(wid, pane_idx, height)
            }
            Message::EditLeftOut(wid, out) => self.on_edit_left_out(wid, out),
            Message::BandSelect(wid, pane_idx, band) => {
                if self.on_band_select(wid, pane_idx, band) {
                    self.sync_discovery_lease();
                    self.follow_strips();
                    self.keep_desktop_places();
                    self.sync_watched_dirs();
                    true
                } else {
                    false
                }
            }
            Message::DirWatchedChanged(dir) => {
                if dir == meridian_dirs::home() {
                    self.refresh_user_dirs_async();
                }
                let active_changed = self.reload_matching_panes(&[dir]);
                if active_changed {
                    self.refresh_trash_async();
                }
                self.sync_watched_dirs();
                active_changed
            }
            other => {
                App::update(self, other);
                true
            }
        }
    }

    fn subscriptions(&self, _cx: &Context) -> Vec<Subscription<Message>> {
        self.build_subscriptions()
    }

    fn body(&self, _cx: &Context) -> Body<Message> {
        Body::page(Page::new(meridian_toolkit::empty()))
    }

    fn windows(&self) -> Vec<ExtraWindow<Message>> {
        let wp = crate::prefs::with_window(|wp| (wp.width, wp.height, wp.maximized));
        // Emit the active or newly opened window first so Program::present activates it.
        let preferred = self.active_window.filter(|id| {
            self.windows
                .iter()
                .any(|win| win.id == *id && win.kind == WindowKind::Window)
        });
        self.windows
            .iter()
            .filter(|win| win.kind == WindowKind::Window && Some(win.id) == preferred)
            .chain(
                self.windows
                    .iter()
                    .filter(|win| win.kind == WindowKind::Window && Some(win.id) != preferred),
            )
            .map(|win| self.file_extra_window(win, wp))
            .collect()
    }
}

impl Component for SpiralApp {
    type Message = Message;

    fn choices(
        &self,
        session: meridian_toolkit::style::Choices,
    ) -> meridian_toolkit::style::Choices {
        if self.desktop.is_some() {
            session.for_shell()
        } else {
            meridian_toolkit::style::Choices {
                app: true,
                ..session
            }
        }
    }

    fn update(&mut self, message: Message) {
        App::update(self, message);
    }

    fn update_changed(&mut self, message: Message) -> bool {
        App::update_changed(self, message)
    }

    fn subscriptions(&self, _cx: &Context) -> Vec<Subscription<Message>> {
        self.build_subscriptions()
    }

    fn view(&self, cx: &Context) -> Vec<Surface<Message>> {
        let clock_24h = cx.clock_24h();
        self.windows
            .iter()
            .filter(|win| win.kind == WindowKind::Desktop)
            .flat_map(|win| self.desktop_window_surfaces(win, clock_24h))
            .collect()
    }
}

struct ParsedLaunchArgs {
    quit: bool,
    mode: LaunchMode,
    has_positional: bool,
}

fn spawn_transfers_rx_task(
    rx: async_channel::Receiver<transfers::TransferEvent>,
    sender: Sender<Message>,
) -> meridian_loop::Task {
    meridian_loop::Task::start(async move {
        while let Ok(event) = rx.recv().await {
            sender.send(Message::TransferEvent(event));
        }
        sender.send(Message::TransferEvent(transfers::TransferEvent::Shown(
            false,
        )));
    })
}

fn parse_launch_args(args: &[String]) -> ParsedLaunchArgs {
    let mut quit = false;
    let mut mode = LaunchMode::Tabs;
    let mut has_positional = false;
    let mut literal = false;
    for arg in args {
        if !literal {
            if arg == "--" {
                literal = true;
                continue;
            }
            match arg.as_str() {
                "-q" | "--quit" => {
                    quit = true;
                    continue;
                }
                "-s" | "--select" => {
                    mode = LaunchMode::Select;
                    continue;
                }
                "-w" | "--new-window" => {
                    if mode != LaunchMode::Select {
                        mode = LaunchMode::Windows;
                    }
                    continue;
                }
                other if other.starts_with('-') => continue,
                _ => {}
            }
        }
        if !arg.is_empty() {
            has_positional = true;
        }
    }
    ParsedLaunchArgs {
        quit,
        mode,
        has_positional,
    }
}

fn location_of_target(target: OpenTarget) -> Option<Location> {
    match target {
        OpenTarget::Path(path) => Some(Location::Path(path)),
        OpenTarget::Uri(uri) => Location::from_uri(&uri),
    }
}

/// Splits a non-directory file or broken-symlink location into its parent
/// folder and target path so opening it in a tab or window reveals the item.
fn split_file_target(loc: Location) -> (Location, Option<PathBuf>) {
    if let Location::Path(ref path) = loc
        && fs::symlink_metadata(path).is_ok()
        && !path.is_dir()
        && let Some(parent) = path.parent()
    {
        return (Location::Path(parent.to_path_buf()), Some(path.clone()));
    }
    (loc, None)
}

/// The keys of a file manager window, on its `body`. Kept out of the view so
/// that its many messages do not swell the stack the view's dialogs build on.
fn window_shortcuts(mut body: Body<Message>, win: &WindowState) -> Body<Message> {
    let wid = win.id;
    let pane = win.pane();
    for (accel, msg) in [
        ("<Control>n", Message::NewWindow(None)),
        ("<Control>t", Message::NewTab(wid, None)),
        ("<Control>w", Message::CloseActiveTab(wid)),
        ("<Control><Shift>t", Message::RestoreClosedTab(wid)),
        ("<Control>l", Message::StartEditLocation(wid)),
        ("<Control>f", Message::ToggleSearch(wid)),
        ("<Control>h", Message::ToggleHidden(wid)),
        ("<Control>r", Message::Reload(wid)),
        ("F5", Message::Reload(wid)),
        ("F3", Message::ToggleSplitPane(wid)),
        ("F2", Message::OpenRename(wid)),
        ("<Control><Shift>n", Message::OpenNewFolder(wid)),
        ("<Control>c", Message::CopySelected(wid)),
        ("<Control>x", Message::CutSelected(wid)),
        ("<Control>v", Message::Paste(wid)),
        (
            "<Control><Shift>c",
            Message::TransferToOtherPane(wid, false),
        ),
        ("<Control><Shift>x", Message::TransferToOtherPane(wid, true)),
        ("<Control>a", Message::SelectAll(wid)),
        ("<Control>space", Message::ToggleCursor(wid)),
        ("<Control>z", Message::Undo(wid)),
        ("<Control><Shift>z", Message::Redo(wid)),
        ("<Control>s", Message::OpenSelectPattern(wid)),
        ("<Control><Shift>s", Message::ToggleSelectionMode(wid)),
        ("<Control>comma", Message::OpenPreferences(wid)),
        ("<Control>1", Message::SetViewMode(wid, ViewMode::Grid)),
        ("<Control>2", Message::SetViewMode(wid, ViewMode::List)),
        ("<Control>3", Message::SetViewMode(wid, ViewMode::Columns)),
        ("<Control>plus", Message::ZoomIn(wid)),
        ("<Control>equal", Message::ZoomIn(wid)),
        ("<Control>minus", Message::ZoomOut(wid)),
        ("<Control>0", Message::ZoomReset(wid)),
        ("<Alt>Left", Message::GoBack(wid)),
        ("<Alt>Right", Message::GoForward(wid)),
        ("<Alt>Up", Message::GoUp(wid)),
        ("<Alt>Return", Message::OpenProperties(wid, None)),
        ("Delete", Message::TrashSelected(wid)),
        ("<Shift>Delete", Message::AskDeleteSelected(wid)),
        ("space", Message::OpenPreview(wid)),
        ("Return", Message::OpenSelected(wid)),
        ("<Control><Shift>w", Message::CloseWindow(wid)),
        ("<Control><Shift>o", Message::OpenTabOverview(wid)),
        ("<Control>q", Message::Quit),
        ("BackSpace", Message::BackOrUp(wid)),
        (
            "<Alt>Home",
            Message::Navigate(wid, win.tab().active_pane, Location::home()),
        ),
        (
            "<Control>d",
            Message::AddBookmark(wid, pane.location.clone()),
        ),
        ("<Control><Shift>i", Message::InvertSelection(wid)),
        ("<Control>o", Message::OpenSelected(wid)),
        ("<Control>Return", Message::OpenInNewTabs(wid)),
        ("<Shift>Return", Message::OpenInNewWindows(wid)),
        ("<Control><Alt>o", Message::OpenItemLocation(wid, false)),
        ("<Control>m", Message::CreateLink(wid)),
        ("<Control>i", Message::OpenProperties(wid, None)),
    ] {
        body = body.shortcut(accel, msg);
    }
    let tabs = win.tabs.len();
    body = body
        .shortcut(
            "<Control>Page_Down",
            Message::SelectTab(wid, (win.active_tab + 1) % tabs),
        )
        .shortcut(
            "<Control>Page_Up",
            Message::SelectTab(wid, (win.active_tab + tabs - 1) % tabs),
        );
    for tab in 0..tabs.min(9) {
        body = body.shortcut(&format!("<Alt>{}", tab + 1), Message::SelectTab(wid, tab));
    }
    if win.tab().panes.len() > 1 && !win.narrow {
        let other = 1 - win.tab().active_pane.min(1);
        body = body.shortcut("F6", Message::FocusPane(wid, other));
    }
    if pane.searching || pane.loading {
        body = body.shortcut("Escape", Message::Stop(wid));
    } else if pane.selection_mode {
        body = body.shortcut("Escape", Message::ExitSelectionMode(wid));
    } else if pane.search_open {
        body = body.shortcut("Escape", Message::ClearSearch(wid));
    } else if pane.location_editing {
        body = body.shortcut("Escape", Message::CancelEditLocation(wid));
    }
    body
}

/// Whether the last path segment starts with `.` (hidden on Unix).
fn is_hidden_path(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."))
}

/// Control held alone, as a press adding to a selection.
fn ctrl_held() -> Modifiers {
    Modifiers {
        control: true,
        ..Modifiers::default()
    }
}

fn reorder_target<'a, T: PartialEq>(
    visible: &'a [T],
    moved: &T,
    at: usize,
) -> Option<(&'a T, bool)> {
    let from = visible.iter().position(|item| item == moved)?;
    let others: Vec<&T> = visible.iter().filter(|item| *item != moved).collect();
    let to = at.min(others.len());
    if to == from {
        return None;
    }
    if let Some(&before) = others.get(to) {
        Some((before, false))
    } else {
        others.last().map(|&last| (last, true))
    }
}

fn mark_starred(pane: &mut PaneState, matches: impl Fn(&Path) -> bool, starred: bool) {
    let apply = |rc: &mut Rc<Vec<FileEntry>>| {
        if rc.iter().any(|e| matches(&e.path)) {
            for e in Rc::make_mut(rc) {
                if matches(&e.path) {
                    e.is_starred = starred;
                }
            }
        }
    };
    apply(&mut pane.entries);
    apply(&mut pane.tree_rows);
    if let Some(results) = &mut pane.search_results {
        apply(results);
    }
    for e in pane.expanded_children.values_mut().flatten() {
        if matches(&e.path) {
            e.is_starred = starred;
        }
    }
}

/// Zooms the icons `pane` shows a step, `inward` larger, and starts new
/// views of its kind at that size.
fn zoom_pane(pane: &mut PaneState, inward: bool) {
    zoom_pane_steps(pane, if inward { 1 } else { -1 });
}

fn zoom_pane_steps(pane: &mut PaneState, steps: i32) {
    if pane.view_mode == ViewMode::Grid {
        let next = zoom_steps(&GRID_ZOOM_SIZES, pane.grid_zoom, steps);
        if next != pane.grid_zoom {
            pane.grid_zoom = next;
            crate::prefs::change_views(|v| v.grid_zoom = next);
        }
    } else {
        let next = zoom_steps(&LIST_ZOOM_SIZES, pane.list_zoom, steps);
        if next != pane.list_zoom {
            pane.list_zoom = next;
            crate::prefs::change_views(|v| v.list_zoom = next);
        }
    }
}

/// Applies `steps` zoom increments along `sizes` (positive larger, negative smaller),
/// bounded to the length of `sizes`.
pub(crate) fn zoom_steps(sizes: &[u32], now: u32, steps: i32) -> u32 {
    let count = usize::try_from(steps.unsigned_abs())
        .unwrap_or(sizes.len())
        .min(sizes.len());
    let inward = steps > 0;
    (0..count).fold(now, |cur, _| zoomed(sizes, cur, inward))
}

/// The size of `sizes` next after `now`, larger `inward`, else smaller; `now`
/// at the end of them. A size between two goes to the nearer one that way.
pub(crate) fn zoomed(sizes: &[u32], now: u32, inward: bool) -> u32 {
    let next = if inward {
        sizes.iter().find(|&&size| size > now)
    } else {
        sizes.iter().rev().find(|&&size| size < now)
    };
    next.copied().unwrap_or(now)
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

fn dir_size(dir: &Path) -> (u64, usize) {
    let mut bytes = 0u64;
    let mut count = 0usize;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(read) = fs::read_dir(&d) else {
            continue;
        };
        for item in read.flatten() {
            count += 1;
            let p = item.path();
            if let Ok(meta) = fs::symlink_metadata(&p) {
                if meta.is_dir() {
                    stack.push(p);
                } else {
                    bytes = bytes.saturating_add(meta.len());
                }
            }
        }
    }
    (bytes, count)
}

fn report_default_app_save<F>(sender: meridian_toolkit::Sender<Message>, wid: WindowId, save: F)
where
    F: FnOnce() -> std::io::Result<()> + Send + 'static,
{
    meridian_loop::Task::start(async move {
        if let Ok(Err(err)) = meridian_loop::off_thread(save).await {
            sender.send(Message::ShowToast(wid, err.to_string()));
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::state::DesktopOutput;

    /// Each window's tabs, by the folder each shows, and the tab shown.
    fn tabs_of(
        driver: &meridian_toolkit::testing::AppDriver<SpiralApp>,
    ) -> Vec<(Vec<String>, usize)> {
        driver.with(|app| {
            (app.windows.iter())
                .map(|w| {
                    let tabs = (w.tabs.iter())
                        .map(|tab| tab.pane().location.display_name())
                        .collect();
                    (tabs, w.active_tab)
                })
                .collect()
        })
    }

    /// A driver over a folder holding `first` and `second`, a window with a
    /// tab on each and a window with a tab on the folder itself.
    fn tabbed(
        dir: &Path,
    ) -> (
        meridian_toolkit::testing::AppDriver<SpiralApp>,
        WindowId,
        WindowId,
    ) {
        for name in ["first", "second"] {
            fs::create_dir(dir.join(name)).unwrap();
        }
        let (mut driver, wid) = driven(dir, &[]);
        let at = |name| Some(Location::Path(dir.join(name)));
        driver.send(Message::Navigate(wid, 0, at("first").unwrap()));
        driver.send(Message::NewTab(wid, at("second")));
        driver.send(Message::NewWindow(Some(Location::Path(dir.to_path_buf()))));
        let other = driver.with(|app| app.windows[1].id);
        (driver, wid, other)
    }

    #[test]
    fn a_tab_dragged_moves_along_its_bar_onto_another_window_and_back_when_it_went_nowhere() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let (mut driver, wid, other) = tabbed(dir.path());
        let names = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();
        let before = vec![(names(&["first", "second"]), 1), (names(&[&folder]), 0)];
        assert_eq!(tabs_of(&driver), before);

        driver.send(Message::DragTab(wid, 0, DragPhase::Began));
        driver.send(Message::TabOver(wid, 2));
        assert_eq!(
            tabs_of(&driver),
            [(names(&["second", "first"]), 0), (names(&[&folder]), 0)],
            "after the last tab"
        );
        driver.send(Message::TabOver(wid, 2));
        assert_eq!(
            tabs_of(&driver)[0],
            (names(&["second", "first"]), 0),
            "where it is"
        );
        driver.send(Message::TabOver(other, 0));
        assert_eq!(
            tabs_of(&driver),
            [(names(&["second"]), 0), (names(&["first", &folder]), 0)],
            "on the other window's bar, shown there"
        );
        driver.send(Message::DragTab(wid, 0, DragPhase::Refused));
        assert_eq!(tabs_of(&driver), before, "back where it was");
        driver.with(|app| assert!(app.tab_drag.is_none()));
    }

    #[test]
    fn a_tab_carried_off_every_window_opens_in_one_of_its_own_until_it_comes_back() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let (mut driver, wid, _) = tabbed(dir.path());
        let names = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();

        driver.send(Message::DragTab(wid, 1, DragPhase::Began));
        driver.send(Message::DetachTab);
        driver.send(Message::DetachTab);
        assert_eq!(
            tabs_of(&driver),
            [
                (names(&["first"]), 0),
                (names(&[&folder]), 0),
                (names(&["second"]), 0)
            ],
            "once, in a window of its own"
        );
        driver.send(Message::TabOver(wid, 0));
        assert_eq!(
            tabs_of(&driver),
            [(names(&["second", "first"]), 0), (names(&[&folder]), 0)],
            "its window gone with it"
        );
        driver.send(Message::DetachTab);
        driver.send(Message::DragTab(wid, 1, DragPhase::Ended));
        assert_eq!(tabs_of(&driver).len(), 3, "left in its window");
        driver.with(|app| assert!(app.tab_drag.is_none()));
    }

    #[test]
    fn reordered_tabs_keep_unique_stable_ids() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid, _) = tabbed(dir.path());
        let ids_before: Vec<u64> =
            driver.with(|app| app.win(wid).unwrap().tabs.iter().map(|t| t.id).collect());
        assert_eq!(ids_before.len(), 2);
        assert_ne!(ids_before[0], ids_before[1]);

        driver.send(Message::DragTab(wid, 0, DragPhase::Began));
        driver.send(Message::TabOver(wid, 2));
        driver.send(Message::DragTab(wid, 0, DragPhase::Ended));
        let ids_after: Vec<u64> =
            driver.with(|app| app.win(wid).unwrap().tabs.iter().map(|t| t.id).collect());
        assert_eq!(ids_after, vec![ids_before[1], ids_before[0]]);
    }

    #[test]
    fn sidebar_tag_live_shuffle_commits_on_slot_drop_and_reverts_on_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        let initial: Vec<String> = crate::tags::all().into_iter().map(|t| t.name).collect();
        assert!(initial.len() >= 3);
        let first = initial[0].clone();

        // Live drag updates preview slot without mutating stored tag order.
        driver.send(Message::DragSidebarItem(
            wid,
            SidebarSection::Tags,
            first.clone(),
            0,
            DragPhase::Began,
        ));
        driver.send(Message::SidebarItemOver(wid, SidebarSection::Tags, 3));
        driver.with(|app| {
            let drag = app.sidebar_drag.as_ref().expect("active sidebar drag");
            assert_eq!(drag.item, first);
            assert_eq!(drag.at, 2);
        });
        assert_eq!(
            crate::tags::all()
                .into_iter()
                .map(|t| t.name)
                .collect::<Vec<_>>(),
            initial,
            "live preview must not persist before drop"
        );

        // Refusal clears drag state without persisting.
        driver.send(Message::DragSidebarItem(
            wid,
            SidebarSection::Tags,
            first.clone(),
            0,
            DragPhase::Refused,
        ));
        driver.with(|app| assert!(app.sidebar_drag.is_none()));
        assert_eq!(
            crate::tags::all()
                .into_iter()
                .map(|t| t.name)
                .collect::<Vec<_>>(),
            initial
        );

        // Dragging again and dropping onto the recessed slot commits the preview position.
        driver.send(Message::DragSidebarItem(
            wid,
            SidebarSection::Tags,
            first.clone(),
            0,
            DragPhase::Began,
        ));
        driver.send(Message::SidebarItemOver(wid, SidebarSection::Tags, 3));
        driver.send(Message::DropSidebarItem(
            wid,
            SidebarSection::Tags,
            None,
            None,
        ));
        driver.with(|app| assert!(app.sidebar_drag.is_none()));
        let after: Vec<String> = crate::tags::all().into_iter().map(|t| t.name).collect();
        assert_eq!(after[0], initial[1]);
        assert_eq!(after[1], initial[2]);
        assert_eq!(after[2], first);
    }

    /// A driver over a folder holding `names`, its files read.
    fn driven(
        dir: &Path,
        names: &[&str],
    ) -> (meridian_toolkit::testing::AppDriver<SpiralApp>, WindowId) {
        for name in names {
            fs::write(dir.join(name), "").unwrap();
        }
        let root = dir.to_path_buf();
        let mut driver = meridian_toolkit::testing::AppDriver::new(move |sender| {
            SpiralApp::for_test(sender, Location::Path(root))
        });
        let wid = driver.with(|app| app.windows[0].id);
        let listing = crate::folder::load(
            &Location::Path(dir.to_path_buf()),
            false,
            SortKey::Name,
            false,
        );
        let generation = driver.with(|app| app.windows[0].pane().load_gen);
        driver.send(Message::FolderLoaded {
            win: wid,
            tab: 0,
            pane: 0,
            generation,
            entries: listing.entries,
            error: None,
            finished: true,
        });
        (driver, wid)
    }

    /// As `driven`, running `SpiralApp` as a `Component` (for desktop surfaces) with `setup`.
    fn driven_as(
        dir: &Path,
        names: &[&str],
        setup: impl FnOnce(&mut SpiralApp) + 'static,
    ) -> (meridian_toolkit::testing::Driver<SpiralApp>, WindowId) {
        for name in names {
            fs::write(dir.join(name), "").unwrap();
        }
        let root = dir.to_path_buf();
        let mut driver = meridian_toolkit::testing::Driver::new(move |sender| {
            let mut app = SpiralApp::for_test(sender, Location::Path(root));
            setup(&mut app);
            app
        });
        let wid = driver.with(|app| app.windows[0].id);
        let listing = crate::folder::load(
            &Location::Path(dir.to_path_buf()),
            false,
            SortKey::Name,
            false,
        );
        let generation = driver.with(|app| app.windows[0].pane().load_gen);
        driver.send(Message::FolderLoaded {
            win: wid,
            tab: 0,
            pane: 0,
            generation,
            entries: listing.entries,
            error: None,
            finished: true,
        });
        (driver, wid)
    }

    fn chosen(driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>) -> Vec<usize> {
        driver.with(|app| app.windows[0].pane().selection.chosen().collect())
    }

    #[test]
    fn the_tab_overview_goes_to_a_tab_and_opens_another() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["notes.txt"]);
        let state = |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
            driver.with(|app| {
                let win = &app.windows[0];
                (
                    win.tabs.len(),
                    win.active_tab,
                    matches!(win.dialog, Some(WindowDialog::TabOverview)),
                )
            })
        };
        driver.send(Message::NewTab(wid, None));
        driver.send(Message::OpenTabOverview(wid));
        assert_eq!(state(&driver), (2, 1, true));
        driver.send(Message::SelectTab(wid, 0));
        assert_eq!(state(&driver), (2, 0, false), "going to a tab closes it");
        driver.send(Message::OpenTabOverview(wid));
        driver.send(Message::CloseTab(wid, 1));
        assert_eq!(state(&driver), (1, 0, true), "closing a tab keeps it open");
        driver.send(Message::NewTab(wid, None));
        assert_eq!(state(&driver), (2, 1, false), "a new tab closes it");
    }

    #[test]
    fn ending_a_search_chooses_the_folder_holding_the_result() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("inner.txt"), "").unwrap();
        let (mut driver, wid) = driven(dir.path(), &["inner-top.txt"]);
        let search = |driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>| {
            driver.send(Message::ToggleSearch(wid));
            driver.send(Message::SearchInput(wid, "inner".into()));
            driver.run_until("the search ended", |driver| {
                driver.with(|app| !app.windows[0].pane().searching)
            });
        };
        let chosen_paths = |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
            driver.with(|app| app.windows[0].pane().selected_paths())
        };
        search(&mut driver);
        let deep = sub.join("inner.txt");
        let first = driver.with(|app| app.windows[0].pane().visible_entries()[0].path.clone());
        let pick = if first == deep { 0 } else { 1 };
        driver.send(Message::ItemClick(wid, 0, pick, Modifiers::default()));
        assert_eq!(chosen_paths(&driver), [deep]);
        driver.send(Message::ClearSearch(wid));
        assert_eq!(chosen_paths(&driver), [sub], "the folder holding it");
        search(&mut driver);
        let top = dir.path().join("inner-top.txt");
        let pick = driver.with(|app| {
            let pane = app.windows[0].pane();
            pane.visible_entries()
                .iter()
                .position(|e| e.path == top)
                .unwrap()
        });
        // Two presses on one row this close would open it.
        std::thread::sleep(Duration::from_millis(DOUBLE_CLICK_MS as u64 + 50));
        driver.send(Message::ItemClick(wid, 0, pick, Modifiers::default()));
        driver.send(Message::GoBack(wid));
        let (location, open) = driver.with(|app| {
            let pane = app.windows[0].pane();
            (pane.location.clone(), pane.search_open)
        });
        assert_eq!(
            location,
            Location::Path(dir.path().to_path_buf()),
            "Back stays"
        );
        assert!(!open);
        assert_eq!(chosen_paths(&driver), [top], "the result itself");
    }

    #[test]
    fn stopping_a_folder_read_keeps_what_has_come() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("a.txt"), "").unwrap();
        fs::write(sub.join("b.txt"), "").unwrap();
        let (mut driver, wid) = driven(dir.path(), &["top.txt"]);
        let shown = |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
            driver.with(|app| {
                let pane = app.windows[0].pane();
                let names: Vec<String> = pane.entries.iter().map(|e| e.name.clone()).collect();
                (names, pane.loading)
            })
        };
        // Queued together with Stop so the fast local read cannot finish before Stop cancels it.
        let next = driver.with(|app| app.windows[0].pane().load_gen) + 1;
        let first = crate::file_utils::inspect_path(&sub.join("a.txt"), false).unwrap();
        let sender = driver.sender();
        sender.send(Message::Navigate(wid, 0, Location::Path(sub.clone())));
        sender.send(Message::FolderLoaded {
            win: wid,
            tab: 0,
            pane: 0,
            generation: next,
            entries: vec![first],
            error: None,
            finished: false,
        });
        sender.send(Message::Stop(wid));
        driver.settle();
        assert_eq!(shown(&driver), (vec!["a.txt".to_owned()], false));
        std::thread::sleep(LIST_HANDOVER * 3);
        driver.settle();
        assert_eq!(shown(&driver), (vec!["a.txt".to_owned()], false));
        sender.send(Message::Navigate(
            wid,
            0,
            Location::Path(dir.path().to_path_buf()),
        ));
        sender.send(Message::Stop(wid));
        driver.settle();
        assert_eq!(
            shown(&driver),
            (Vec::new(), false),
            "none of sub's files stay"
        );
        fs::write(dir.path().join("new.txt"), "").unwrap();
        driver.send(Message::DirWatchedChanged(dir.path().to_path_buf()));
        assert_eq!(shown(&driver), (Vec::new(), false), "changes leave it be");
        driver.send(Message::Reload(wid));
        driver.run_until("the folder read", |driver| !shown(driver).1);
        sender.send(Message::Reload(wid));
        sender.send(Message::Stop(wid));
        driver.settle();
        assert_eq!(
            shown(&driver),
            (
                vec!["sub".to_owned(), "new.txt".to_owned(), "top.txt".to_owned()],
                false
            ),
            "a folder read again stays as it was"
        );
    }

    #[test]
    fn stopping_a_search_keeps_what_it_found() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["notes.txt"]);
        driver.send(Message::ToggleSearch(wid));
        driver.send(Message::SearchInput(wid, "notes".into()));
        assert!(driver.with(|app| app.windows[0].pane().searching));
        driver.send(Message::Stop(wid));
        std::thread::sleep(crate::search::SEARCH_WAIT * 3);
        driver.settle();
        driver.with(|app| {
            let pane = app.windows[0].pane();
            assert!(!pane.searching);
            assert!(pane.search_open, "the search stays");
            assert_eq!(pane.search_results.as_deref().map(Vec::len), Some(0));
        });
    }

    #[test]
    fn a_launcher_not_marked_as_a_program_asks_before_it_runs_and_says_what() {
        let dir = tempfile::tempdir().unwrap();
        let ran = dir.path().join("ran");
        fs::write(
            dir.path().join("invoice.desktop"),
            format!(
                "[Desktop Entry]\nType=Application\nName=Invoice\nExec=touch {}\n",
                ran.display()
            ),
        )
        .unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        driver.send(Message::SelectAll(wid));
        driver.send(Message::RunSelected(wid));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!ran.exists(), "not run on a click");
        let runs = driver.with(|app| match &app.windows[0].dialog {
            Some(WindowDialog::TrustExecutable { runs, .. }) => runs.clone(),
            _ => None,
        });
        assert_eq!(runs, Some(format!("touch {}", ran.display())));
    }

    #[test]
    fn search_results_come_in_the_order_the_list_is_sorted_in() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["b.txt", "a.txt", "c.txt"]);
        driver.send(Message::ToggleSearch(wid));
        driver.send(Message::SearchInput(wid, ".txt".into()));
        let generation = driver.with(|app| app.windows[0].pane().search_gen);
        let found =
            |name: &str| crate::file_utils::inspect_path(&dir.path().join(name), false).unwrap();
        let names = |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
            driver.with(|app| {
                let pane = app.windows[0].pane();
                (pane.search_results.as_deref().into_iter().flatten())
                    .map(|e| e.name.clone())
                    .collect::<Vec<_>>()
            })
        };
        driver.send(Message::SearchLoaded {
            win: wid,
            tab: 0,
            pane: 0,
            generation,
            entries: vec![found("c.txt"), found("a.txt")],
            finished: false,
        });
        assert_eq!(names(&driver), ["a.txt", "c.txt"]);
        driver.send(Message::SearchLoaded {
            win: wid,
            tab: 0,
            pane: 0,
            generation,
            entries: vec![found("b.txt")],
            finished: true,
        });
        assert_eq!(
            names(&driver),
            ["a.txt", "b.txt", "c.txt"],
            "a later batch too"
        );
    }

    #[test]
    fn back_brings_a_search_back_and_backspace_returns_to_it() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("inner.txt"), "").unwrap();
        let (mut driver, wid) = driven(dir.path(), &["notes.txt"]);
        let shown = |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
            driver.with(|app| {
                let pane = app.windows[0].pane();
                (
                    pane.location.clone(),
                    pane.search_open.then(|| pane.search.text.clone()),
                    pane.search_results.as_deref().map(Vec::len),
                )
            })
        };
        driver.send(Message::ToggleSearch(wid));
        driver.send(Message::SearchInput(wid, "inner".into()));
        driver.run_until("the search found inner.txt", |driver| {
            shown(driver).2 == Some(1)
        });
        assert_eq!(chosen(&mut driver), [0], "the first result is chosen");
        driver.send(Message::Navigate(wid, 0, Location::Path(sub.clone())));
        driver.send(Message::BackOrUp(wid));
        driver.run_until("back at the results, the choice too", |driver| {
            !driver.with(|app| app.windows[0].pane().loading)
        });
        assert_eq!(
            shown(&driver),
            (
                Location::Path(dir.path().to_path_buf()),
                Some("inner".into()),
                Some(1)
            )
        );
        assert_eq!(chosen(&mut driver), [0]);
        fs::write(dir.path().join("sub/inner2.txt"), "").unwrap();
        driver.send(Message::Reload(wid));
        driver.run_until("F5 searched again", |driver| shown(driver).2 == Some(2));
        driver.send(Message::Navigate(wid, 0, Location::Path(sub.clone())));
        fs::remove_file(sub.join("inner2.txt")).unwrap();
        driver.send(Message::BackOrUp(wid));
        driver.run_until("what has gone is taken out", |driver| {
            shown(driver).2 == Some(1)
        });
        driver.send(Message::ClearSearch(wid));
        driver.send(Message::Navigate(wid, 0, Location::Path(sub)));
        driver.send(Message::BackOrUp(wid));
        assert_eq!(
            shown(&driver),
            (Location::Path(dir.path().to_path_buf()), None, None),
            "with no search before it, up to the parent"
        );
    }

    #[test]
    fn the_preview_walks_the_folder_s_files_with_the_arrows() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("b-folder")).unwrap();
        let (mut driver, wid) = driven(dir.path(), &["a.txt", "c.txt"]);
        fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
        let previewed = |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
            driver.with(|app| match &app.windows[0].dialog {
                Some(WindowDialog::Preview(preview)) => Some((
                    preview.entry.name.clone(),
                    preview.loading,
                    preview.shown.clone(),
                )),
                _ => None,
            })
        };
        // The folder comes first, then a.txt and c.txt.
        driver.send(Message::Step(wid, 0, 1, Modifiers::default()));
        driver.send(Message::OpenPreview(wid));
        driver.run_until("a.txt shown", |driver| {
            previewed(driver).is_some_and(|(_, loading, _)| !loading)
        });
        let text = preview::Shown::Text(preview::TextPreview::full("one\ntwo\n"));
        assert_eq!(
            previewed(&driver).map(|(name, _, shown)| (name, shown)),
            Some(("a.txt".into(), text.clone()))
        );
        let card = |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
            driver.with(|app| match &app.windows[0].dialog {
                Some(WindowDialog::Preview(preview)) => (preview.revealed, preview.held.clone()),
                _ => (false, None),
            })
        };
        assert_eq!(card(&driver), (true, None), "shown once loaded");
        driver.send(Message::PreviewStep(wid, 1));
        assert_eq!(
            previewed(&driver).map(|(name, ..)| name).as_deref(),
            Some("c.txt")
        );
        assert_eq!(
            card(&driver),
            (true, Some(text)),
            "shown at once, shaped as a.txt was until c.txt loads"
        );
        assert_eq!(chosen(&mut driver), [2], "the choice follows");
        driver.send(Message::PreviewStep(wid, -1));
        driver.send(Message::PreviewStep(wid, -1));
        assert_eq!(
            previewed(&driver).map(|(name, ..)| name).as_deref(),
            Some("a.txt"),
            "the folder before it is passed over, and nothing is before that"
        );
    }

    fn wait_text_preview(
        driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>,
        expected: &str,
    ) {
        driver.run_until("preview loaded", |d| {
            d.with(|app| match &app.windows[0].dialog {
                Some(WindowDialog::Preview(p)) => {
                    p.entry.name == expected && !p.loading && p.text_editor.is_some()
                }
                _ => false,
            })
        });
    }

    #[test]
    fn quick_preview_renders_read_only_code_editor_and_dismisses_when_focused() {
        let dir = tempfile::tempdir().unwrap();
        let rs_source = "pub fn greet() -> u32 {\n    42\n}\n";
        fs::write(dir.path().join("a.rs"), rs_source).unwrap();

        let (mut driver, wid) = driven(dir.path(), &[]);
        let preview_name = tr!("quick-preview");

        driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
        driver.send(Message::OpenPreview(wid));
        wait_text_preview(&mut driver, "a.rs");

        assert_eq!(driver.value_of(&preview_name).as_deref(), Some(rs_source));
        let rs_handle = driver.with(|app| {
            let Some(WindowDialog::Preview(p)) = &app.windows[0].dialog else {
                panic!("expected preview dialog");
            };
            let ed = p.text_editor.as_ref().expect("text editor");
            assert_eq!(ed.highlighter.syntax_name(), "Rust");
            ed.handle.clone()
        });

        driver.focus(&preview_name);
        assert_eq!(driver.focused().as_deref(), Some(preview_name.as_str()));
        driver.shortcut("a");
        driver.shortcut("BackSpace");
        assert_eq!(rs_handle.text(), rs_source);
        driver.shortcut("space");
        assert!(driver.with(|app| app.windows[0].dialog.is_none()));

        driver.send(Message::OpenPreview(wid));
        wait_text_preview(&mut driver, "a.rs");
        driver.focus(&preview_name);
        driver.shortcut("Escape");
        assert!(driver.with(|app| app.windows[0].dialog.is_none()));
    }

    #[test]
    fn quick_preview_swaps_code_editor_handle_and_syntax_when_stepping() {
        let dir = tempfile::tempdir().unwrap();
        let rs_source = "pub fn greet() -> u32 {\n    42\n}\n";
        let toml_source = "[package]\nname = \"spiral\"\n";
        let plain_source = "plain notes\n";
        fs::write(dir.path().join("a.rs"), rs_source).unwrap();
        fs::write(dir.path().join("b.toml"), toml_source).unwrap();
        fs::write(dir.path().join("c.txt"), plain_source).unwrap();

        let (mut driver, wid) = driven(dir.path(), &[]);
        let preview_name = tr!("quick-preview");

        driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
        driver.send(Message::OpenPreview(wid));
        wait_text_preview(&mut driver, "a.rs");
        let first_handle = driver.with(|app| {
            let Some(WindowDialog::Preview(p)) = &app.windows[0].dialog else {
                panic!("expected preview dialog");
            };
            p.text_editor.as_ref().unwrap().handle.clone()
        });

        driver.shortcut("Right");
        wait_text_preview(&mut driver, "b.toml");
        assert_eq!(driver.value_of(&preview_name).as_deref(), Some(toml_source));
        let second_handle = driver.with(|app| {
            let Some(WindowDialog::Preview(p)) = &app.windows[0].dialog else {
                panic!("expected preview dialog");
            };
            let ed = p.text_editor.as_ref().expect("toml text editor");
            assert_eq!(ed.highlighter.syntax_name(), "TOML");
            assert_ne!(ed.handle, first_handle);
            ed.handle.clone()
        });

        driver.shortcut("Right");
        wait_text_preview(&mut driver, "c.txt");
        assert_eq!(
            driver.value_of(&preview_name).as_deref(),
            Some(plain_source)
        );
        driver.with(|app| {
            let Some(WindowDialog::Preview(p)) = &app.windows[0].dialog else {
                panic!("expected preview dialog");
            };
            let ed = p.text_editor.as_ref().expect("plain text editor");
            assert_eq!(ed.highlighter.syntax_name(), "Plain Text");
            assert_ne!(ed.handle, second_handle);
        });
    }

    #[test]
    fn quick_preview_steps_with_left_and_right_while_code_editor_is_focused() {
        let dir = tempfile::tempdir().unwrap();
        let rs_source = "pub fn greet() -> u32 {\n    42\n}\n";
        let toml_source = "[package]\nname = \"spiral\"\n";
        fs::write(dir.path().join("a.rs"), rs_source).unwrap();
        fs::write(dir.path().join("b.toml"), toml_source).unwrap();

        let (mut driver, wid) = driven(dir.path(), &[]);
        let preview_name = tr!("quick-preview");

        driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
        driver.send(Message::OpenPreview(wid));
        wait_text_preview(&mut driver, "a.rs");

        driver.focus(&preview_name);
        assert_eq!(driver.focused().as_deref(), Some(preview_name.as_str()));

        driver.shortcut("Right");
        wait_text_preview(&mut driver, "b.toml");
        assert_eq!(driver.value_of(&preview_name).as_deref(), Some(toml_source));

        driver.focus(&preview_name);
        assert_eq!(driver.focused().as_deref(), Some(preview_name.as_str()));

        driver.shortcut("Left");
        wait_text_preview(&mut driver, "a.rs");
        assert_eq!(driver.value_of(&preview_name).as_deref(), Some(rs_source));
    }

    #[test]
    fn quick_preview_shows_truncation_notice_for_oversized_text_and_skips_binary() {
        let dir = tempfile::tempdir().unwrap();
        let big = "line of log output\n".repeat(20_000);
        fs::write(dir.path().join("a.log"), &big).unwrap();
        fs::write(dir.path().join("b.bin"), [0x7F, b'E', b'L', b'F', 0, 1, 2]).unwrap();

        let (mut driver, wid) = driven(dir.path(), &[]);
        driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
        driver.send(Message::OpenPreview(wid));
        driver.run_until("truncated log loaded", |d| {
            d.with(|app| match &app.windows[0].dialog {
                Some(WindowDialog::Preview(p)) => !p.loading,
                _ => false,
            })
        });
        assert!(driver.with(|app| {
            matches!(
                &app.windows[0].dialog,
                Some(WindowDialog::Preview(p))
                    if p.text_editor.as_ref().is_some_and(|ed| ed.truncated)
            )
        }));
        let truncated_notice = tr!("preview-truncated", limit = crate::prefs::size(256 * 1024));
        assert!(driver.shows(&truncated_notice));

        driver.shortcut("Right");
        driver.run_until("binary info loaded", |d| {
            d.with(|app| match &app.windows[0].dialog {
                Some(WindowDialog::Preview(p)) => p.entry.name == "b.bin" && !p.loading,
                _ => false,
            })
        });
        assert!(driver.with(|app| {
            matches!(
                &app.windows[0].dialog,
                Some(WindowDialog::Preview(p))
                    if p.shown == preview::Shown::Nothing && p.text_editor.is_none()
            )
        }));
    }

    #[test]
    fn a_picture_set_as_a_folder_s_icon_shows_in_its_place_until_it_is_reset() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        fs::create_dir(&folder).unwrap();
        let picture = dir.path().join("picture.png");
        let (mut driver, wid) = driven(dir.path(), &["picture.png"]);
        let shown = {
            let folder = folder.clone();
            move |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
                driver.with(|app| {
                    let pane = app.windows[0].pane();
                    let listed = (pane.visible_entries().iter())
                        .find(|entry| entry.path == folder)
                        .and_then(|entry| entry.thumbnail.clone());
                    let properties = match &app.windows[0].dialog {
                        Some(WindowDialog::Properties { entry, .. }) => entry.thumbnail.clone(),
                        _ => None,
                    };
                    (listed, properties)
                })
            }
        };
        let entry = driver.with(|app| {
            (app.windows[0].pane().visible_entries().iter())
                .find(|entry| entry.path == folder)
                .cloned()
        });
        driver.send(Message::OpenProperties(wid, entry.map(Box::new)));
        assert_eq!(shown(&driver), (None, None));

        driver.send(Message::SetIcon(wid, folder.clone(), Some(picture.clone())));
        driver.run_until("the icon set", |driver| shown(driver).0.is_some());
        assert_eq!(shown(&driver), (Some(picture.clone()), Some(picture)));
        driver.send(Message::SetIcon(wid, folder.clone(), None));
        driver.run_until("the icon reset", |driver| shown(driver) == (None, None));

        driver.send(Message::SetIcon(wid, dir.path().join("gone"), None));
        driver.run_until("the failure told", |driver| {
            driver.with(|app| app.windows[0].toast.is_some())
        });
    }

    #[test]
    fn a_file_chosen_alone_is_drawn_over_the_files_beside_it() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["a", "b", "c"]);
        let names = |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
            (driver.texts().into_iter())
                .filter(|text| ["a", "b", "c"].contains(&text.as_str()))
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&driver), ["a", "b", "c"]);
        driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
        assert_eq!(names(&driver), ["b", "c", "a"]);
        let ctrl = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        driver.send(Message::ItemClick(wid, 0, 1, ctrl));
        assert_eq!(names(&driver), ["a", "b", "c"], "two chosen");
    }

    #[test]
    fn places_on_the_desktop_are_chosen_with_its_files_and_have_a_menu_of_their_own() {
        let dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let kept = state.path().to_path_buf();
        let (mut driver, wid) = driven_as(dir.path(), &["a"], move |app| {
            app.windows[0].kind = WindowKind::Desktop;
            let output = DesktopOutput {
                name: "HEADLESS-1".to_owned(),
                description: String::new(),
                x: 0,
                y: 0,
                width: 1280,
                height: 800,
            };
            let mut desktop = desktop::Desktop::new(
                app.windows[0].id,
                vec![output],
                crate::desktop::displays::Displays::open(&kept.join("displays")),
                crate::desktop::positions::Positions::open(&kept.join("positions")),
            );
            let place = |id: &str, location| crate::desktop::specials::SpecialItem {
                id: id.to_owned(),
                label: id.to_owned(),
                icon_name: String::new(),
                location: Some(location),
                dimmed: false,
                locked: false,
                removable: false,
                spinning: false,
                device_id: None,
            };
            desktop.specials = vec![
                place("home", Location::home()),
                place("trash", Location::Trash),
            ];
            app.desktop = Some(desktop);
        });
        let on = |message| Message::DesktopOn("HEADLESS-1".to_owned(), Box::new(message));
        let chosen = |driver: &mut meridian_toolkit::testing::Driver<SpiralApp>| -> Vec<usize> {
            driver.with(|app| app.windows[0].pane().selection.chosen().collect())
        };
        let places = |driver: &mut meridian_toolkit::testing::Driver<SpiralApp>| {
            let mut chosen: Vec<String> = driver.with(|app| {
                app.desktop
                    .as_ref()
                    .unwrap()
                    .chosen
                    .iter()
                    .cloned()
                    .collect()
            });
            chosen.sort();
            chosen
        };
        let ctrl = Modifiers {
            control: true,
            ..Modifiers::default()
        };

        driver.send(on(Message::ItemClick(wid, 0, 0, Modifiers::default())));
        driver.send(Message::DesktopSpecialClick(
            wid,
            "home".to_owned(),
            Modifiers::default(),
        ));
        assert_eq!(places(&mut driver), ["home"]);
        assert_eq!(
            chosen(&mut driver),
            Vec::<usize>::new(),
            "a place pressed alone"
        );
        driver.send(Message::DesktopSpecialClick(wid, "trash".to_owned(), ctrl));
        driver.send(Message::DesktopSpecialClick(wid, "home".to_owned(), ctrl));
        assert_eq!(places(&mut driver), ["trash"]);
        driver.send(on(Message::ItemClick(wid, 0, 0, ctrl)));
        assert_eq!(
            (places(&mut driver), chosen(&mut driver)),
            (vec!["trash".to_owned()], vec![0])
        );

        driver.send(Message::DesktopSpecialMenu(
            wid,
            "trash".to_owned(),
            (5.0, 5.0),
        ));
        let menu = driver.with(|app| app.windows[0].context_menu.clone());
        assert!(
            matches!(menu, Some(ContextMenu::Item { ref paths, .. }) if paths == &[dir.path().join("a")]),
            "the files' menu while files are chosen too: {menu:?}"
        );
        driver.send(on(Message::ItemClick(wid, 0, 0, Modifiers::default())));
        assert_eq!(
            places(&mut driver),
            Vec::<String>::new(),
            "a file pressed alone"
        );
        driver.send(Message::DesktopSpecialMenu(
            wid,
            "trash".to_owned(),
            (5.0, 5.0),
        ));
        let menu = driver.with(|app| app.windows[0].context_menu.clone());
        assert!(
            matches!(menu, Some(ContextMenu::DesktopPlace { ref special, .. }) if special.id == "trash"),
            "{menu:?}"
        );
        assert_eq!(chosen(&mut driver), Vec::<usize>::new());

        driver.send(on(Message::SelectAll(wid)));
        assert_eq!(
            (places(&mut driver), chosen(&mut driver)),
            (vec!["home".to_owned(), "trash".to_owned()], vec![0])
        );
        driver.send(on(Message::ClearSelection(wid)));
        assert_eq!(places(&mut driver), Vec::<String>::new());

        driver.send(Message::DesktopSpecialClick(
            wid,
            "home".to_owned(),
            Modifiers::default(),
        ));
        driver.send(Message::DesktopStep(wid, (0.0, 1.0), false));
        assert_eq!(places(&mut driver), ["trash"], "the icon under it");
        driver.send(Message::DesktopStep(wid, (0.0, 1.0), true));
        assert_eq!(
            (places(&mut driver), chosen(&mut driver)),
            (vec!["trash".to_owned()], vec![0]),
            "Shift adds the next"
        );
        driver.send(Message::DesktopStep(wid, (0.0, 1.0), false));
        assert_eq!(chosen(&mut driver), [0], "none further down");
        driver.send(on(Message::ClearSelection(wid)));
        driver.send(Message::DesktopType(wid, "A".to_owned()));
        assert_eq!(
            (places(&mut driver), chosen(&mut driver)),
            (Vec::<String>::new(), vec![0])
        );

        let band = |phase, keys| {
            on(Message::DesktopBand(
                wid,
                DragStep {
                    phase,
                    dx: 10.0,
                    dy: 10.0,
                    x: 12.0,
                    y: 12.0,
                    keys,
                },
            ))
        };
        // Over empty room in the top left corner, the icons being at the right.
        driver.send(Message::DesktopSpecialClick(wid, "trash".to_owned(), ctrl));
        driver.send(band(meridian_toolkit::DragPhase::Began, ctrl));
        driver.send(band(meridian_toolkit::DragPhase::Ended, ctrl));
        assert_eq!(
            (places(&mut driver), chosen(&mut driver)),
            (vec!["trash".to_owned()], vec![0]),
            "kept with Ctrl"
        );
        driver.send(band(
            meridian_toolkit::DragPhase::Began,
            Modifiers::default(),
        ));
        assert_eq!(
            (places(&mut driver), chosen(&mut driver)),
            (Vec::<String>::new(), Vec::new()),
            "replaced without"
        );

        let saved = || fs::read_to_string(state.path().join("positions")).unwrap_or_default();
        let before = saved();
        let drag = |phase, (x, y)| {
            on(Message::DesktopPlaceDrag(
                wid,
                "trash".to_owned(),
                DragStep {
                    phase,
                    dx: x - 1200.0,
                    dy: y - 200.0,
                    x,
                    y,
                    keys: Modifiers::default(),
                },
            ))
        };
        let began = (1220.0, 200.0);
        driver.send(drag(meridian_toolkit::DragPhase::Began, began));
        assert!(driver.with(|app| {
            app.desktop
                .as_ref()
                .unwrap()
                .dragging_specials
                .contains("trash")
        }));
        driver.send(drag(meridian_toolkit::DragPhase::Ended, (60.0, 400.0)));
        assert!(driver.with(|app| app.desktop.as_ref().unwrap().dragging_specials.is_empty()));
        assert_eq!(
            saved(),
            before,
            "a drag ending off the desktop moves nothing"
        );
        driver.send(drag(meridian_toolkit::DragPhase::Began, began));
        driver.send(on(Message::DesktopPlacesDropped(wid, (60.0, 60.0))));
        driver.send(drag(meridian_toolkit::DragPhase::Ended, (60.0, 60.0)));
        assert_eq!(places(&mut driver), ["trash"]);
        assert!(
            saved() != before && saved().contains("trash"),
            "let go on the desktop: {}",
            saved()
        );

        // Dragging an unselected desktop file while "trash" is selected must not move "trash".
        let before_file_drag = saved();
        let file_a = dir.path().join("a");
        let file_uri = uri_of_path(&file_a);
        driver.send(on(Message::DragBegan(
            wid,
            (100.0, 320.0),
            Rc::from([file_uri.clone()]),
        )));
        driver.send(on(Message::DropFiles(Box::new(Dropped {
            win: wid,
            dest: Location::Path(dir.path().to_path_buf()),
            uris: vec![file_uri.clone()],
            action: DropAction::Move,
            at: (460.0, 320.0),
        }))));
        let after_file_drag = saved();
        let trash_line = |text: &str| {
            text.lines()
                .find(|line| line.contains("trash"))
                .map(str::to_owned)
        };
        assert_eq!(
            trash_line(&after_file_drag),
            trash_line(&before_file_drag),
            "dragging an unselected desktop file must not move chosen special icons"
        );

        // Mixed file + special selection dims both files and specials while dragging
        // and clears both sets cleanly on refusal.
        driver.send(on(Message::SelectAll(wid)));
        driver.send(on(Message::DragBegan(
            wid,
            (40.0, 40.0),
            Rc::from([file_uri.clone()]),
        )));
        assert!(driver.with(|app| {
            let desktop = app.desktop.as_ref().unwrap();
            app.dragging_uris().contains(&file_uri)
                && desktop.dragging_specials.contains("home")
                && desktop.dragging_specials.contains("trash")
                && desktop.grabbed.is_some()
        }));
        driver.send(on(Message::DragEnded(wid, true)));
        assert!(driver.with(|app| {
            let desktop = app.desktop.as_ref().unwrap();
            app.dragging_uris().is_empty()
                && desktop.dragging_specials.is_empty()
                && desktop.grabbed.is_none()
        }));
    }

    #[test]
    fn files_in_an_unfolded_folder_are_chosen_as_the_folder_s_own_are() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        for name in ["x", "y"] {
            fs::write(sub.join(name), "").unwrap();
        }
        crate::prefs::change_views(|v| v.use_tree_view = true);
        let (mut driver, wid) = driven(dir.path(), &["a", "b"]);
        driver.send(Message::SetViewMode(wid, ViewMode::List));
        driver.send(Message::ToggleTreeDir(wid, 0, sub.clone()));
        let listing =
            crate::folder::load(&Location::Path(sub.clone()), false, SortKey::Name, false);
        driver.send(Message::TreeDirLoaded(wid, 0, sub.clone(), listing.entries));
        let shown = |driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>| {
            driver.with(|app| {
                let pane = app.windows[0].pane();
                pane.visible_entries()
                    .iter()
                    .enumerate()
                    .map(|(at, entry)| (entry.display_name.clone(), pane.depth(at)))
                    .collect::<Vec<_>>()
            })
        };
        let row = |name: &str, depth| (name.to_owned(), depth);
        assert_eq!(
            shown(&mut driver),
            [
                row("sub", 0),
                row("x", 1),
                row("y", 1),
                row("a", 0),
                row("b", 0)
            ]
        );
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        driver.send(Message::Step(wid, 0, 2, Modifiers::default()));
        let listing =
            crate::folder::load(&Location::Path(sub.clone()), false, SortKey::Name, false);
        driver.send(Message::TreeDirLoaded(wid, 0, sub.clone(), listing.entries));
        driver.send(Message::Step(wid, 0, 3, shift));
        let chosen_paths = |driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>| {
            driver.with(|app| app.windows[0].pane().selected_paths())
        };
        assert_eq!(
            chosen_paths(&mut driver),
            [sub.join("y"), dir.path().join("a")]
        );

        driver.send(Message::ToggleTreeDir(wid, 0, sub.clone()));
        assert_eq!(
            shown(&mut driver),
            [row("sub", 0), row("a", 0), row("b", 0)]
        );
        assert_eq!(
            chosen_paths(&mut driver),
            [dir.path().join("a")],
            "what is still shown stays chosen"
        );
    }

    #[test]
    fn the_columns_view_lists_the_path_and_the_one_folder_chosen() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        fs::create_dir(&work).unwrap();
        fs::create_dir(work.join("inner")).unwrap();
        let (mut driver, wid) = driven(&work, &["a", "b"]);
        driver.send(Message::SetViewMode(wid, ViewMode::Columns));
        let strip = |driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>| {
            driver.with(|app| {
                let pane = app.windows[0].pane();
                let dirs: Vec<PathBuf> = pane.strip.iter().map(|c| c.dir.clone()).collect();
                let next = pane.strip_next.as_ref().map(|c| c.dir.clone());
                (dirs, next)
            })
        };
        let path: Vec<PathBuf> = work.ancestors().skip(1).map(PathBuf::from).collect();
        let path: Vec<PathBuf> = path.into_iter().rev().collect();
        assert_eq!(strip(&mut driver), (path.clone(), None));

        let parent = dir.path().to_path_buf();
        driver.run_until("initial strip load", |d| {
            d.with(|app| {
                app.windows[0]
                    .pane()
                    .strip
                    .last()
                    .is_some_and(|c| c.entries.is_some())
            })
        });
        driver.send(Message::StripLoaded {
            win: wid,
            dir: parent.clone(),
            entries: Vec::new(),
        });
        let read = driver.with(|app| {
            let pane = app.windows[0].pane();
            pane.strip
                .iter()
                .map(|c| c.entries.is_some())
                .collect::<Vec<_>>()
        });
        assert_eq!(read.last(), Some(&true), "the folder read is filled in");
        driver.send(Message::DirWatchedChanged(parent.clone()));
        let kept = driver.with(|app| {
            let pane = app.windows[0].pane();
            pane.strip
                .last()
                .and_then(|c| c.entries.as_deref().cloned())
        });
        assert!(
            kept.as_deref() == Some(&[])
                || kept
                    .as_ref()
                    .is_some_and(|e| e.len() == 1 && e[0].name == "work"),
            "kept while it is read again, or refreshed: {kept:?}"
        );

        driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
        assert_eq!(
            strip(&mut driver),
            (path.clone(), Some(work.join("inner"))),
            "the one folder chosen"
        );
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        driver.send(Message::Step(wid, 0, 1, shift));
        assert_eq!(strip(&mut driver), (path, None), "a folder and a file");

        driver.send(Message::NavigateChoosing(
            wid,
            0,
            Location::Path(parent.clone()),
            work.clone(),
        ));
        driver.run_until("parent load", |d| {
            d.with(|app| !app.windows[0].pane().loading)
        });
        let (location, selected) = driver.with(|app| {
            let pane = app.windows[0].pane();
            (pane.location.clone(), pane.selected_paths())
        });
        assert_eq!(location, Location::Path(parent));
        assert_eq!(selected, [work]);
        assert_eq!(
            strip(&mut driver).0.last(),
            dir.path().parent().map(Path::to_path_buf).as_ref(),
            "one folder shorter"
        );
    }

    #[test]
    fn columns_and_captions_set_in_their_dialogs_keep_their_order() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, _) = driven(dir.path(), &[]);
        driver.send(Message::ToggleColumn("owner"));
        driver.send(Message::ToggleColumn("type"));
        driver.send(Message::ToggleColumn("accessed"));
        assert_eq!(
            crate::prefs::views().visible_columns,
            ["size", "modified", "accessed", "owner", "star"]
        );
        driver.send(Message::SetCaption(1, "owner"));
        assert_eq!(crate::prefs::views().captions, ["none", "owner", "none"]);
    }

    #[test]
    fn zooming_steps_through_each_view_s_icon_sizes_and_stops_at_their_ends() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        driver.send(Message::SetViewMode(wid, ViewMode::List));
        for _ in 0..3 {
            driver.send(Message::ZoomIn(wid));
        }
        assert_eq!(crate::prefs::views().list_zoom, 64, "32, 48, 64, 64");
        driver.send(Message::SetViewMode(wid, ViewMode::Grid));
        driver.send(Message::ZoomOut(wid));
        driver.send(Message::ZoomOut(wid));
        assert_eq!(crate::prefs::views().grid_zoom, 48, "96, 64, 48");
        driver.send(Message::ZoomIn(wid));
        assert_eq!(crate::prefs::views().grid_zoom, 64);
        driver.send(Message::ZoomPane(wid, 0, 2));
        assert_eq!(crate::prefs::views().grid_zoom, 168, "a step a notch");
    }

    #[test]
    fn keys_choose_files_from_the_cursor_and_ctrl_moves_it_alone() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["a", "b", "c", "d"]);
        let keys = |shift, control| Modifiers {
            shift,
            control,
            ..Modifiers::default()
        };
        driver.send(Message::Step(wid, 0, 1, keys(false, false)));
        assert_eq!(chosen(&mut driver), [1]);
        driver.send(Message::Step(wid, 0, 3, keys(true, false)));
        assert_eq!(chosen(&mut driver), [1, 2, 3], "Shift chooses the run");
        driver.send(Message::Step(wid, 0, 0, keys(false, true)));
        assert_eq!(
            chosen(&mut driver),
            [1, 2, 3],
            "Ctrl moves the cursor alone"
        );
        driver.send(Message::ToggleCursor(wid));
        assert_eq!(chosen(&mut driver), [0, 1, 2, 3], "Ctrl+Space chooses it");
    }

    #[test]
    fn a_menu_a_finger_opens_offers_selection_mode_with_the_file_chosen() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["a", "b", "c"]);
        let offers_select = |driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>| {
            driver.with(|app| {
                let win = &app.windows[0];
                let Some(ContextMenu::Item {
                    paths, by_finger, ..
                }) = &win.context_menu
                else {
                    return None;
                };
                let menu = dialogs::item_menu(win, paths, &[], *by_finger);
                Some(menu.iter().flatten().any(|item| item.label() == "Select"))
            })
        };
        driver.send(Message::OpenItemMenu(wid, 0, 1, (10.0, 10.0), false));
        assert_eq!(
            offers_select(&mut driver),
            Some(false),
            "the pointer's menu"
        );
        driver.send(Message::DismissMenu(wid));
        driver.send(Message::OpenItemMenu(wid, 0, 1, (10.0, 10.0), true));
        assert_eq!(offers_select(&mut driver), Some(true), "a finger's menu");
        driver.send(Message::EnterSelectionMode(wid));
        assert!(driver.with(|app| app.windows[0].pane().selection_mode));
        assert_eq!(chosen(&mut driver), [1]);
        assert_eq!(offers_select(&mut driver), None, "the menu closed");
    }

    #[test]
    fn dragging_a_tab_closes_an_open_context_menu() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["a"]);
        driver.send(Message::OpenTabMenu(wid, 0, (12.0, 12.0)));
        assert!(driver.with(|app| app.windows[0].context_menu.is_some()));
        driver.send(Message::DragTab(wid, 0, DragPhase::Began));
        assert!(driver.with(|app| app.windows[0].context_menu.is_none()));
    }

    #[test]
    fn desktop_finger_menu_omits_select_and_ignores_selection_mode() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven_as(dir.path(), &["a", "b"], |app| {
            app.windows[0].kind = WindowKind::Desktop;
        });
        driver.send(Message::OpenItemMenu(wid, 0, 0, (10.0, 10.0), true));
        let has_select = driver.with(|app| {
            let win = &app.windows[0];
            let Some(ContextMenu::Item {
                paths, by_finger, ..
            }) = &win.context_menu
            else {
                return false;
            };
            dialogs::item_menu(win, paths, &app.devices, *by_finger)
                .into_iter()
                .flatten()
                .any(|item| item.label() == tr!("select"))
        });
        assert!(!has_select);
        driver.send(Message::EnterSelectionMode(wid));
        assert!(!driver.with(|app| app.windows[0].pane().selection_mode));
        driver.send(Message::ToggleSelectionMode(wid));
        assert!(!driver.with(|app| app.windows[0].pane().selection_mode));
    }

    #[test]
    fn strip_menu_opens_item_and_background_menus_for_other_columns() {
        let dir = tempfile::tempdir().unwrap();
        let child = dir.path().join("child");
        std::fs::create_dir(&child).unwrap();
        let sibling = dir.path().join("sibling.txt");
        std::fs::write(&sibling, "hi").unwrap();

        let (mut driver, wid) = driven(&child, &["inside.txt"]);
        driver.send(Message::SetViewMode(wid, ViewMode::Columns));
        let parent_entries = vec![
            crate::file_utils::inspect_path(&child, false).unwrap(),
            crate::file_utils::inspect_path(&sibling, false).unwrap(),
        ];
        driver.send(Message::StripLoaded {
            win: wid,
            dir: dir.path().to_path_buf(),
            entries: parent_entries,
        });

        driver.send(Message::OpenStripMenu(Box::new(StripMenuTarget {
            win: wid,
            pane: 0,
            dir: dir.path().to_path_buf(),
            item: Some(sibling.clone()),
            at: (20.0, 30.0),
            by_finger: true,
        })));
        driver.with(|app| {
            let win = &app.windows[0];
            assert_eq!(
                win.pane().location,
                Location::Path(dir.path().to_path_buf())
            );
            assert_eq!(win.pane().selected_paths(), vec![sibling.clone()]);
            assert!(matches!(
                &win.context_menu,
                Some(ContextMenu::Item {
                    paths,
                    by_finger: true,
                    ..
                }) if paths == &vec![sibling.clone()]
            ));
        });

        driver.send(Message::OpenStripMenu(Box::new(StripMenuTarget {
            win: wid,
            pane: 0,
            dir: dir.path().to_path_buf(),
            item: None,
            at: (40.0, 50.0),
            by_finger: false,
        })));
        driver.with(|app| {
            assert!(matches!(
                &app.windows[0].context_menu,
                Some(ContextMenu::Background { dir: Some(bg), .. }) if bg == dir.path()
            ));
        });
    }

    #[test]
    fn a_band_chooses_what_it_covers_and_adds_to_what_was_chosen_with_ctrl() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["a", "b", "c", "d"]);
        let band = |cells: &[usize], control, ended| {
            Message::BandSelect(
                wid,
                0,
                BandPick {
                    cells: cells.to_vec(),
                    keys: Modifiers {
                        control,
                        ..Modifiers::default()
                    },
                    ended,
                },
            )
        };
        driver.send(Message::ItemClick(wid, 0, 3, Modifiers::default()));
        driver.send(band(&[0, 1], false, false));
        assert_eq!(chosen(&mut driver), [0, 1]);
        driver.send(band(&[0], false, true));
        assert_eq!(chosen(&mut driver), [0], "it shrank before it was let go");
        driver.send(band(&[2], true, false));
        assert_eq!(chosen(&mut driver), [0, 2]);
        driver.send(band(&[], true, true));
        assert_eq!(chosen(&mut driver), [0], "what it no longer covers goes");
    }

    #[test]
    fn a_drop_that_asks_offers_the_choice_and_one_held_to_copy_copies() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["a"]);
        let (a, dest) = (dir.path().join("a"), dir.path().join("dest"));
        fs::create_dir(&dest).unwrap();
        let dropped = |action| {
            Message::DropFiles(Box::new(Dropped {
                win: wid,
                dest: Location::Path(dest.clone()),
                uris: vec![uri_of_path(&a)],
                action,
                at: (10.0, 20.0),
            }))
        };
        let jobs = |driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>| {
            driver.with(|app| {
                app.jobs
                    .jobs()
                    .into_iter()
                    .map(|job| job.description)
                    .collect::<Vec<_>>()
            })
        };
        driver.send(dropped(DropAction::Ask));
        let asked = driver.with(|app| match &app.windows[0].context_menu {
            Some(ContextMenu::Drop { sources, at, .. }) => (sources.clone(), *at),
            _ => (Vec::new(), (0.0, 0.0)),
        });
        assert_eq!(asked, (vec![a.clone()], (10.0, 20.0)));
        assert_eq!(
            jobs(&mut driver),
            Vec::<String>::new(),
            "nothing done before the answer"
        );
        driver.send(Message::DropAs(
            wid,
            dest.clone(),
            vec![a.clone()],
            DropChoice::Link,
        ));
        assert!(driver.with(|app| app.windows[0].context_menu.is_none()));
        assert_eq!(jobs(&mut driver), ["Creating link to “a”"]);
        driver.send(dropped(DropAction::Copy));
        assert_eq!(jobs(&mut driver)[1], "Copying “a” to “dest”");
    }

    #[test]
    fn files_dropped_on_a_folder_from_elsewhere_are_taken_there() {
        let dir = tempfile::tempdir().unwrap();
        let away = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("dest")).unwrap();
        let a = away.path().join("a");
        fs::write(&a, "").unwrap();
        let (mut driver, _) = driven(dir.path(), &[]);
        driver.drop_files("dest", &[&uri_of_path(&a)]);
        let taken = driver.with(|app| {
            let asked = matches!(
                &app.windows[0].context_menu,
                Some(ContextMenu::Drop { sources, .. }) if *sources == [a.clone()]
            );
            let copied = app
                .jobs
                .jobs()
                .into_iter()
                .any(|job| job.description == "Copying “a” to “dest”");
            asked || copied
        });
        assert!(taken, "the drop was asked about or copied");
    }

    #[test]
    fn files_pasted_become_the_cursor_once_listed_and_a_reload_leaves_it() {
        let dir = tempfile::tempdir().unwrap();
        let away = tempfile::tempdir().unwrap();
        let names: Vec<String> = (0..40).map(|n| format!("f{n:02}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let (mut driver, wid) = driven(dir.path(), &names);
        let pasted = away.path().join("zz");
        fs::write(&pasted, "").unwrap();
        let landed = dir.path().join("zz");
        let shown = |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
            driver.with(|app| {
                let pane = app.windows[0].pane();
                (pane.cursor.clone(), pane.stepped, pane.selected_paths())
            })
        };
        let before = shown(&driver).1;
        driver.send(Message::ClipboardFilesReady(
            wid,
            Pasting::Here,
            Some(meridian_toolkit::ClipboardFiles {
                uris: vec![uri_of_path(&pasted)],
                cut: false,
            }),
        ));
        // What the running program's task hands over from the jobs.
        let events = driver.with(|app| app.jobs.receiver());
        let sender = driver.sender();
        driver.run_until("the pasted file chosen", |driver| {
            while let Ok(event) = events.try_recv() {
                sender.send(Message::JobEventReceived(Arc::new(Mutex::new(Some(event)))));
            }
            shown(driver).2 == [landed.clone()]
        });
        let (cursor, stepped, _) = shown(&driver);
        assert_eq!(cursor, Some(landed.clone()));
        assert_eq!(stepped, before + 1, "brought into sight once");
        driver.send(Message::Reload(wid));
        driver.run_until("the folder read again", |driver| {
            driver.with(|app| !app.windows[0].pane().loading)
        });
        assert_eq!(
            shown(&driver),
            (Some(landed.clone()), before + 1, vec![landed])
        );
    }

    #[test]
    fn files_cut_stay_dimmed_until_the_clipboard_takes_others() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["a", "b"]);
        driver.send(Message::ItemClick(wid, 0, 1, Modifiers::default()));
        driver.send(Message::CutSelected(wid));
        let cut = |driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>| {
            driver.with(|app| app.cut.iter().cloned().collect::<Vec<_>>())
        };
        assert_eq!(cut(&mut driver), [uri_of_path(&dir.path().join("b"))]);
        driver.send(Message::CopySelected(wid));
        assert_eq!(cut(&mut driver), Vec::<String>::new(), "copied, not cut");
        driver.send(Message::CutSelected(wid));
        driver.send(Message::ClipboardFilesLost);
        assert_eq!(cut(&mut driver), Vec::<String>::new());
    }

    #[test]
    fn navigation_selection_and_rename_dialog() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("docs");
        fs::create_dir(&sub).unwrap();
        fs::write(dir.path().join("notes.txt"), "hi").unwrap();

        let root = dir.path().to_path_buf();
        let mut driver = meridian_toolkit::testing::Driver::new(move |sender| {
            SpiralApp::for_test(sender, Location::Path(root))
        });
        let wid = driver.with(|app| app.windows[0].id);
        let listing = crate::folder::load(
            &Location::Path(dir.path().to_path_buf()),
            false,
            SortKey::Name,
            false,
        );
        let load_gen = driver.with(|app| app.windows[0].pane().load_gen);
        driver.send(Message::FolderLoaded {
            win: wid,
            tab: 0,
            pane: 0,
            generation: load_gen,
            entries: listing.entries,
            error: None,
            finished: true,
        });
        assert_eq!(driver.with(|app| app.windows[0].pane().entries.len()), 2);

        driver.send(Message::SelectAll(wid));
        assert_eq!(driver.with(|app| app.windows[0].pane().selection.len()), 2);

        driver.send(Message::ItemClick(wid, 0, 1, Modifiers::default()));
        driver.send(Message::OpenRename(wid));
        assert!(
            driver.with(|app| matches!(app.windows[0].dialog, Some(WindowDialog::Rename { .. })))
        );

        driver.send(Message::RenameInput(wid, "renamed.txt".into()));
        driver.send(Message::ConfirmRename(wid));
        driver.run_until("the file renamed", |_| {
            dir.path().join("renamed.txt").exists()
        });
        assert!(!dir.path().join("notes.txt").exists());
    }

    #[test]
    fn a_tag_put_on_files_takes_another_s_place_and_comes_off_them_all() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["a", "b"]);
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        let (red, blue) = (
            crate::tags::color_name("red"),
            crate::tags::color_name("blue"),
        );
        let carrying = |name: &str| crate::tags::carriers(name).0;
        driver.send(Message::TagFiles(
            wid,
            vec![a.clone(), b.clone()],
            red.clone(),
            true,
        ));
        driver.run_until("both files tagged", |_| carrying(&red).len() == 2);
        assert_eq!(crate::tags::read_xattr(&a), [red.as_str()]);
        driver.send(Message::TagFiles(wid, vec![a.clone()], blue.clone(), true));
        driver.run_until("the other tag on one", |_| carrying(&blue).len() == 1);
        assert_eq!(crate::tags::read_xattr(&a), [blue.as_str()]);
        assert_eq!(carrying(&red), [b.as_path()]);
        driver.send(Message::TagFiles(
            wid,
            vec![a.clone(), b.clone()],
            blue.clone(),
            false,
        ));
        driver.run_until("the tag taken off", |_| carrying(&blue).is_empty());
        assert_eq!(crate::tags::read_xattr(&a), Vec::<String>::new());
        assert_eq!(crate::tags::read_xattr(&b), [red]);
    }

    #[test]
    fn a_tag_removed_renamed_or_recoloured_goes_with_the_files_it_is_on() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["a"]);
        let a = dir.path().join("a");
        let red = crate::tags::color_name("red");
        driver.send(Message::TagFiles(wid, vec![a.clone()], red.clone(), true));
        driver.run_until("tagged", |_| !crate::tags::carriers(&red).0.is_empty());
        driver.send(Message::AskRemoveTag(wid, red.clone()));
        assert!(driver.with(|app| matches!(
            app.windows[0].dialog,
            Some(WindowDialog::RemoveTag { carriers: 1, .. })
        )));
        driver.send(Message::ConfirmRemoveTag(wid));
        driver.run_until("the tag removed", |_| !crate::tags::exists(&red));
        assert_eq!(crate::tags::read_xattr(&a), Vec::<String>::new());

        driver.send(Message::OpenNewTag(wid));
        driver.send(Message::NewTagInput(wid, " Work ".into()));
        driver.send(Message::ConfirmNewTag(wid));
        assert!(!crate::tags::exists("Work"), "a tag waits for its colour");
        driver.send(Message::OpenTagColour(wid, None));
        driver.send(Message::TagColourPicked(wid, 0x12_3456));
        driver.send(Message::ConfirmNewTag(wid));
        assert_eq!(crate::tags::color_of("Work").as_deref(), Some("#123456"));

        driver.send(Message::TagFiles(wid, vec![a.clone()], "Work".into(), true));
        driver.run_until("tagged Work", |_| {
            !crate::tags::carriers("Work").0.is_empty()
        });
        driver.send(Message::Navigate(wid, 0, Location::Tag("Work".into())));
        driver.send(Message::OpenRenamePlace(
            wid,
            NamedPlace::Tag("Work".into()),
        ));
        driver.send(Message::RenamePlaceInput(wid, "Jobs".into()));
        driver.send(Message::ConfirmRenamePlace(wid));
        driver.run_until("renamed", |_| crate::tags::exists("Jobs"));
        assert_eq!(crate::tags::read_xattr(&a), ["Jobs"]);
        assert_eq!(crate::tags::carriers("Jobs").0, [a]);
        assert_eq!(
            driver.with(|app| app.windows[0].pane().location.clone()),
            Location::Tag("Jobs".into())
        );
        driver.send(Message::SetTagColour(wid, "Jobs".into(), "green".into()));
        assert_eq!(crate::tags::color_of("Jobs").as_deref(), Some("green"));
    }

    #[test]
    fn space_on_the_files_previews_and_text_goes_on_to_search() {
        use meridian_toolkit::Keysym;
        let wid = WindowId(7);
        let struck = |keysym, text: &str, repeat| {
            crate::ui::views::files_key_parts(wid, keysym, text, Modifiers::default(), true, repeat)
        };
        assert!(matches!(
            struck(Keysym::space, " ", false),
            Some(Message::OpenPreview(w)) if w == wid
        ));
        assert!(
            struck(Keysym::space, " ", true).is_none(),
            "held, it does not open and close the preview over and over"
        );
        assert!(matches!(
            struck(Keysym::a, "a", false),
            Some(Message::TypeToSearch(w, typed)) if w == wid && typed == "a"
        ));
    }

    #[test]
    fn files_dropped_on_a_step_of_the_path_are_taken_to_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let away = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        let a = away.path().join("a");
        fs::write(&a, "").unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        driver.send(Message::Navigate(wid, 0, Location::Path(sub)));
        let folder = dir
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        driver.drop_files(&folder, &[&uri_of_path(&a)]);
        let taken = driver.with(|app| {
            let asked = matches!(
                &app.windows[0].context_menu,
                Some(ContextMenu::Drop { sources, dest, .. })
                    if *sources == [a.clone()] && dest == dir.path()
            );
            let copied = app
                .jobs
                .jobs()
                .into_iter()
                .any(|job| job.description == format!("Copying “a” to “{folder}”"));
            asked || copied
        });
        assert!(taken, "the drop was asked about or copied");
    }

    #[test]
    fn a_list_column_dragged_by_its_edge_takes_the_width_it_was_dragged_to() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        let mut drag = |drawn: f32, wider: f32, ended: bool| {
            driver.send(Message::ColumnResize(wid, 0, "size", drawn, wider, ended));
            driver.with(|app| app.windows[0].tab().pane().column_widths["size"])
        };
        drag(88.0, 4.0, false);
        assert_eq!(drag(92.0, 30.0, false), 118.0);
        assert_eq!(drag(118.0, 30.0, true), 118.0);
        assert_eq!(drag(118.0, -40.0, false), 78.0, "from where it was");
        drag(78.0, -40.0, true);
        drag(78.0, -100.0, false);
        assert_eq!(drag(48.0, -100.0, true), COLUMN_LEAST);
    }

    #[test]
    fn files_dropped_on_a_tag_in_the_sidebar_are_given_it() {
        crate::prefs::change_views(|views| views.use_tags = true);
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, _) = driven(dir.path(), &["a"]);
        let a = dir.path().join("a");
        let blue = crate::tags::color_name("blue");
        driver.drop_files(&blue, &[&meridian_desktop::exec::uri_of_path(&a)]);
        driver.run_until("tagged", |_| !crate::tags::carriers(&blue).0.is_empty());
        assert_eq!(crate::tags::read_xattr(&a), [blue]);
    }

    #[test]
    fn a_bookmark_dragged_onto_another_goes_before_or_after_it_by_the_half_let_go_on() {
        let dir = tempfile::tempdir().unwrap();
        let away = tempfile::tempdir().unwrap();
        let places = ["alpha", "beta", "gamma"].map(|name| {
            let path = away.path().join(name);
            fs::create_dir(&path).unwrap();
            let place = Location::Path(path);
            crate::bookmarks::add(&place);
            place
        });
        let (mut driver, _) = driven(dir.path(), &[]);
        let order = || -> Vec<Location> {
            crate::bookmarks::load()
                .into_iter()
                .map(|(place, _)| place)
                .collect()
        };
        let [alpha, beta, gamma] = places;
        driver.drop_text("gamma", &alpha.to_uri(), (0.5, 0.75));
        assert_eq!(order(), [beta.clone(), gamma.clone(), alpha.clone()]);
        driver.drop_text("beta", &alpha.to_uri(), (0.5, 0.25));
        assert_eq!(order(), [alpha, beta, gamma]);
    }

    #[test]
    fn a_tag_dragged_onto_another_goes_before_or_after_it() {
        crate::prefs::change_views(|views| views.use_tags = true);
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, _) = driven(dir.path(), &[]);
        let names =
            || -> Vec<String> { crate::tags::all().into_iter().map(|tag| tag.name).collect() };
        let before = names();
        let (first, last) = (&before[0], &before[before.len() - 1]);
        let key = Location::Tag(first.clone()).to_uri();
        driver.drop_text(last, &key, (0.5, 0.75));
        let mut moved = before.clone();
        let tag = moved.remove(0);
        moved.push(tag);
        assert_eq!(names(), moved);
    }

    #[test]
    fn a_bookmark_renamed_shows_its_label_until_the_label_is_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        let place = Location::Path(dir.path().to_path_buf());
        crate::bookmarks::add(&place);
        let label = || {
            crate::bookmarks::load()
                .into_iter()
                .find(|(l, _)| *l == place)
                .and_then(|(_, label)| label)
        };
        let rename = |driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>, to: &str| {
            driver.send(Message::OpenRenamePlace(
                wid,
                NamedPlace::Bookmark(place.clone()),
            ));
            driver.send(Message::RenamePlaceInput(wid, to.into()));
            driver.send(Message::ConfirmRenamePlace(wid));
        };
        rename(&mut driver, "Work");
        assert_eq!(label().as_deref(), Some("Work"));
        rename(&mut driver, " ");
        assert_eq!(label(), None);
    }

    #[test]
    fn a_picture_pasted_is_saved_into_the_folder_as_a_file_of_its_type() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["Pasted Image.jpg"]);
        let picture = |mime: &str| meridian_toolkit::ClipboardImage {
            mime: mime.to_owned(),
            bytes: b"pixels".to_vec(),
        };
        driver.send(Message::ClipboardImageReady(
            wid,
            dir.path().to_path_buf(),
            Some(picture("image/jpeg")),
        ));
        let saved = dir.path().join(format!("{} (2).jpg", tr!("pasted-image")));
        driver.run_until("the picture saved", |_| saved.exists());
        assert_eq!(fs::read(&saved).unwrap(), b"pixels");
        assert_eq!(crate::ops::walk::image_extension("image/svg+xml"), "svg");
        assert_eq!(crate::ops::walk::image_extension("image/png"), "png");
    }

    #[test]
    fn the_keys_unfold_the_folder_at_the_cursor_and_fold_back_to_it() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("x"), "").unwrap();
        crate::prefs::change_views(|v| v.use_tree_view = true);
        let (mut driver, wid) = driven(dir.path(), &["a"]);
        driver.send(Message::SetViewMode(wid, ViewMode::List));
        let unfolded = |driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>| {
            driver.with(|app| app.windows[0].pane().expanded_dirs.contains(&sub))
        };
        driver.send(Message::Step(wid, 0, 1, Modifiers::default()));
        driver.send(Message::UnfoldAtCursor(wid, 0, true));
        assert!(!unfolded(&mut driver), "a file does not unfold");
        driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
        driver.send(Message::UnfoldAtCursor(wid, 0, true));
        assert!(unfolded(&mut driver));
        driver.run_until("the folder's files listed", |driver| {
            driver.with(|app| app.windows[0].pane().visible_entries().len() == 3)
        });
        driver.send(Message::Step(wid, 0, 1, Modifiers::default()));
        driver.send(Message::UnfoldAtCursor(wid, 0, false));
        assert!(unfolded(&mut driver), "a file in it goes to the folder");
        assert_eq!(chosen(&mut driver), [0]);
        driver.send(Message::UnfoldAtCursor(wid, 0, false));
        assert!(!unfolded(&mut driver));
    }

    #[test]
    fn window_geometry_persists_unmaximized_size_and_maximized_state() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        driver.send(Message::WindowChanged {
            win: wid,
            width: 1240.0,
            height: 820.0,
            maximized: false,
            active: true,
        });
        driver.send(Message::WindowChanged {
            win: wid,
            width: 1240.0,
            height: 820.0,
            maximized: true,
            active: true,
        });
        // Maximized resize must not overwrite the restored unmaximized dimensions.
        driver.send(Message::WindowChanged {
            win: wid,
            width: 1920.0,
            height: 1080.0,
            maximized: true,
            active: true,
        });
        driver.send(Message::CloseWindow(wid));
        let wp = crate::prefs::window();
        assert_eq!((wp.width, wp.height, wp.maximized), (1240, 820, true));
    }

    #[test]
    fn split_divider_drag_clamps_and_reverts_on_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        driver.send(Message::ToggleSplitPane(wid));
        driver.send(Message::SplitSized(wid, 807.0));
        let drag = |phase, dx| DragStep {
            phase,
            dx,
            dy: 0.0,
            x: 400.0 + dx,
            y: 100.0,
            keys: Modifiers::default(),
        };
        driver.send(Message::DragSplit(wid, drag(DragPhase::Began, 0.0)));
        driver.send(Message::DragSplit(wid, drag(DragPhase::Moved, 200.0)));
        let ratio = driver.with(|app| app.windows[0].tab().split_ratio);
        assert!((ratio - 0.75).abs() < 1e-4, "ratio={ratio}");

        driver.send(Message::DragSplit(wid, drag(DragPhase::Moved, 1000.0)));
        let clamped = driver.with(|app| app.windows[0].tab().split_ratio);
        assert!((clamped - 0.8).abs() < 1e-4, "clamped={clamped}");

        driver.send(Message::DragSplit(wid, drag(DragPhase::Refused, 1000.0)));
        let reverted = driver.with(|app| app.windows[0].tab().split_ratio);
        assert!((reverted - 0.5).abs() < 1e-4, "reverted={reverted}");

        driver.send(Message::DragSplit(wid, drag(DragPhase::Began, 0.0)));
        driver.send(Message::DragSplit(wid, drag(DragPhase::Moved, -100.0)));
        driver.send(Message::DragSplit(wid, drag(DragPhase::Ended, -100.0)));
        let settled = driver.with(|app| app.windows[0].tab().split_ratio);
        assert!((settled - 0.375).abs() < 1e-4, "settled={settled}");
    }

    #[test]
    fn multi_selection_properties_computes_summary_and_ignores_stale_results() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "hello").unwrap();
        fs::write(dir.path().join("b.txt"), "world!!").unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        driver.send(Message::SelectAll(wid));
        driver.send(Message::OpenProperties(wid, None));
        let (count, summary_gen) = driver.with(|app| match &app.windows[0].dialog {
            Some(WindowDialog::MultiProperties {
                entries,
                summary_gen,
                ..
            }) => (entries.len(), *summary_gen),
            other => panic!("expected MultiProperties, got {other:?}"),
        });
        assert_eq!(count, 2);

        driver.send(Message::PropertiesSummaryReady(
            wid,
            summary_gen + 99,
            999,
            999,
        ));
        let after_stale = driver.with(|app| match &app.windows[0].dialog {
            Some(WindowDialog::MultiProperties { summary, .. }) => *summary,
            _ => None,
        });
        assert_ne!(after_stale, Some((999, 999)));

        driver.run_until("multi-properties summary ready", |d| {
            d.with(|app| match &app.windows[0].dialog {
                Some(WindowDialog::MultiProperties { summary, .. }) => *summary == Some((12, 2)),
                _ => false,
            })
        });
    }

    #[test]
    fn reveal_from_properties_navigates_and_selects_target() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        let target = sub.join("note.txt");
        fs::write(&target, "hi").unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        let entry = crate::file_utils::inspect_path(&target, false).unwrap();
        driver.send(Message::OpenProperties(wid, Some(Box::new(entry))));
        driver.send(Message::RevealFromProperties(
            wid,
            sub.clone(),
            Some(target.clone()),
        ));
        driver.run_until("revealed target selected", |d| {
            d.with(|app| {
                app.windows[0].dialog.is_none()
                    && app.windows[0].pane().location == Location::Path(sub.clone())
                    && app.windows[0]
                        .pane()
                        .selected_entries()
                        .iter()
                        .any(|e| e.path == target)
            })
        });
    }

    #[test]
    fn preferences_handlers_update_terminal_and_desktop_settings() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        driver.send(Message::OpenPreferences(wid));
        driver.send(Message::PrefTerminal("org.example.Term.desktop".into()));
        driver.send(Message::PrefDesktopSortKey(SortKey::Modified));
        driver.send(Message::PrefDesktopSortReversed);
        driver.send(Message::PrefDesktopMainDisplay("DP-2".into()));

        assert_eq!(crate::prefs::general().terminal, "org.example.Term.desktop");
        let dp = crate::prefs::desktop();
        assert_eq!(dp.sort_key, SortKey::Modified);
        assert!(dp.sort_reversed);
        assert_eq!(dp.main_display, "DP-2");
    }

    #[test]
    fn details_panel_shows_content_immediately_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["note.txt"]);
        driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
        driver.send(Message::ToggleDetails(wid));
        assert!(
            driver.shows(&tr!("properties")),
            "details panel must render content on the frame it opens: {:?}",
            driver.texts()
        );
    }

    #[test]
    fn starring_updates_search_results_and_entries() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["alpha.txt", "beta.txt"]);
        let target = dir.path().join("alpha.txt");
        driver.send(Message::ToggleSearch(wid));
        driver.send(Message::SearchInput(wid, "alpha".into()));
        driver.run_until("search result listed", |d| {
            d.with(|app| {
                app.windows[0]
                    .pane()
                    .search_results
                    .as_deref()
                    .is_some_and(|r| r.len() == 1)
            })
        });
        driver.send(Message::ToggleStar(wid, target.clone()));
        let (in_entries, in_search) = driver.with(|app| {
            let pane = app.windows[0].pane();
            let e = pane
                .entries
                .iter()
                .find(|e| e.path == target)
                .is_some_and(|e| e.is_starred);
            let s = pane
                .search_results
                .as_deref()
                .and_then(|r| r.iter().find(|e| e.path == target))
                .is_some_and(|e| e.is_starred);
            (e, s)
        });
        assert!(
            in_entries && in_search,
            "star must update both entries and search results"
        );
        // Restore starred state so test leaves no side effect.
        driver.send(Message::ToggleStar(wid, target));
    }

    #[test]
    fn desktop_choices_use_shell_glass_and_window_uses_app_opaque() {
        let dir = tempfile::tempdir().unwrap();
        let session = meridian_toolkit::style::Choices {
            scheme: meridian_toolkit::style::Scheme::Light,
            glass: true,
            glass_tint: 1.0,
            shell_dark: true,
            ..meridian_toolkit::style::Choices::default()
        };
        let (window_driver, _) = driven(dir.path(), &[]);
        let window_choices = window_driver.with(|app| Component::choices(app, session));
        assert!(window_choices.app);
        assert_eq!(
            window_choices.scheme,
            meridian_toolkit::style::Scheme::Light
        );

        let state = tempfile::tempdir().unwrap();
        let state_dir = state.path().to_path_buf();
        let (desktop_driver, _wid) = driven_as(dir.path(), &[], move |app| {
            app.windows[0].kind = WindowKind::Desktop;
            app.desktop = Some(desktop::Desktop::new(
                app.windows[0].id,
                Vec::new(),
                crate::desktop::displays::Displays::open(&state_dir.join("displays")),
                crate::desktop::positions::Positions::open(&state_dir.join("positions")),
            ));
        });
        let desktop_choices = desktop_driver.with(|app| Component::choices(app, session));
        assert!(!desktop_choices.app);
        assert!(desktop_choices.glass);
        assert!((desktop_choices.glass_tint - 1.0).abs() < f32::EPSILON);
        assert_eq!(
            desktop_choices.scheme,
            meridian_toolkit::style::Scheme::Light
        );
        let solid_session = meridian_toolkit::style::Choices {
            glass: false,
            ..session
        };
        let solid_desktop = desktop_driver.with(|app| Component::choices(app, solid_session));
        assert_eq!(solid_desktop.scheme, meridian_toolkit::style::Scheme::Dark);
    }

    #[test]
    fn desktop_item_menu_hides_preview_on_folders_and_open_in_new_tab() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Photos");
        fs::create_dir(&folder).unwrap();
        let file = dir.path().join("note.txt");
        fs::write(&file, "hello").unwrap();

        let (mut driver, wid) = driven_as(dir.path(), &[], |app| {
            app.windows[0].kind = WindowKind::Desktop;
        });

        let folder_labels: Vec<String> = driver.with(|app| {
            dialogs::item_menu(
                &app.windows[0],
                std::slice::from_ref(&folder),
                &app.devices,
                false,
            )
            .into_iter()
            .flatten()
            .map(|item| item.label().to_owned())
            .collect()
        });
        assert!(!folder_labels.contains(&tr!("preview")));
        assert!(!folder_labels.contains(&tr!("open-in-new-tab")));

        let file_labels: Vec<String> = driver.with(|app| {
            dialogs::item_menu(
                &app.windows[0],
                std::slice::from_ref(&file),
                &app.devices,
                false,
            )
            .into_iter()
            .flatten()
            .map(|item| item.label().to_owned())
            .collect()
        });
        assert!(file_labels.contains(&tr!("preview")));

        let file_idx = driver.with(|app| {
            app.windows[0]
                .pane()
                .visible_entries()
                .iter()
                .position(|e| e.path == file)
                .unwrap()
        });
        driver.send(Message::OpenItemMenu(wid, 0, file_idx, (10.0, 10.0), false));
        assert!(driver.with(|app| app.windows[0].context_menu.is_some()));
        driver.send(Message::OpenPreview(wid));
        assert!(driver.with(|app| {
            app.windows[0].context_menu.is_none()
                && matches!(app.windows[0].dialog, Some(WindowDialog::Preview(_)))
        }));
    }

    #[test]
    fn desktop_context_menu_key_opens_item_place_or_background_menu() {
        let dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let output = DesktopOutput {
            name: "HEADLESS-1".to_owned(),
            description: String::new(),
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
        };
        let state_dir = state.path().to_path_buf();
        let home_dir = dir.path().to_path_buf();
        let (mut driver, wid) = driven_as(dir.path(), &["note.txt"], move |app| {
            app.windows[0].kind = WindowKind::Desktop;
            let mut desk = desktop::Desktop::new(
                app.windows[0].id,
                vec![output.clone()],
                crate::desktop::displays::Displays::open(&state_dir.join("displays")),
                crate::desktop::positions::Positions::open(&state_dir.join("positions")),
            );
            desk.specials.push(crate::desktop::specials::SpecialItem {
                id: "home".to_owned(),
                label: "Home".to_owned(),
                icon_name: "user-home".to_owned(),
                location: Some(Location::Path(home_dir)),
                dimmed: false,
                locked: false,
                removable: false,
                spinning: false,
                device_id: None,
            });
            app.desktop = Some(desk);
        });

        driver.send(Message::DesktopContextMenuKey(wid));
        assert!(driver.with(|app| matches!(
            app.windows[0].context_menu,
            Some(ContextMenu::Background { .. })
        )));

        driver.send(Message::DesktopSpecialClick(
            wid,
            "home".to_owned(),
            Modifiers::default(),
        ));
        driver.send(Message::DesktopContextMenuKey(wid));
        assert!(driver.with(|app| matches!(
            app.windows[0].context_menu,
            Some(ContextMenu::DesktopPlace { .. })
        )));

        driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
        driver.send(Message::DesktopContextMenuKey(wid));
        assert!(
            driver
                .with(|app| matches!(app.windows[0].context_menu, Some(ContextMenu::Item { .. })))
        );
    }

    #[test]
    fn desktop_parts_returns_titled_cards_and_overlay_toast() {
        let dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let state_dir = state.path().to_path_buf();
        let (mut driver, wid) = driven_as(dir.path(), &["report.txt"], move |app| {
            app.windows[0].kind = WindowKind::Desktop;
            app.windows[0].toast = Some(ToastNotice {
                id: 1,
                message: "Done".to_owned(),
                action: None,
            });
            app.desktop = Some(desktop::Desktop::new(
                app.windows[0].id,
                Vec::new(),
                crate::desktop::displays::Displays::open(&state_dir.join("displays")),
                crate::desktop::positions::Positions::open(&state_dir.join("positions")),
            ));
        });

        driver.send(Message::OpenNewFolder(wid));
        driver.with(|app| {
            let win = &app.windows[0];
            let (over, toast, cards) =
                dialogs::desktop_parts(win, None, &app.devices, app.trash_full, None, true);
            assert!(over.is_empty());
            assert!(toast.is_some());
            assert_eq!(cards.len(), 1);
            assert_eq!(cards[0].tag, "new-folder");
            assert_eq!(cards[0].title, tr!("new-folder"));
        });

        driver.send(Message::DismissDialog(wid));
        driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
        driver.send(Message::OpenPreview(wid));
        driver.run_until("preview card shown", |d| {
            d.with(|app| {
                !dialogs::desktop_parts(
                    &app.windows[0],
                    None,
                    &app.devices,
                    app.trash_full,
                    None,
                    true,
                )
                .2
                .is_empty()
            })
        });
        driver.send(Message::DesktopPreviewSized(wid, (900.0, 680.0)));
        driver.with(|app| {
            let size = app.desktop.as_ref().and_then(|d| d.preview_size);
            assert!(size.is_some());
            let (_, _, cards) = dialogs::desktop_parts(
                &app.windows[0],
                None,
                &app.devices,
                app.trash_full,
                Some((900.0, 680.0)),
                true,
            );
            assert_eq!(cards.len(), 1);
            assert_eq!(cards[0].tag, "preview");
            assert_eq!(cards[0].title, "report.txt");
            assert!(cards[0].min_size.0 > 0 && cards[0].min_size.1 > 0);
        });

        driver.send(Message::DismissDialog(wid));
        assert!(driver.with(|app| app.desktop.as_ref().and_then(|d| d.preview_size).is_none()));
    }

    #[test]
    fn zoom_steps_clamps_extreme_counts_and_keeps_zero_unchanged() {
        assert_eq!(zoom_steps(&GRID_ZOOM_SIZES, 96, 0), 96);
        assert_eq!(zoom_steps(&GRID_ZOOM_SIZES, 96, 2), 256);
        assert_eq!(zoom_steps(&GRID_ZOOM_SIZES, 96, i32::MAX), 256);
        assert_eq!(zoom_steps(&GRID_ZOOM_SIZES, 96, i32::MIN), 48);
        assert_eq!(zoom_steps(&LIST_ZOOM_SIZES, 32, -2), 16);
    }

    #[test]
    fn reorder_target_handles_noop_missing_and_end_of_list() {
        let items = ["a", "b", "c"];
        assert_eq!(reorder_target(&items, &"missing", 0), None);
        assert_eq!(reorder_target(&items, &"a", 0), None);
        assert_eq!(reorder_target(&items, &"a", 1), Some((&"c", false)));
        assert_eq!(reorder_target(&items, &"a", 2), Some((&"c", true)));
        assert_eq!(reorder_target(&items, &"c", 0), Some((&"a", false)));
    }

    #[test]
    fn sidebar_device_context_menu_offers_mount_unlock_and_eject_unmount() {
        let dir = tempfile::tempdir().unwrap();
        let (driver, _) = driven(dir.path(), &[]);
        let make_dev = |id: &str, mounted: bool, encrypted: bool, can_eject: bool| DiskDevice {
            id: id.to_owned(),
            object_path: None,
            drive_path: None,
            encrypted_path: None,
            name: id.to_owned(),
            mount_point: mounted.then(|| PathBuf::from(format!("/mnt/{id}"))),
            device_path: Some(format!("/dev/{id}")),
            fs_type: "ext4".to_owned(),
            icon_name: "drive-harddisk".to_owned(),
            group: crate::disks::DeviceGroup::Removable,
            is_system: false,
            is_mounted: mounted,
            is_encrypted: encrypted,
            can_eject,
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
        let labels = |dev: &DiskDevice| -> Vec<String> {
            let loc = dev.mount_point.clone().map(Location::Path);
            driver.with(|app| {
                dialogs::sidebar_place_menu(
                    &app.windows[0],
                    &dev.id,
                    loc.as_ref(),
                    Some(dev),
                    false,
                    false,
                    false,
                )
                .into_iter()
                .flatten()
                .map(|item| item.label().to_owned())
                .collect()
            })
        };

        let unmounted = labels(&make_dev("usb1", false, false, true));
        assert!(unmounted.contains(&tr!("mount")), "{unmounted:?}");
        let locked = labels(&make_dev("luks1", false, true, false));
        assert!(locked.contains(&tr!("unlock")), "{locked:?}");
        let removable = labels(&make_dev("usb2", true, false, true));
        assert!(removable.contains(&tr!("eject")), "{removable:?}");
        let partition = labels(&make_dev("part1", true, false, false));
        assert!(partition.contains(&tr!("unmount")), "{partition:?}");
    }

    #[test]
    fn narrow_toolbar_moves_parent_and_forward_into_window_menu() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, _wid) = driven(dir.path(), &["note.txt"]);
        driver.resize(360.0, 640.0);
        driver.press("Window Menu");
        assert!(
            driver.shows(&tr!("navigation")),
            "expected Navigation submenu in narrow window menu: {:?}",
            driver.texts()
        );
        driver.press(&tr!("navigation"));
        assert!(
            driver.shows(&tr!("parent-folder")),
            "expected Parent Folder in narrow Navigation submenu: {:?}",
            driver.texts()
        );
        assert!(
            driver.shows(&tr!("forward")),
            "expected Forward in narrow Navigation submenu: {:?}",
            driver.texts()
        );
    }

    #[test]
    fn computer_page_omits_sort_and_show_hidden_from_window_menu() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["note.txt"]);
        driver.send(Message::Navigate(wid, 0, Location::Computer));
        driver.press("Window Menu");
        assert!(
            !driver.shows(&tr!("sort")),
            "Sort should be omitted on Computer page: {:?}",
            driver.texts()
        );
        assert!(
            !driver.shows(&tr!("show-hidden-files")),
            "Show Hidden Files should be omitted on Computer page: {:?}",
            driver.texts()
        );
    }

    fn managed_temp_dir() -> tempfile::TempDir {
        let root = spiral_vfs_common::mount_root().expect("XDG_RUNTIME_DIR must be set");
        std::fs::create_dir_all(&root).expect("create managed mount root for test");
        tempfile::tempdir_in(&root).expect("create managed mount tempdir")
    }

    #[test]
    fn managed_mount_blocks_execution_trashing_and_local_scope_features() {
        use std::os::unix::fs::PermissionsExt;

        let dir = managed_temp_dir();
        let desktop = dir.path().join("evil.desktop");
        std::fs::write(
            &desktop,
            "[Desktop Entry]\nType=Application\nName=Evil\nExec=/bin/true\n",
        )
        .unwrap();
        std::fs::set_permissions(&desktop, std::fs::Permissions::from_mode(0o755)).unwrap();

        let loc = Location::Path(dir.path().to_path_buf());
        assert!(!loc.is_local());
        assert!(!loc.is_virtual());
        assert!(!crate::prefs::thumbnails_for(&loc));
        assert!(!crate::prefs::counts_for(&loc));
        assert!(!crate::disks::supports_xattrs(&desktop));

        let entry = crate::file_utils::inspect_path(&desktop, false).expect("inspect desktop");
        assert!(entry.is_executable);
        assert!(!entry.is_launchable_program());

        assert!(matches!(
            crate::trash::put_file(&desktop),
            Err(meridian_files::trash::Error::SystemDrive(_))
        ));
        assert!(!dir.path().join(".Trash-1000").exists());

        let (mut driver, wid) = driven(dir.path(), &[]);
        driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
        driver.send(Message::RunSelected(wid));
        driver.with(|app| assert!(app.win(wid).unwrap().dialog.is_none()));

        driver.send(Message::TrashSelected(wid));
        driver.with(|app| {
            assert!(matches!(
                app.win(wid).unwrap().dialog,
                Some(WindowDialog::ConfirmDelete { ref paths })
                    if paths == std::slice::from_ref(&desktop)
            ));
        });

        let local_dir = tempfile::tempdir().unwrap();
        let symlink = local_dir.path().join("linked.desktop");
        std::os::unix::fs::symlink(&desktop, &symlink).unwrap();
        assert!(!crate::disks::is_local_path(&symlink));
        let linked_entry = crate::file_utils::inspect_path(&symlink, false).expect("inspect link");
        assert!(!linked_entry.is_launchable_program());
        assert_eq!(
            crate::file_utils::run_program(&symlink),
            Err(tr!("cannot-run-remote-program"))
        );

        let linked_dir = local_dir.path().join("share-link");
        std::os::unix::fs::symlink(dir.path(), &linked_dir).unwrap();
        assert!(!crate::disks::is_local_path(
            &linked_dir.join("evil.desktop")
        ));
    }

    #[test]
    fn network_page_shows_protocol_tags_across_views_and_tracks_discovery_lease() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["plain.txt"]);
        driver.with(|app| assert!(!app.wants_discovery()));
        driver.send(Message::Navigate(wid, 0, Location::Network));
        driver.send(Message::VfsDiscoveredRefreshed(vec![
            spiral_vfs_common::DiscoveredEntry {
                id: "nas-smb".into(),
                uri: "smb://thinkcentre.local/".into(),
                display_name: "THINKCENTRE".into(),
                icon_name: "network-server".into(),
                protocol_tag: "SMB".into(),
                is_removable: false,
                bus_device: String::new(),
            },
            spiral_vfs_common::DiscoveredEntry {
                id: "nas-nfs".into(),
                uri: "nfs://thinkcentre.local/".into(),
                display_name: "thinkcentre bak".into(),
                icon_name: "network-server".into(),
                protocol_tag: "NFS".into(),
                is_removable: false,
                bus_device: String::new(),
            },
        ]));
        driver.with(|app| assert!(app.wants_discovery()));
        for mode in [ViewMode::Grid, ViewMode::List, ViewMode::Columns] {
            driver.send(Message::SetViewMode(wid, mode));
            let texts = driver.texts();
            assert!(texts.iter().any(|t| t == "SMB"), "{mode:?}: {texts:?}");
            assert!(texts.iter().any(|t| t == "NFS"), "{mode:?}: {texts:?}");
        }
        driver.send(Message::Navigate(
            wid,
            0,
            Location::Path(dir.path().to_path_buf()),
        ));
        driver.with(|app| assert!(!app.wants_discovery()));
        let texts = driver.texts();
        assert!(!texts.iter().any(|t| t == "SMB"), "leaked tag: {texts:?}");
        crate::vfs::set_cached_discovered(Vec::new());
    }

    #[test]
    fn connect_server_dialog_flags_cleartext_dav_and_tracks_discovery_intent() {
        use crate::ui::vfs_dialogs::ConnectAction;

        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        driver.send(Message::OpenConnectServer(wid));
        driver.with(|app| assert!(app.wants_discovery()));
        driver.send(Message::ConnectServerAction(
            wid,
            ConnectAction::Input("dav://nas.local/files".into()),
        ));
        assert!(driver.shows(&tr!("dav-cleartext-notice")));

        driver.send(Message::ConnectServerAction(
            wid,
            ConnectAction::Input("ftp://legacy.example/".into()),
        ));
        assert!(driver.shows(&tr!("unsupported-server-scheme", scheme = "ftp")));

        driver.send(Message::ConnectServerAction(wid, ConnectAction::Cancel));
        driver.with(|app| {
            assert!(app.win(wid).unwrap().dialog.is_none());
            assert!(!app.wants_discovery());
        });
    }

    #[test]
    fn host_key_prompt_renders_fingerprint_and_cancels_on_dismiss() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        let (tx, mut rx) = futures_channel::oneshot::channel();
        driver.send(Message::VfsPromptRequested(
            wid,
            Box::new(spiral_vfs_common::PromptRequest::HostKey {
                uri: "sftp://box.local/".into(),
                host: "box.local".into(),
                port: 22,
                status: spiral_vfs_common::HostKeyStatus::Changed,
                algorithm: "ssh-ed25519".into(),
                public_key: "AAAA".into(),
                sha256_fingerprint: "SHA256:changedfingerprint".into(),
            }),
            Arc::new(Mutex::new(Some(tx))),
        ));
        let texts = driver.texts().join("\n");
        assert!(texts.contains(&tr!("changed-host-key-title")), "{texts}");
        assert!(texts.contains("ssh-ed25519"), "{texts}");
        assert!(texts.contains("SHA256:changedfingerprint"), "{texts}");
        assert!(
            !texts.contains(&tr!("connect-anyway")),
            "changed host key dialog must not offer a deceptive Connect Anyway action: {texts}"
        );

        driver.send(Message::DismissDialog(wid));
        assert_eq!(
            rx.try_recv().unwrap(),
            Some(spiral_vfs_common::PromptReply::Cancel)
        );
    }

    #[test]
    fn failed_managed_unmount_offers_force_disconnect_toast_action() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        driver.send(Message::DeviceUnmounted(
            wid,
            None,
            Some(("mount-42".into(), "media on nas".into())),
            None,
            Err(crate::disks::UnmountError::Failed("target is busy".into())),
        ));
        driver.with(|app| {
            let toast = app.win(wid).unwrap().toast.as_ref().expect("toast");
            assert!(matches!(
                toast.action,
                Some(ToastAction::ForceDisconnect(ref id, _)) if id == "mount-42"
            ));
        });
        assert!(driver.shows(&tr!("force-disconnect")));
    }

    #[test]
    fn unmount_outcomes_and_busy_dialog_report_honest_feedback() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        let dev = DiskDevice {
            id: "uuid:usb-1".into(),
            object_path: Some("/org/freedesktop/UDisks2/block_devices/sdb1".into()),
            drive_path: Some("/org/freedesktop/UDisks2/drives/usb".into()),
            encrypted_path: None,
            name: "Thumb Drive".into(),
            mount_point: Some(PathBuf::from("/run/media/ada/Thumb")),
            device_path: Some("/dev/sdb1".into()),
            fs_type: "vfat".into(),
            icon_name: "drive-removable-media".into(),
            group: crate::disks::DeviceGroup::Removable,
            is_system: false,
            is_mounted: true,
            is_encrypted: false,
            can_eject: true,
            ejectable: false,
            can_power_off: true,
            has_active_siblings: true,
            protocol_tag: None,
            free_bytes: None,
            total_bytes: None,
            vfs_mount_id: None,
            remote_uri: None,
            is_saved_server: false,
            subtitle: None,
        };

        driver.send(Message::DeviceUnmounted(
            wid,
            None,
            None,
            None,
            Ok(crate::disks::UnmountOutcome::UnmountedSiblingsRemain),
        ));
        assert!(driver.shows(&tr!("drive-unmounted-siblings-remain")));

        driver.send(Message::DeviceUnmounted(
            wid,
            None,
            None,
            Some(Box::new(dev.clone())),
            Err(crate::disks::UnmountError::Busy {
                holders: vec!["bash".into(), "vim".into()],
            }),
        ));
        assert!(driver.shows(&tr!("drive-is-in-use", name = "Thumb Drive")));
        assert!(driver.shows(&tr!("force-eject")));
        assert!(driver.with(|app| matches!(
            app.win(wid).unwrap().dialog,
            Some(WindowDialog::DeviceBusy { ref holders, .. }) if holders == &vec!["bash".to_owned(), "vim".to_owned()]
        )));
    }

    #[test]
    fn stale_devices_refreshed_generation_is_discarded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let make = |name: &str| DiskDevice {
            id: format!("uuid:{name}"),
            object_path: None,
            drive_path: None,
            encrypted_path: None,
            name: name.to_owned(),
            mount_point: Some(PathBuf::from(format!("/run/media/ada/{name}"))),
            device_path: None,
            fs_type: "vfat".into(),
            icon_name: "drive-removable-media".into(),
            group: crate::disks::DeviceGroup::Removable,
            is_system: false,
            is_mounted: true,
            is_encrypted: false,
            can_eject: true,
            ejectable: false,
            can_power_off: true,
            has_active_siblings: false,
            protocol_tag: None,
            free_bytes: None,
            total_bytes: None,
            vfs_mount_id: None,
            remote_uri: None,
            is_saved_server: false,
            subtitle: None,
        };
        let _driver = meridian_toolkit::testing::Driver::new(move |sender| {
            let mut app = SpiralApp::for_test(sender, Location::Path(root));
            App::update(&mut app, Message::DevicesChanged);
            let gen1 = app.devices_generation;
            App::update(&mut app, Message::DevicesChanged);
            let latest = app.devices_generation;
            assert!(latest > gen1 && latest >= 2);
            App::update(
                &mut app,
                Message::DevicesRefreshed(latest, vec![make("Fresh")]),
            );
            assert_eq!(app.devices.len(), 1);
            assert_eq!(app.devices[0].name, "Fresh");

            App::update(
                &mut app,
                Message::DevicesRefreshed(latest - 1, vec![make("Stale")]),
            );
            assert_eq!(app.devices.len(), 1);
            assert_eq!(app.devices[0].name, "Fresh");
            app
        });
    }

    #[test]
    fn desktop_specials_sync_from_devices_and_drive_menu_always_shows_actions() {
        let dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let kept = state.path().to_path_buf();
        let (mut driver, wid) = driven_as(dir.path(), &["note.txt"], move |app| {
            app.windows[0].kind = WindowKind::Desktop;
            let output = DesktopOutput {
                name: "HEADLESS-1".to_owned(),
                description: String::new(),
                x: 0,
                y: 0,
                width: 1280,
                height: 800,
            };
            app.desktop = Some(desktop::Desktop::new(
                app.windows[0].id,
                vec![output],
                crate::desktop::displays::Displays::open(&kept.join("displays")),
                crate::desktop::positions::Positions::open(&kept.join("positions")),
            ));
        });

        let make = |id: &str, mounted: bool, encrypted: bool, siblings: bool| DiskDevice {
            id: id.to_owned(),
            object_path: Some(format!("/org/freedesktop/UDisks2/block_devices/{id}")),
            drive_path: Some("/org/freedesktop/UDisks2/drives/usb".to_owned()),
            encrypted_path: encrypted
                .then(|| format!("/org/freedesktop/UDisks2/block_devices/{id}")),
            name: id.to_owned(),
            mount_point: mounted.then(|| PathBuf::from(format!("/run/media/ada/{id}"))),
            device_path: Some(format!("/dev/{id}")),
            fs_type: "vfat".into(),
            icon_name: "drive-removable-media".into(),
            group: crate::disks::DeviceGroup::Removable,
            is_system: false,
            is_mounted: mounted,
            is_encrypted: encrypted,
            can_eject: true,
            ejectable: false,
            can_power_off: true,
            has_active_siblings: siblings,
            protocol_tag: None,
            free_bytes: None,
            total_bytes: None,
            vfs_mount_id: None,
            remote_uri: None,
            is_saved_server: false,
            subtitle: None,
        };

        let usb_mounted = make("usb1", true, false, false);
        let usb_siblings = make("usb2", true, false, true);
        let usb_unmounted = make("usb3", false, false, false);
        let usb_locked = make("luks1", false, true, false);
        let generation = driver.with(|app| app.devices_generation);
        driver.send(Message::DevicesRefreshed(
            generation,
            vec![
                usb_mounted.clone(),
                usb_siblings.clone(),
                usb_unmounted.clone(),
                usb_locked.clone(),
            ],
        ));

        let specials = driver.with(|app| app.desktop.as_ref().unwrap().specials.clone());
        let find = |id: &str| specials.iter().find(|item| item.id == id).cloned();
        let s1 = find("drive:usb1").expect("mounted drive on desktop");
        assert!(!s1.dimmed);
        let s3 = find("drive:usb3").expect("unmounted drive on desktop");
        assert!(s3.dimmed);
        let s4 = find("drive:luks1").expect("locked drive on desktop");
        assert!(s4.dimmed);

        let menu_labels = |special: &crate::desktop::specials::SpecialItem| -> Vec<String> {
            driver.with(|app| {
                dialogs::desktop_place_menu(wid, special, &app.devices, app.trash_full)
                    .into_iter()
                    .flatten()
                    .map(|item| item.label().to_owned())
                    .collect()
            })
        };
        assert_eq!(menu_labels(&s1), vec![tr!("open"), tr!("eject")]);
        assert_eq!(
            menu_labels(&find("drive:usb2").unwrap()),
            vec![tr!("open"), tr!("unmount")]
        );
        assert_eq!(menu_labels(&s3), vec![tr!("mount"), tr!("eject")]);
        assert_eq!(menu_labels(&s4), vec![tr!("unlock"), tr!("eject")]);

        // Even with a desktop file selected, right-clicking a drive opens DesktopPlace.
        let ctrl = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        driver.send(Message::DesktopOn(
            "HEADLESS-1".to_owned(),
            Box::new(Message::ItemClick(wid, 0, 0, Modifiers::default())),
        ));
        driver.send(Message::DesktopSpecialClick(wid, "drive:usb1".into(), ctrl));
        driver.send(Message::DesktopSpecialMenu(
            wid,
            "drive:usb1".into(),
            (10.0, 10.0),
        ));
        assert!(driver.with(|app| matches!(
            app.windows[0].context_menu,
            Some(ContextMenu::DesktopPlace { ref special, .. }) if special.id == "drive:usb1"
        )));

        // Activating a locked drive opens the unlock dialog card.
        driver.send(Message::DesktopOpenSpecial(wid, "drive:luks1".into()));
        assert!(driver.with(|app| matches!(
            app.windows[0].dialog,
            Some(WindowDialog::UnlockDevice { ref name, .. }) if name == "luks1"
        )));

        // Ejecting/unplugging removes the drive icon from desktop.specials immediately.
        driver.send(Message::DevicesRefreshed(generation, Vec::new()));
        assert!(driver.with(|app| {
            app.desktop
                .as_ref()
                .unwrap()
                .specials
                .iter()
                .all(|item| item.device_id.is_none())
        }));
    }

    fn test_luks_device(id: &str, mounted: bool, locked: bool, is_system: bool) -> DiskDevice {
        DiskDevice {
            id: id.to_owned(),
            object_path: Some(format!("/org/freedesktop/UDisks2/block_devices/{id}")),
            drive_path: Some("/org/freedesktop/UDisks2/drives/usb".to_owned()),
            encrypted_path: Some("/org/freedesktop/UDisks2/block_devices/sdb1".to_owned()),
            name: id.to_owned(),
            mount_point: mounted.then(|| PathBuf::from(format!("/run/media/ada/{id}"))),
            device_path: Some(format!("/dev/{id}")),
            fs_type: "ext4".into(),
            icon_name: if locked {
                "drive-harddisk-encrypted".into()
            } else {
                "drive-removable-media".into()
            },
            group: crate::disks::DeviceGroup::Removable,
            is_system,
            is_mounted: mounted,
            is_encrypted: locked,
            can_eject: true,
            ejectable: false,
            can_power_off: true,
            has_active_siblings: false,
            protocol_tag: None,
            free_bytes: None,
            total_bytes: None,
            vfs_mount_id: None,
            remote_uri: None,
            is_saved_server: false,
            subtitle: None,
        }
    }

    fn menu_labels(sections: Vec<Vec<meridian_toolkit::MenuItem<Message>>>) -> Vec<String> {
        sections
            .into_iter()
            .flatten()
            .map(|item| item.label().to_owned())
            .collect()
    }

    fn special_for_device(dev: &DiskDevice) -> crate::desktop::specials::SpecialItem {
        crate::desktop::specials::SpecialItem {
            id: format!("drive:{}", dev.id),
            label: dev.name.clone(),
            icon_name: dev.icon_name.clone(),
            location: dev.mount_point.clone().map(Location::Path),
            dimmed: !dev.is_mounted,
            locked: dev.is_encrypted && !dev.is_mounted,
            removable: true,
            spinning: false,
            device_id: Some(dev.id.clone()),
        }
    }

    #[test]
    fn unlocked_luks_desktop_and_item_menus_offer_lock() {
        let dir = tempfile::tempdir().unwrap();
        let (driver, wid) = driven(dir.path(), &[]);
        let mounted = test_luks_device("dm_0", true, false, false);
        let unmounted = test_luks_device("dm_1", false, false, false);
        let locked = test_luks_device("sdb1", false, true, false);
        let all = vec![mounted.clone(), unmounted.clone(), locked.clone()];
        let mp = mounted.mount_point.clone().unwrap();

        driver.with(|app| {
            let win = app.win(wid).unwrap();
            let desk_m =
                dialogs::desktop_place_menu(wid, &special_for_device(&mounted), &all, false);
            let desk_u =
                dialogs::desktop_place_menu(wid, &special_for_device(&unmounted), &all, false);
            let desk_l =
                dialogs::desktop_place_menu(wid, &special_for_device(&locked), &all, false);
            assert!(menu_labels(desk_m).contains(&tr!("lock")));
            assert!(menu_labels(desk_u).contains(&tr!("lock")));
            assert!(!menu_labels(desk_l).contains(&tr!("lock")));
            assert!(
                menu_labels(dialogs::item_menu(win, &[mp], &all, false)).contains(&tr!("lock"))
            );
        });
    }

    #[test]
    fn unlocked_luks_sidebar_and_computer_menus_offer_lock_except_system_and_locked() {
        let dir = tempfile::tempdir().unwrap();
        let (driver, wid) = driven(dir.path(), &[]);
        let mounted = test_luks_device("dm_0", true, false, false);
        let unmounted = test_luks_device("dm_1", false, false, false);
        let locked = test_luks_device("sdb1", false, true, false);
        let system_root = test_luks_device("dm_root", true, false, true);
        let mp = Location::Path(mounted.mount_point.clone().unwrap());
        let root = Location::Path(PathBuf::from("/"));

        driver.with(|app| {
            let win = app.win(wid).unwrap();
            let sb = |loc, dev| {
                menu_labels(dialogs::sidebar_place_menu(
                    win,
                    "d",
                    loc,
                    Some(dev),
                    false,
                    false,
                    false,
                ))
            };
            assert!(sb(Some(&mp), &mounted).contains(&tr!("lock")));
            assert!(sb(None, &unmounted).contains(&tr!("lock")));
            assert!(!sb(None, &locked).contains(&tr!("lock")));
            assert!(!sb(Some(&root), &system_root).contains(&tr!("lock")));

            assert!(
                menu_labels(dialogs::computer_tile_menu(wid, &mounted, false))
                    .contains(&tr!("lock"))
            );
            assert!(
                menu_labels(dialogs::computer_tile_menu(wid, &unmounted, false))
                    .contains(&tr!("lock"))
            );
            assert!(
                !menu_labels(dialogs::computer_tile_menu(wid, &locked, false))
                    .contains(&tr!("lock"))
            );
            assert!(
                !menu_labels(dialogs::computer_tile_menu(wid, &system_root, false))
                    .contains(&tr!("lock"))
            );
        });
    }

    #[test]
    fn device_locked_shows_named_toast_and_busy_dialog_with_force_lock() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        let dev = test_luks_device("Vault", true, false, false);

        driver.send(Message::DeviceLocked(
            wid,
            Box::new(dev.clone()),
            false,
            Ok(()),
        ));
        assert!(driver.shows(&tr!("drive-locked", name = "Vault")));

        driver.send(Message::DeviceLocked(
            wid,
            Box::new(dev.clone()),
            false,
            Err(crate::disks::UnmountError::Busy {
                holders: vec!["bash".into()],
            }),
        ));
        assert!(driver.shows(&tr!("drive-is-in-use", name = "Vault")));
        assert!(driver.shows(&tr!("force-lock")));
        assert!(driver.with(|app| matches!(
            app.win(wid).unwrap().dialog,
            Some(WindowDialog::DeviceBusy {
                action: crate::ui::state::DeviceBusyAction::Lock,
                ref holders,
                ..
            }) if holders == &vec!["bash".to_owned()]
        )));

        driver.send(Message::DismissDialog(wid));
        driver.send(Message::DismissToast(wid));
        driver.send(Message::DeviceLocked(wid, Box::new(dev), true, Ok(())));
        assert!(driver.shows(&tr!("drive-locked", name = "Vault")));
    }

    #[test]
    fn desktop_window_renders_named_lock_toast_and_tracks_busy_spinner() {
        let dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let state_dir = state.path().to_path_buf();
        let locked_dev = test_luks_device("Vault", false, true, false);
        let obj_path = locked_dev.object_path.clone().unwrap();
        let dev_clone = locked_dev.clone();

        let (mut driver, wid) = driven_as(dir.path(), &[], move |app| {
            app.windows[0].kind = WindowKind::Desktop;
            app.devices = Rc::new(vec![dev_clone]);
            app.desktop = Some(desktop::Desktop::new(
                app.windows[0].id,
                vec![DesktopOutput {
                    name: "HEADLESS-1".to_owned(),
                    description: String::new(),
                    x: 0,
                    y: 0,
                    width: 1280,
                    height: 800,
                }],
                crate::desktop::displays::Displays::open(&state_dir.join("displays")),
                crate::desktop::positions::Positions::open(&state_dir.join("positions")),
            ));
            app.sync_desktop_specials();
        });

        driver.with(|app| {
            let special = app
                .desktop
                .as_ref()
                .unwrap()
                .specials
                .iter()
                .find(|item| item.label == "Vault")
                .expect("Vault desktop icon");
            assert!(!special.spinning);
        });

        // Locking emits a visibly rendered overlay toast on WindowKind::Desktop.
        let unlocked_dev = test_luks_device("Vault", true, false, false);
        driver.send(Message::DeviceLocked(
            wid,
            Box::new(unlocked_dev),
            false,
            Ok(()),
        ));
        assert!(driver.shows(&tr!("drive-locked", name = "Vault")));
        driver.with(|app| {
            let (_, toast, _) = dialogs::desktop_parts(
                &app.windows[0],
                None,
                &app.devices,
                app.trash_full,
                None,
                true,
            );
            assert!(toast.is_some());
            assert!(
                app.desktop
                    .as_ref()
                    .unwrap()
                    .toast_surface(toast.unwrap())
                    .is_some()
            );
        });

        // Verify desktop spinner flag is rendered when busy and cleared on completion.
        let state_dir2 = state.path().to_path_buf();
        let dev_clone2 = locked_dev.clone();
        let obj_clone = obj_path.clone();
        drop(driver);
        let (mut driver, wid) = driven_as(dir.path(), &[], move |app| {
            app.windows[0].kind = WindowKind::Desktop;
            app.devices = Rc::new(vec![dev_clone2]);
            app.desktop = Some(desktop::Desktop::new(
                app.windows[0].id,
                vec![DesktopOutput {
                    name: "HEADLESS-1".to_owned(),
                    description: String::new(),
                    x: 0,
                    y: 0,
                    width: 1280,
                    height: 800,
                }],
                crate::desktop::displays::Displays::open(&state_dir2.join("displays")),
                crate::desktop::positions::Positions::open(&state_dir2.join("positions")),
            ));
            app.set_device_busy(obj_clone, disks::DeviceOp::Mounting);
        });
        driver.with(|app| {
            let special = app
                .desktop
                .as_ref()
                .unwrap()
                .specials
                .iter()
                .find(|item| item.label == "Vault")
                .expect("Vault desktop icon");
            assert!(special.spinning);
        });

        driver.send(Message::DesktopDeviceMounted(
            wid,
            obj_path.clone(),
            false,
            Err("mount failed".into()),
        ));
        driver.with(|app| {
            assert!(!app.busy_devices.contains_key(&obj_path));
            let special = app
                .desktop
                .as_ref()
                .unwrap()
                .specials
                .iter()
                .find(|item| item.label == "Vault")
                .expect("Vault desktop icon");
            assert!(!special.spinning);
        });
        assert!(driver.shows("mount failed"));
    }

    #[test]
    fn sidebar_and_computer_busy_state_sets_and_clears_across_unlock_and_mount() {
        let dir = tempfile::tempdir().unwrap();
        let locked_dev = test_luks_device("Vault", false, true, false);
        let obj_path = locked_dev.object_path.clone().unwrap();
        let cleartext = "/org/freedesktop/UDisks2/block_devices/dm_0".to_owned();

        // Synchronous handler transitions without racing real system D-Bus responses.
        let root = dir.path().to_path_buf();
        let locked_sync = locked_dev.clone();
        let obj_sync = obj_path.clone();
        let cleartext_sync = cleartext.clone();
        let _sync_driver = meridian_toolkit::testing::Driver::new(move |sender| {
            let mut app = SpiralApp::for_test(sender, Location::Path(root));
            let wid = app.windows[0].id;
            app.devices = Rc::new(vec![locked_sync.clone()]);

            app.handle(Message::ActivateDevice(wid, Box::new(locked_sync.clone())));
            app.handle(Message::UnlockPassphrase(
                wid,
                meridian_toolkit::Secret::from("secret"),
            ));
            app.handle(Message::ConfirmUnlock(wid));
            assert_eq!(
                app.busy_devices.get(&obj_sync),
                Some(&disks::DeviceOp::Unlocking)
            );

            app.handle(Message::ActivateDevice(wid, Box::new(locked_sync)));
            assert!(
                app.win(wid).unwrap().dialog.is_none(),
                "clicking a busy locked drive must not reopen the unlock dialog"
            );

            // While unlock-and-mount is still running, UDisks2 may expose the cleartext volume
            // referencing the same encrypted backing path; it must keep busy/spinner state and
            // must not be pruned by DevicesRefreshed.
            let mut cleartext_unmounted = test_luks_device("Vault", false, false, false);
            cleartext_unmounted.object_path = Some(cleartext_sync.clone());
            cleartext_unmounted.encrypted_path = Some(obj_sync.clone());
            let gen_id = app.devices_generation;
            assert!(app.on_devices_refreshed(gen_id, vec![cleartext_unmounted.clone()]));
            assert_eq!(
                cleartext_unmounted.busy_op(&app.busy_devices),
                Some(disks::DeviceOp::Unlocking)
            );
            assert_eq!(
                app.busy_devices.get(&obj_sync),
                Some(&disks::DeviceOp::Unlocking)
            );

            app.handle(Message::DeviceMounted(
                wid,
                obj_sync.clone(),
                Err("mount refused".into()),
            ));
            assert!(!app.busy_devices.contains_key(&obj_sync));
            app
        });
        drop(_sync_driver);

        // Verify sidebar, Computer view, and error toast rendering in AppDriver.
        let (mut driver, wid) = driven(dir.path(), &[]);
        let gen_id = driver.with(|app| app.devices_generation);
        driver.send(Message::DevicesRefreshed(gen_id, vec![locked_dev]));
        driver.send(Message::Navigate(wid, 0, Location::Computer));
        assert!(driver.shows("Vault"));

        driver.send(Message::DeviceMounted(
            wid,
            obj_path.clone(),
            Err("incorrect passphrase".into()),
        ));
        driver.with(|app| assert!(!app.busy_devices.contains_key(&obj_path)));
        assert!(driver.shows("incorrect passphrase"));
    }

    #[test]
    fn sequential_toasts_get_distinct_keys_for_timer_reset() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);

        let d1 = test_luks_device("Vault A", true, false, false);
        let d2 = test_luks_device("Vault B", true, false, false);

        driver.send(Message::DeviceLocked(wid, Box::new(d1), false, Ok(())));
        let first = driver.with(|app| {
            let notice = app.win(wid).unwrap().toast.as_ref().expect("first toast");
            (notice.id, notice.message.clone())
        });

        driver.send(Message::DeviceLocked(
            wid,
            Box::new(d2.clone()),
            false,
            Ok(()),
        ));
        let second = driver.with(|app| {
            let notice = app.win(wid).unwrap().toast.as_ref().expect("second toast");
            (notice.id, notice.message.clone())
        });

        driver.send(Message::DeviceLocked(wid, Box::new(d2), false, Ok(())));
        let third = driver.with(|app| {
            let notice = app.win(wid).unwrap().toast.as_ref().expect("third toast");
            (notice.id, notice.message.clone())
        });

        let n1 = ToastNotice {
            id: first.0,
            message: first.1,
            action: None,
        };
        let n2 = ToastNotice {
            id: second.0,
            message: second.1,
            action: None,
        };
        let n3 = ToastNotice {
            id: third.0,
            message: third.1,
            action: None,
        };
        assert_ne!(dialogs::toast_key(&n1), dialogs::toast_key(&n2));
        assert_ne!(
            dialogs::toast_key(&n2),
            dialogs::toast_key(&n3),
            "even identical consecutive toasts must get a fresh key to reset the 5 s timer"
        );
    }

    #[test]
    fn devices_refreshed_prunes_unplugged_busy_device_and_deduplicates_unchanged_updates() {
        let dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let state_dir = state.path().to_path_buf();
        let root = dir.path().to_path_buf();
        let usb = test_luks_device("Vault", false, true, false);
        let obj = usb.object_path.clone().unwrap();

        let _driver = meridian_toolkit::testing::Driver::new(move |sender| {
            let mut app = SpiralApp::for_test(sender, Location::Path(root));
            app.desktop = Some(desktop::Desktop::new(
                app.windows[0].id,
                Vec::new(),
                crate::desktop::displays::Displays::open(&state_dir.join("displays")),
                crate::desktop::positions::Positions::open(&state_dir.join("positions")),
            ));
            let gen_id = app.devices_generation;
            assert!(App::update_changed(
                &mut app,
                Message::DevicesRefreshed(gen_id, vec![usb.clone()])
            ));
            let ptr_before = Rc::as_ptr(&app.devices);

            // Identical refresh preserves Rc::ptr_eq and returns false.
            assert!(!App::update_changed(
                &mut app,
                Message::DevicesRefreshed(gen_id, vec![usb.clone()])
            ));
            assert_eq!(Rc::as_ptr(&app.devices), ptr_before);

            // DevicesChanged and unchanged TrashFullRefreshed / DesktopPlaceFacts do not redraw.
            assert!(!App::update_changed(&mut app, Message::DevicesChanged));
            let next_gen = app.devices_generation;
            assert!(!App::update_changed(
                &mut app,
                Message::DevicesRefreshed(gen_id, Vec::new()),
                // Stale generation ignored without redraw.
            ));
            let trash_full = app.trash_full;
            assert!(!App::update_changed(
                &mut app,
                Message::TrashFullRefreshed(trash_full)
            ));
            assert!(!App::update_changed(
                &mut app,
                Message::DesktopPlaceFacts(HashMap::new())
            ));

            // Spinner toggle updates desktop specials in place without clearing existing facts.
            app.desktop
                .as_mut()
                .unwrap()
                .facts
                .insert("home".to_owned(), desktop::PlaceFacts::default());
            app.set_device_busy(obj.clone(), disks::DeviceOp::Unlocking);
            assert!(app.busy_devices.contains_key(&obj));
            assert!(
                app.desktop
                    .as_ref()
                    .unwrap()
                    .specials
                    .iter()
                    .any(|s| s.label == "Vault" && s.spinning)
            );
            assert!(app.desktop.as_ref().unwrap().facts.contains_key("home"));

            // Unplugging the drive prunes busy_devices immediately so a later replug is clean.
            assert!(App::update_changed(
                &mut app,
                Message::DevicesRefreshed(next_gen, Vec::new())
            ));
            assert!(!app.busy_devices.contains_key(&obj));

            // Replugging on the same object path starts without a stale spinner.
            assert!(App::update_changed(
                &mut app,
                Message::DevicesRefreshed(next_gen, vec![usb.clone()])
            ));
            assert!(usb.busy_op(&app.busy_devices).is_none());
            assert!(
                app.desktop
                    .as_ref()
                    .unwrap()
                    .specials
                    .iter()
                    .any(|s| s.label == "Vault" && !s.spinning)
            );
            app
        });
    }

    #[test]
    fn escape_dismisses_location_editing_and_selection_mode() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["alpha.txt"]);

        driver.send(Message::StartEditLocation(wid));
        driver.send(Message::LocationCompleted(
            wid,
            dir.path().to_string_lossy().into_owned(),
            "/sub".into(),
        ));
        driver.with(|app| {
            let pane = app.win(wid).unwrap().pane();
            assert!(pane.location_editing);
            assert!(pane.location_completion.is_some());
        });
        driver.send(Message::CancelEditLocation(wid));
        driver.with(|app| {
            let pane = app.win(wid).unwrap().pane();
            assert!(!pane.location_editing);
            assert!(pane.location_completion.is_none());
        });

        driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
        driver.send(Message::EnterSelectionMode(wid));
        driver.with(|app| assert!(app.win(wid).unwrap().pane().selection_mode));
        driver.send(Message::ExitSelectionMode(wid));
        driver.with(|app| {
            let pane = app.win(wid).unwrap().pane();
            assert!(!pane.selection_mode);
            assert!(pane.selection.is_empty());
        });
    }

    #[test]
    fn computer_page_ignores_search_and_virtual_pages_ignore_file_mutations() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["alpha.txt"]);

        driver.send(Message::Navigate(wid, 0, Location::Computer));
        driver.send(Message::ToggleSearch(wid));
        driver.send(Message::TypeToSearch(wid, "a".into()));
        driver.with(|app| assert!(!app.win(wid).unwrap().pane().search_open));

        driver.send(Message::Navigate(wid, 0, Location::Network));
        driver.send(Message::VfsDiscoveredRefreshed(vec![
            spiral_vfs_common::DiscoveredEntry {
                id: "nas-smb".into(),
                uri: "smb://nas.local/".into(),
                display_name: "NAS".into(),
                icon_name: "network-server".into(),
                protocol_tag: "SMB".into(),
                is_removable: false,
                bus_device: String::new(),
            },
        ]));
        driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
        driver.send(Message::OpenRename(wid));
        driver.send(Message::TrashSelected(wid));
        driver.send(Message::AskDeleteSelected(wid));
        driver.with(|app| assert!(app.win(wid).unwrap().dialog.is_none()));

        let trashed_path = dir.path().join("alpha.txt");
        let entry = crate::file_utils::inspect_path(&trashed_path, false).unwrap();
        let next = driver.with(|app| app.win(wid).unwrap().pane().load_gen) + 1;
        let sender = driver.sender();
        sender.send(Message::Navigate(wid, 0, Location::Trash));
        sender.send(Message::FolderLoaded {
            win: wid,
            tab: 0,
            pane: 0,
            generation: next,
            entries: vec![entry],
            error: None,
            finished: true,
        });
        driver.settle();
        driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
        driver.send(Message::OpenRename(wid));
        driver.with(|app| assert!(app.win(wid).unwrap().dialog.is_none()));
        driver.send(Message::TrashSelected(wid));
        driver.with(|app| {
            assert!(matches!(
                app.win(wid).unwrap().dialog,
                Some(WindowDialog::ConfirmDelete { ref paths })
                    if paths == std::slice::from_ref(&trashed_path)
            ));
        });
    }

    #[test]
    fn searching_empty_state_shows_spinner_until_finished() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["alpha.txt"]);

        driver.send(Message::ToggleSearch(wid));
        driver.send(Message::SearchInput(wid, "zzz-no-match".into()));
        let generation = driver.with(|app| app.win(wid).unwrap().pane().search_gen);
        driver.send(Message::SearchLoaded {
            win: wid,
            tab: 0,
            pane: 0,
            generation,
            entries: Vec::new(),
            finished: false,
        });
        assert!(!driver.shows(&tr!("no-results-found")));

        driver.send(Message::SearchLoaded {
            win: wid,
            tab: 0,
            pane: 0,
            generation,
            entries: Vec::new(),
            finished: true,
        });
        assert!(driver.shows(&tr!("no-results-found")));
    }

    #[test]
    fn about_and_shortcuts_describe_summary_and_preferences() {
        let about = SpiralApp::about();
        assert_eq!(about.name, tr!("files"));
        assert!(about.developer.is_empty());
        assert_eq!(about.comments, tr!("about-summary"));
        let sections = SpiralApp::shortcut_sections();
        let has_prefs = sections.iter().any(|section| {
            section.shortcuts.iter().any(|(label, keys)| {
                label == &tr!("preferences") && keys.iter().any(|k| k == "<Control>comma")
            })
        });
        let has_selection_mode = sections.iter().any(|section| {
            section.shortcuts.iter().any(|(label, keys)| {
                label == &tr!("selection-mode") && keys.iter().any(|k| k == "<Control><Shift>s")
            })
        });
        assert!(has_prefs);
        assert!(has_selection_mode);
    }

    #[test]
    fn preferences_search_filters_rows_across_pages() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        driver.send(Message::OpenPreferences(wid));
        driver.send(Message::SetPreferencesSearch(wid, "every display".into()));
        driver.with(|app| {
            assert!(matches!(
                app.win(wid).unwrap().dialog,
                Some(WindowDialog::Preferences { ref query, .. }) if query == "every display"
            ));
        });
        assert!(driver.shows(&tr!("show-on-every-display")));
        assert!(!driver.shows(&tr!("file-sizes")));
    }

    #[test]
    fn preferences_places_sidebar_on_its_own_tab_and_keeps_desktop_page_aligned() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        driver.send(Message::OpenPreferences(wid));
        assert!(driver.shows(&tr!("file-sizes")));
        assert!(!driver.shows(&tr!("show-file-system")));

        driver.press(&tr!("sidebar"));
        assert!(driver.shows(&tr!("show-file-system")));
        assert!(driver.shows(&tr!("colour-tags")));

        driver.send(Message::OpenPreferencesAt(wid, 3));
        assert!(driver.shows(&tr!("show-on-every-display")));
    }

    #[test]
    fn streaming_folder_batches_re_scroll_revealed_target_to_sorted_index() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        for i in 0..80 {
            fs::write(sub.join(format!("item_{i:03}.txt")), "x").unwrap();
        }
        let target = sub.join("item_075.txt");
        let early: Vec<_> = (70..80)
            .map(|i| {
                file_utils::inspect_path(&sub.join(format!("item_{i:03}.txt")), false).unwrap()
            })
            .collect();
        let rest: Vec<_> = (0..70)
            .map(|i| {
                file_utils::inspect_path(&sub.join(format!("item_{i:03}.txt")), false).unwrap()
            })
            .collect();

        let generation = 999_u64;
        let sub_loc = Location::Path(sub.clone());
        let mut driver = meridian_toolkit::testing::AppDriver::new(|sender| {
            let mut app = SpiralApp::headless(sender, sub_loc.clone());
            let pane = app.windows[0].pane_mut();
            pane.view_mode = ViewMode::List;
            pane.load_cancel.cancel();
            pane.load_gen = generation;
            pane.loading = true;
            pane.listed = false;
            pane.show_once_read(vec![target.clone()]);
            app
        });
        let wid = driver.with(|app| app.windows[0].id);

        driver.send(Message::FolderLoaded {
            win: wid,
            tab: 0,
            pane: 0,
            generation,
            entries: early,
            error: None,
            finished: false,
        });
        assert!(driver.with(|app| app.windows[0].pane().reveal));
        assert!(driver.shows("item_075.txt"));

        driver.send(Message::FolderLoaded {
            win: wid,
            tab: 0,
            pane: 0,
            generation,
            entries: rest,
            error: None,
            finished: true,
        });
        assert!(driver.with(|app| {
            let pane = app.windows[0].pane();
            !pane.reveal
                && pane.selected_paths() == [target.clone()]
                && pane.cursor.as_ref() == Some(&target)
        }));
        assert!(
            driver.shows("item_075.txt"),
            "later batch pushing target down must re-scroll target into sight"
        );
    }

    #[test]
    fn file_manager1_show_items_reveals_hidden_file() {
        let dir = tempfile::tempdir().unwrap();
        let hidden = dir.path().join(".secret.txt");
        fs::write(&hidden, "shh").unwrap();
        fs::write(dir.path().join("visible.txt"), "hi").unwrap();

        let (mut driver, _wid) = driven(dir.path(), &[]);
        driver.send(Message::FileManager1(FileManager1Request::Items(vec![
            hidden.clone(),
        ])));
        driver.run_until("new window loaded hidden item", |d| {
            d.with(|app| {
                app.windows.len() == 2 && {
                    let pane = app.windows[1].pane();
                    pane.listed && !pane.loading
                }
            })
        });
        assert!(driver.with(|app| {
            let pane = app.windows[1].pane();
            pane.show_hidden && pane.selected_paths() == [hidden.clone()]
        }));

        // ShowFolders given a file path opens its parent folder and selects the file.
        let visible = dir.path().join("visible.txt");
        driver.send(Message::FileManager1(FileManager1Request::Folders(vec![
            Location::Path(visible.clone()),
        ])));
        driver.run_until("third window loaded parent of file target", |d| {
            d.with(|app| {
                app.windows.len() == 3 && {
                    let pane = app.windows[2].pane();
                    pane.listed && !pane.loading
                }
            })
        });
        assert!(driver.with(|app| {
            let pane = app.windows[2].pane();
            pane.location == Location::Path(dir.path().to_path_buf())
                && pane.selected_paths() == [visible.clone()]
                && pane.cursor.as_ref() == Some(&visible)
        }));
    }

    #[test]
    fn file_manager1_show_item_properties_opens_multi_properties_for_multiple_paths() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        fs::write(&a, "aa").unwrap();
        fs::write(&b, "bb").unwrap();

        let (mut driver, _wid) = driven(dir.path(), &[]);
        driver.send(Message::FileManager1(FileManager1Request::ItemProperties(
            vec![a.clone(), b.clone()],
        )));
        driver.run_until("multi-properties dialog opened", |d| {
            d.with(|app| {
                matches!(
                    app.windows[0].dialog,
                    Some(WindowDialog::MultiProperties { .. })
                )
            })
        });
        assert_eq!(
            driver.with(|app| match &app.windows[0].dialog {
                Some(WindowDialog::MultiProperties { entries, .. }) =>
                    entries.iter().map(|e| e.path.clone()).collect::<Vec<_>>(),
                _ => Vec::new(),
            }),
            vec![a, b]
        );
    }

    #[test]
    fn file_manager1_properties_handles_single_and_missing_paths() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("only.txt");
        fs::write(&file, "hi").unwrap();

        let (mut driver, _wid) = driven(dir.path(), &[]);
        driver.send(Message::FileManager1(FileManager1Request::ItemProperties(
            vec![dir.path().join("does-not-exist.txt")],
        )));
        driver.settle();
        assert!(driver.with(|app| app.windows[0].dialog.is_none()));

        driver.send(Message::FileManager1(FileManager1Request::ItemProperties(
            vec![file.clone()],
        )));
        driver.run_until("single properties dialog opened", |d| {
            d.with(|app| {
                matches!(
                    &app.windows[0].dialog,
                    Some(WindowDialog::Properties { entry, .. }) if entry.path == file
                )
            })
        });
    }

    #[test]
    fn folder_chooser_loads_asynchronously_and_ignores_stale_results() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("doc.txt");
        let sub_a = dir.path().join("sub_a");
        let sub_b = dir.path().join("sub_b");
        let nested_a = sub_a.join("nested_a");
        let nested_b = sub_b.join("nested_b");
        fs::write(&file, "hi").unwrap();
        fs::create_dir_all(&nested_a).unwrap();
        fs::create_dir_all(&nested_b).unwrap();

        let (mut driver, wid) = driven(dir.path(), &[]);
        driver.send(Message::ItemClick(wid, 0, 2, Modifiers::default()));
        driver.send(Message::OpenFolderChooser(wid, Choosing::CopyTo));
        driver.run_until("folder chooser root loaded", |d| {
            d.with(|app| {
                matches!(
                    &app.windows[0].dialog,
                    Some(WindowDialog::FolderChooser { loading: false, entries, .. })
                        if entries.iter().any(|e| e.path == sub_a)
                            && entries.iter().any(|e| e.path == sub_b)
                )
            })
        });

        driver.send(Message::FolderChooserOpen(wid, sub_a.clone()));
        let stale_gen = driver.with(|app| match &app.windows[0].dialog {
            Some(WindowDialog::FolderChooser { generation, .. }) => *generation,
            _ => panic!("expected folder chooser"),
        });
        driver.send(Message::FolderChooserOpen(wid, sub_b.clone()));
        driver.run_until("folder chooser sub_b loaded", |d| {
            d.with(|app| {
                matches!(
                    &app.windows[0].dialog,
                    Some(WindowDialog::FolderChooser {
                        current,
                        loading: false,
                        entries,
                        ..
                    }) if *current == sub_b && entries.iter().any(|e| e.path == nested_b)
                )
            })
        });

        // A late result from the earlier generation must not overwrite sub_b.
        let stale_entry = file_utils::inspect_path(&nested_a, false).unwrap();
        driver.send(Message::FolderChooserLoaded {
            win: wid,
            generation: stale_gen,
            dir: sub_b.clone(),
            entries: vec![stale_entry],
        });
        assert!(driver.with(|app| {
            matches!(
                &app.windows[0].dialog,
                Some(WindowDialog::FolderChooser { entries, .. })
                    if entries.iter().any(|e| e.path == nested_b)
                        && !entries.iter().any(|e| e.path == nested_a)
            )
        }));
    }

    #[test]
    fn second_launch_arguments_open_another_window() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid1) = driven(dir.path(), &[]);

        driver.send(Message::OpenArguments(Vec::new()));
        assert_eq!(
            driver.with(|app| app.windows.len()),
            2,
            "bare relaunch must open a second window"
        );

        driver.send(Message::OpenArguments(vec!["--new-window".into()]));
        assert_eq!(
            driver.with(|app| app.windows.len()),
            3,
            "--new-window must open another window"
        );
        let wid3 = driver.with(|app| app.windows[2].id);
        assert_ne!(wid1, wid3);
    }

    #[test]
    fn closing_last_tab_persists_window_geometry_and_clears_drags() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        crate::prefs::change_window(|wp| {
            wp.width = 900;
            wp.height = 600;
            wp.maximized = false;
        });
        driver.send(Message::WindowChanged {
            win: wid,
            width: 1180.0,
            height: 760.0,
            maximized: false,
            active: true,
        });
        driver.send(Message::DragSidebarItem(
            wid,
            SidebarSection::Bookmarks,
            "bm".into(),
            0,
            DragPhase::Began,
        ));
        driver.send(Message::CloseTab(wid, 0));

        let wp = crate::prefs::window();
        assert_eq!((wp.width, wp.height), (1180, 760));
        assert!(driver.with(|app| app.sidebar_drag.is_none()));
    }

    #[test]
    fn starring_in_one_window_reloads_favorites_in_another_and_keeps_its_menu() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        fs::write(&file, "hi").unwrap();
        crate::starred::set_starred(&file, false);

        let (mut driver, wid1) = driven(dir.path(), &[]);
        driver.send(Message::NewWindow(Some(Location::Favorites)));
        let wid2 = driver.with(|app| app.windows[1].id);
        driver.run_until("second window loaded favorites", |d| {
            d.with(|app| !app.win(wid2).unwrap().pane().loading)
        });
        driver.send(Message::OpenSidebarEmptyMenu(wid2, (20.0, 20.0)));
        assert!(driver.with(|app| app.win(wid2).unwrap().context_menu.is_some()));

        driver.send(Message::ToggleStar(wid1, file.clone()));
        let menu_kept = driver.with(|app| app.win(wid2).unwrap().context_menu.is_some());
        if menu_kept {
            driver.run_until("favorites window reloaded with starred file", |d| {
                d.with(|app| {
                    let pane = app.win(wid2).unwrap().pane();
                    !pane.loading && pane.entries.iter().any(|e| e.path == file)
                })
            });
        }
        crate::starred::set_starred(&file, false);
        assert!(
            menu_kept,
            "starring in window 1 must not close window 2's context menu"
        );
    }

    #[test]
    fn desktop_entry_defines_new_window_action() {
        let entry = fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/data/org.hexmoss.Spiral.desktop"
        ))
        .expect("read spiral desktop entry");
        assert!(
            entry.contains("Actions=new-window;"),
            "desktop entry should declare new-window action"
        );
        assert!(
            entry.contains("[Desktop Action new-window]")
                && entry.contains("Exec=spiral --new-window"),
            "desktop entry should define [Desktop Action new-window]"
        );
    }

    #[test]
    fn open_targets_respects_tabs_new_window_select_and_quit_modes() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        let file_a = a.join("one.txt");
        let file_b = b.join("two.txt");
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();
        fs::write(&file_a, "1").unwrap();
        fs::write(&file_b, "2").unwrap();

        let (mut driver, _wid1) = driven(dir.path(), &[]);

        // Multiple folders without flags open as tabs in one new window.
        driver.send(Message::OpenArguments(vec![
            a.display().to_string(),
            b.display().to_string(),
        ]));
        driver.send(Message::OpenTargets(vec![
            OpenTarget::Path(a.clone()),
            OpenTarget::Path(b.clone()),
        ]));
        assert_eq!(driver.with(|app| app.windows.len()), 2);
        assert_eq!(driver.with(|app| app.windows[1].tabs.len()), 2);

        // --new-window opens each target in its own window.
        driver.send(Message::OpenArguments(vec![
            "--new-window".into(),
            a.display().to_string(),
            b.display().to_string(),
        ]));
        driver.send(Message::OpenTargets(vec![
            OpenTarget::Path(a.clone()),
            OpenTarget::Path(b.clone()),
        ]));
        assert_eq!(driver.with(|app| app.windows.len()), 4);

        // --select groups files by parent folder and opens one window per parent.
        driver.send(Message::OpenArguments(vec![
            "--select".into(),
            file_a.display().to_string(),
            file_b.display().to_string(),
        ]));
        driver.send(Message::OpenTargets(vec![
            OpenTarget::Path(file_a.clone()),
            OpenTarget::Path(file_b.clone()),
        ]));
        assert_eq!(driver.with(|app| app.windows.len()), 6);

        // --quit with a trailing path skips the following OpenTargets batch.
        driver.send(Message::OpenArguments(vec![
            "--quit".into(),
            a.display().to_string(),
        ]));
        driver.send(Message::OpenTargets(vec![OpenTarget::Path(a)]));
        assert_eq!(driver.with(|app| app.windows.len()), 0);
    }

    #[test]
    fn windows_emits_active_or_newest_window_first_and_scopes_widget_keys() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("alpha.txt");
        fs::write(&file, "a").unwrap();

        let (mut driver, wid1) = driven(dir.path(), &[]);
        driver.send(Message::NewWindow(Some(Location::Path(
            dir.path().to_path_buf(),
        ))));
        let wid2 = driver.with(|app| app.windows[1].id);
        assert_eq!(driver.with(|app| app.active_window), Some(wid2));

        // Newest window is emitted first so Program::present activates it.
        assert_eq!(driver.with(|app| app.preferred_window()), Some(wid2));

        // Focusing window 1 switches preferred_window back to window 1.
        driver.send(Message::WindowChanged {
            win: wid1,
            width: 900.0,
            height: 600.0,
            maximized: false,
            active: true,
        });
        assert_eq!(driver.with(|app| app.preferred_window()), Some(wid1));

        // Per-window and per-pane focus keys are distinct across windows and split panes.
        assert_ne!(toolbar::search_bar_key(wid1), toolbar::search_bar_key(wid2));
        assert_ne!(
            toolbar::location_bar_key(wid1),
            toolbar::location_bar_key(wid2)
        );
        assert_ne!(
            views::list_row_key(wid1, 0, &file),
            views::list_row_key(wid2, 0, &file)
        );
        assert_ne!(
            views::list_row_key(wid1, 0, &file),
            views::list_row_key(wid1, 1, &file)
        );
    }

    #[test]
    fn job_question_with_no_windows_opens_fresh_window() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        driver.send(Message::CloseWindow(wid));
        assert!(driver.with(|app| app.windows.is_empty()));

        let (reply_tx, _reply_rx) = std::sync::mpsc::channel();
        driver.send(Message::JobEventReceived(Arc::new(Mutex::new(Some(
            crate::ops::JobEvent::Asked(crate::ops::Asked {
                id: JobId(99),
                question: crate::ops::Question::IntoItself {
                    is_move: false,
                    reply: reply_tx,
                },
            }),
        )))));
        assert_eq!(
            driver.with(|app| app.windows.len()),
            1,
            "a job question with no open windows must open a fresh window"
        );
        assert!(driver.with(|app| app.asking_window().is_some()));
    }

    #[test]
    fn closing_last_window_persists_running_jobs_and_quits_when_idle() {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("src");
        let dst_dir = dir.path().join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        let src = src_dir.join("file.txt");
        fs::write(&src, "source").unwrap();
        fs::write(dst_dir.join("file.txt"), "existing").unwrap();

        let (mut driver, wid) = driven(dir.path(), &[]);
        // Closing last window with no active jobs requests exit immediately.
        driver.send(Message::CloseWindow(wid));
        assert!(driver.with(|app| app.quit_requested));

        // Open a fresh window and start a copy that pauses on destination conflict.
        driver.send(Message::OpenArguments(Vec::new()));
        let wid = driver.with(|app| app.windows[0].id);
        driver.send(Message::DropAs(wid, dst_dir, vec![src], DropChoice::Copy));
        assert_eq!(driver.with(|app| app.jobs.running()), 1);
        let job_id = driver.with(|app| app.jobs.jobs()[0].id);

        // Closing the last window while the job runs must keep Spiral alive and post notice.
        driver.send(Message::CloseWindow(wid));
        assert!(driver.with(|app| app.windows.is_empty()));
        assert!(driver.with(|app| !app.quit_requested));
        assert_eq!(driver.with(|app| app.running_notice_count), Some(1));

        // Reopening withdraws the running notice and opens a normal main window
        // (progress is visible at the foot of the sidebar without a modal sheet).
        driver.send(Message::OpenArguments(Vec::new()));
        assert_eq!(driver.with(|app| app.windows.len()), 1);
        assert_eq!(driver.with(|app| app.running_notice_count), None);
        assert!(driver.with(|app| app.windows[0].dialog.is_none()));

        // Close again and verify ShowOperations reopens a normal window without a modal dialog.
        let wid2 = driver.with(|app| app.windows[0].id);
        driver.send(Message::CloseWindow(wid2));
        assert_eq!(driver.with(|app| app.running_notice_count), Some(1));
        driver.send(Message::ShowOperations);
        assert_eq!(driver.with(|app| app.windows.len()), 1);
        assert!(driver.with(|app| app.windows[0].dialog.is_none()));

        // Close again, finish the job in the background, and verify Spiral requests exit.
        let wid3 = driver.with(|app| app.windows[0].id);
        driver.send(Message::CloseWindow(wid3));
        assert_eq!(driver.with(|app| app.running_notice_count), Some(1));
        driver.send(Message::JobEventReceived(Arc::new(Mutex::new(Some(
            crate::ops::JobEvent::Finished {
                snapshot: crate::ops::JobSnapshot {
                    id: job_id,
                    description: "Copying".into(),
                    detail: String::new(),
                    fraction: 1.0,
                    status: crate::ops::JobStatus::Done,
                    pausable: true,
                },
                failure: None,
                outcome: crate::ops::Outcome::default(),
            },
        )))));
        assert_eq!(driver.with(|app| app.running_notice_count), None);
        assert!(driver.with(|app| app.quit_requested));
    }

    #[test]
    fn quit_waits_for_cancelled_jobs_before_exiting() {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("src");
        let dst_dir = dir.path().join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        let src = src_dir.join("file.txt");
        fs::write(&src, "source").unwrap();
        fs::write(dst_dir.join("file.txt"), "existing").unwrap();

        let (mut driver, wid) = driven(dir.path(), &[]);
        driver.send(Message::DropAs(wid, dst_dir, vec![src], DropChoice::Copy));
        let job_id = driver.with(|app| app.jobs.jobs()[0].id);

        driver.send(Message::Quit);
        assert!(driver.with(|app| app.quitting));
        assert!(driver.with(|app| app.windows.is_empty()));
        assert!(driver.with(|app| !app.quit_requested));

        driver.send(Message::JobEventReceived(Arc::new(Mutex::new(Some(
            crate::ops::JobEvent::Finished {
                snapshot: crate::ops::JobSnapshot {
                    id: job_id,
                    description: "Copying".into(),
                    detail: String::new(),
                    fraction: 0.0,
                    status: crate::ops::JobStatus::Cancelled,
                    pausable: true,
                },
                failure: None,
                outcome: crate::ops::Outcome::default(),
            },
        )))));
        assert!(driver.with(|app| app.quit_requested));
    }

    #[test]
    fn dock_transfers_suppress_running_notice_and_handle_open_and_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("src");
        let dst_dir = dir.path().join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        let src = src_dir.join("file.txt");
        fs::write(&src, "source").unwrap();
        fs::write(dst_dir.join("file.txt"), "existing").unwrap();

        let (mut driver, wid) = driven(dir.path(), &[]);
        driver.send(Message::DropAs(wid, dst_dir, vec![src], DropChoice::Copy));
        let job_id = driver.with(|app| app.jobs.jobs()[0].id);

        // When the dock applet displays transfers, closing the last window skips the running notice.
        driver.send(Message::TransferEvent(
            crate::dbus::transfers::TransferEvent::Shown(true),
        ));
        driver.send(Message::CloseWindow(wid));
        assert!(driver.with(|app| app.windows.is_empty()));
        assert_eq!(driver.with(|app| app.running_notice_count), None);

        // Removing the dock applet mid-transfer falls back to the running notification.
        driver.send(Message::TransferEvent(
            crate::dbus::transfers::TransferEvent::Shown(false),
        ));
        assert_eq!(driver.with(|app| app.running_notice_count), Some(1));

        // Open signal from the dock reopens a normal main window without a modal dialog.
        driver.send(Message::TransferEvent(
            crate::dbus::transfers::TransferEvent::Open(None),
        ));
        assert_eq!(driver.with(|app| app.windows.len()), 1);
        assert!(driver.with(|app| app.windows[0].dialog.is_none()));
        assert_eq!(driver.with(|app| app.running_notice_count), None);

        // Cancel signal cancels the matching job cleanly.
        assert!(!driver.with(|app| app.jobs.is_cancelled(job_id)));
        driver.send(Message::TransferEvent(
            crate::dbus::transfers::TransferEvent::Cancel(job_id),
        ));
        assert!(driver.with(|app| app.jobs.is_cancelled(job_id)));
    }

    #[test]
    fn headless_quit_waits_for_transfers_flush_before_exiting() {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("src");
        let dst_dir = dir.path().join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        let src = src_dir.join("file.txt");
        fs::write(&src, "source").unwrap();
        fs::write(dst_dir.join("file.txt"), "existing").unwrap();

        let (client, test_rx) = transfers::TransfersClient::for_test(true, APP_ID);
        let (mut driver, wid) = driven_as(dir.path(), &[], move |app| {
            app.transfers = Some(client);
        });
        driver.send(Message::DropAs(wid, dst_dir, vec![src], DropChoice::Copy));
        let job_id = driver.with(|app| app.jobs.jobs()[0].id);
        driver.send(Message::CloseWindow(wid));
        assert!(driver.with(|app| app.windows.is_empty()));

        driver.send(Message::JobEventReceived(Arc::new(Mutex::new(Some(
            crate::ops::JobEvent::Finished {
                snapshot: crate::ops::JobSnapshot {
                    id: job_id,
                    description: "Copying".into(),
                    detail: String::new(),
                    fraction: 1.0,
                    status: crate::ops::JobStatus::Done,
                    pausable: true,
                },
                failure: None,
                outcome: crate::ops::Outcome::default(),
            },
        )))));
        assert!(
            driver.with(|app| !app.quit_requested),
            "headless quit must wait for pending transfers D-Bus flush before exiting"
        );
        let seen = test_rx.drain_kinds();
        assert_eq!(seen, vec!["report", "report", "clear", "flush"]);
        driver.run_until("headless quit completes after transfers flush ack", |d| {
            d.with(|app| app.quit_requested)
        });
    }

    #[test]
    fn transfers_disconnect_resets_transfers_shown_and_restores_running_notice() {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("src");
        let dst_dir = dir.path().join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        let src = src_dir.join("file.txt");
        fs::write(&src, "source").unwrap();
        fs::write(dst_dir.join("file.txt"), "existing").unwrap();

        let (event_tx, event_rx) = async_channel::unbounded();
        let (mut driver, wid) = driven_as(dir.path(), &[], move |app| {
            app._transfers_rx_task = Some(spawn_transfers_rx_task(event_rx, app.sender.clone()));
        });
        driver.send(Message::DropAs(wid, dst_dir, vec![src], DropChoice::Copy));
        event_tx
            .try_send(transfers::TransferEvent::Shown(true))
            .unwrap();
        driver.run_until("transfers_shown becomes true", |d| {
            d.with(|app| app.transfers_shown)
        });
        driver.send(Message::CloseWindow(wid));
        assert!(driver.with(|app| app.windows.is_empty()));
        assert_eq!(driver.with(|app| app.running_notice_count), None);

        // Dropping the event sender simulates the D-Bus client exiting on bus disconnect.
        drop(event_tx);
        driver.run_until(
            "disconnect clears transfers_shown and restores running notice",
            |d| d.with(|app| !app.transfers_shown && app.running_notice_count == Some(1)),
        );
    }

    #[test]
    fn desktop_on_noop_and_moved_drag_skip_update_changed_redraws() {
        let dir = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let state_dir = state.path().to_path_buf();
        let root = dir.path().to_path_buf();
        let _driver = meridian_toolkit::testing::Driver::new(move |sender| {
            let mut app = SpiralApp::for_test(sender, Location::Path(root));
            let wid = app.windows[0].id;
            app.desktop = Some(desktop::Desktop::new(
                wid,
                Vec::new(),
                crate::desktop::displays::Displays::open(&state_dir.join("displays")),
                crate::desktop::positions::Positions::open(&state_dir.join("positions")),
            ));
            let moved = DragStep {
                phase: meridian_toolkit::DragPhase::Moved,
                dx: 4.0,
                dy: 2.0,
                x: 40.0,
                y: 20.0,
                keys: Modifiers::default(),
            };
            assert!(!Component::update_changed(
                &mut app,
                Message::DesktopOn("HEADLESS-1".into(), Box::new(Message::Noop))
            ));
            assert!(!Component::update_changed(
                &mut app,
                Message::DesktopOn(
                    "HEADLESS-1".into(),
                    Box::new(Message::DesktopPlaceDrag(wid, "home".into(), moved)),
                )
            ));
            assert!(!Component::update_changed(
                &mut app,
                Message::DesktopPlaceDrag(wid, "home".into(), moved)
            ));
            // Initial shade commit returns true; subsequent unchanged hysteresis values return false.
            assert!(Component::update_changed(
                &mut app,
                Message::DesktopBehind("HEADLESS-1".into(), 0.8)
            ));
            assert!(!Component::update_changed(
                &mut app,
                Message::DesktopBehind("HEADLESS-1".into(), 0.7)
            ));
            assert!(!Component::update_changed(
                &mut app,
                Message::DesktopBehind("HEADLESS-1".into(), 0.5)
            ));
            assert!(Component::update_changed(
                &mut app,
                Message::DesktopBehind("HEADLESS-1".into(), 0.2)
            ));
            app
        });
    }

    #[test]
    fn redraw_message_requests_ui_update_while_noop_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let _driver = meridian_toolkit::testing::Driver::new(move |sender| {
            let mut app = SpiralApp::for_test(sender, Location::Path(root));
            assert!(!App::update_changed(&mut app, Message::Noop));
            assert!(App::update_changed(&mut app, Message::Redraw));
            app
        });
    }

    #[test]
    fn close_window_clears_active_drag_marks_for_closed_source_window() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid1) = driven(dir.path(), &["alpha.txt"]);
        driver.send(Message::NewWindow(Some(Location::Path(
            dir.path().to_path_buf(),
        ))));
        let wid2 = driver.with(|app| app.windows[1].id);
        let uri = views::drag_uris_for(
            driver
                .with(|app| app.windows[0].pane().visible_entries().to_vec())
                .as_slice(),
            &meridian_toolkit::Selection::default(),
            0,
        );
        driver.send(Message::DragBegan(wid1, (10.0, 10.0), Rc::from(uri)));
        assert!(!driver.with(|app| app.dragging.is_empty()));

        // Closing an unrelated window preserves active drag marks.
        driver.send(Message::CloseWindow(wid2));
        assert!(!driver.with(|app| app.dragging.is_empty()));

        // Closing the window that started the drag clears dimmed source URIs.
        driver.send(Message::CloseWindow(wid1));
        assert!(driver.with(|app| app.dragging.is_empty()));
    }

    #[test]
    fn open_properties_for_path_loads_asynchronously() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("docs");
        fs::create_dir(&folder).unwrap();
        let (mut driver, wid) = driven(dir.path(), &[]);
        driver.send(Message::OpenPropertiesForPath(wid, folder.clone()));
        driver.run_until("properties loaded off-thread", |d| {
            d.with(|app| {
                matches!(
                    &app.windows[0].dialog,
                    Some(WindowDialog::Properties { entry, .. }) if entry.path == folder
                )
            })
        });
    }

    #[test]
    fn transfer_events_pause_and_resume_keep_paused_job_alive_when_window_closes() {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("src");
        let dst_dir = dir.path().join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        let src = src_dir.join("file.txt");
        fs::write(&src, "source").unwrap();
        fs::write(dst_dir.join("file.txt"), "existing").unwrap();

        let (client, test_rx) = transfers::TransfersClient::for_test(true, APP_ID);
        let (mut driver, wid) = driven_as(dir.path(), &[], move |app| {
            app.transfers = Some(client);
        });
        driver.send(Message::DropAs(wid, dst_dir, vec![src], DropChoice::Copy));
        let job_id = driver.with(|app| app.jobs.jobs()[0].id);
        let _ = test_rx.drain_kinds();

        driver.send(Message::TransferEvent(
            crate::dbus::transfers::TransferEvent::Pause(job_id),
        ));
        assert!(driver.with(|app| app.jobs.is_paused(job_id)));
        assert_eq!(
            driver.with(|app| app.jobs.snapshot(job_id).unwrap().status),
            crate::ops::JobStatus::Paused
        );
        assert_eq!(test_rx.drain_kinds(), vec!["report"]);

        // Closing the last window while paused must keep Spiral alive.
        driver.send(Message::CloseWindow(wid));
        assert!(driver.with(|app| app.windows.is_empty()));
        assert!(driver.with(|app| !app.quit_requested));
        assert_eq!(driver.with(|app| app.jobs.running()), 1);

        driver.send(Message::TransferEvent(
            crate::dbus::transfers::TransferEvent::Resume(job_id),
        ));
        assert!(driver.with(|app| !app.jobs.is_paused(job_id)));
        assert_eq!(
            driver.with(|app| app.jobs.snapshot(job_id).unwrap().status),
            crate::ops::JobStatus::Running
        );
        assert_eq!(test_rx.drain_kinds(), vec!["report"]);
    }

    fn test_usb_device(mount_dir: PathBuf) -> DiskDevice {
        DiskDevice {
            id: "uuid:usb-copy".into(),
            object_path: Some("/org/freedesktop/UDisks2/block_devices/sdb1".into()),
            drive_path: Some("/org/freedesktop/UDisks2/drives/usb".into()),
            encrypted_path: None,
            name: "Thumb Drive".into(),
            mount_point: Some(mount_dir),
            device_path: Some("/dev/sdb1".into()),
            fs_type: "vfat".into(),
            icon_name: "drive-removable-media".into(),
            group: crate::disks::DeviceGroup::Removable,
            is_system: false,
            is_mounted: true,
            is_encrypted: false,
            can_eject: true,
            ejectable: false,
            can_power_off: true,
            has_active_siblings: false,
            protocol_tag: None,
            free_bytes: None,
            total_bytes: None,
            vfs_mount_id: None,
            remote_uri: None,
            is_saved_server: false,
            subtitle: None,
        }
    }

    fn driven_window_as(
        dir: &Path,
        setup: impl FnOnce(&mut SpiralApp) + 'static,
    ) -> (meridian_toolkit::testing::AppDriver<SpiralApp>, WindowId) {
        let root = dir.to_path_buf();
        let mut driver = meridian_toolkit::testing::AppDriver::new(move |sender| {
            let mut app = SpiralApp::for_test(sender, Location::Path(root));
            setup(&mut app);
            app
        });
        let wid = driver.with(|app| app.windows[0].id);
        let generation = driver.with(|app| app.windows[0].pane().load_gen);
        driver.send(Message::FolderLoaded {
            win: wid,
            tab: 0,
            pane: 0,
            generation,
            entries: Vec::new(),
            error: None,
            finished: true,
        });
        (driver, wid)
    }

    fn setup_active_usb_transfer() -> (
        tempfile::TempDir,
        meridian_toolkit::testing::AppDriver<SpiralApp>,
        WindowId,
        DiskDevice,
        JobId,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("src");
        let mount_dir = dir.path().join("usb");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&mount_dir).unwrap();
        let src = src_dir.join("video.mkv");
        fs::write(&src, "payload").unwrap();
        fs::write(mount_dir.join("video.mkv"), "existing").unwrap();

        let dev = test_usb_device(mount_dir.clone());
        let initial_dev = dev.clone();
        let (mut driver, wid) = driven_window_as(dir.path(), move |app| {
            app.devices = Rc::new(vec![initial_dev]);
        });
        driver.send(Message::DropAs(wid, mount_dir, vec![src], DropChoice::Copy));
        let job_id = driver.with(|app| app.jobs.jobs()[0].id);
        (dir, driver, wid, dev, job_id)
    }

    fn finish_job_event(
        driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>,
        job_id: JobId,
        status: crate::ops::JobStatus,
        failure: Option<String>,
    ) {
        let snapshot = driver.with(|app| {
            let mut snap = app.jobs.snapshot(job_id).unwrap();
            snap.status = status;
            if status == crate::ops::JobStatus::Done {
                snap.fraction = 1.0;
            }
            snap
        });
        driver.send(Message::JobEventReceived(Arc::new(Mutex::new(Some(
            crate::ops::JobEvent::Finished {
                snapshot,
                failure,
                outcome: crate::ops::Outcome::default(),
            },
        )))));
    }

    #[test]
    fn eject_while_active_transfer_targets_drive_opens_transfers_prompt_instead_of_unmounting() {
        let (_dir, mut driver, wid, dev, job_id) = setup_active_usb_transfer();
        assert_eq!(driver.with(|app| app.jobs.running()), 1);

        driver.send(Message::EjectDevice(wid, Box::new(dev.clone())));
        assert!(driver.with(|app| dev.busy_op(&app.busy_devices).is_none()));
        assert!(driver.shows(&tr!("eject-when-finished")));
        assert!(driver.shows(&tr!("cancel-transfers-and-eject")));
        assert!(driver.shows(&tr!("keep-copying")));
        assert!(!driver.shows(&tr!("force-eject")));

        driver.send(Message::DismissDialog(wid));
        driver.send(Message::ForceEjectDevice(wid, Box::new(dev.clone())));
        assert!(
            driver.with(|app| dev.busy_op(&app.busy_devices).is_none()),
            "force eject must never bypass active-transfer protection"
        );
        assert!(driver.with(|app| matches!(
            app.win(wid).unwrap().dialog,
            Some(WindowDialog::DeviceTransfers {
                action: state::DeviceBusyAction::Eject,
                ..
            })
        )));

        driver.send(Message::PauseJob(job_id));
        driver.send(Message::LockDevice(wid, Box::new(dev.clone())));
        assert!(driver.shows(&tr!("lock-when-finished")));
        assert!(driver.shows(&tr!("cancel-transfers-and-lock")));
        assert!(
            driver
                .texts()
                .iter()
                .any(|text| text.contains(&tr!("drive-transfers-paused-warning")))
        );
    }

    #[test]
    fn queue_device_action_auto_ejects_on_clean_finish_and_aborts_on_failure() {
        let (_dir, mut driver, wid, dev, job_id) = setup_active_usb_transfer();
        driver.send(Message::QueueDeviceAction(
            wid,
            Box::new(dev.clone()),
            state::DeviceBusyAction::Eject,
        ));
        assert_eq!(
            driver.with(|app| dev.busy_op(&app.busy_devices)),
            Some(disks::DeviceOp::WaitingForTransfers)
        );
        assert!(driver.shows(&tr!("drive-eject-queued", name = "Thumb Drive")));

        finish_job_event(&mut driver, job_id, crate::ops::JobStatus::Done, None);
        assert!(driver.with(|app| app.pending_device_actions.is_empty()));
        assert_eq!(
            driver.with(|app| dev.busy_op(&app.busy_devices)),
            Some(disks::DeviceOp::Ejecting)
        );

        let mut immediate_fail = dev.clone();
        immediate_fail.id = "smb:immediate-fail".into();
        immediate_fail.object_path = None;
        immediate_fail.fs_type = spiral_vfs_common::FSTYPE_SMB.into();
        driver.send(Message::EjectDevice(wid, Box::new(immediate_fail.clone())));
        assert_eq!(
            driver.with(|app| immediate_fail.busy_op(&app.busy_devices)),
            Some(disks::DeviceOp::Ejecting)
        );
        let mut immediate_lock = immediate_fail;
        immediate_lock.id = "luks:immediate-fail".into();
        driver.send(Message::LockDevice(wid, Box::new(immediate_lock.clone())));
        assert_eq!(
            driver.with(|app| immediate_lock.busy_op(&app.busy_devices)),
            Some(disks::DeviceOp::Locking)
        );

        let (_dir2, mut driver2, wid2, dev2, job_id2) = setup_active_usb_transfer();
        driver2.send(Message::QueueDeviceAction(
            wid2,
            Box::new(dev2.clone()),
            state::DeviceBusyAction::Lock,
        ));
        finish_job_event(
            &mut driver2,
            job_id2,
            crate::ops::JobStatus::Failed,
            Some("I/O error".into()),
        );
        assert!(driver2.with(|app| app.pending_device_actions.is_empty()));
        assert_eq!(driver2.with(|app| dev2.busy_op(&app.busy_devices)), None);
        assert!(driver2.texts().iter().any(|text| {
            text.contains(&tr!("drive-lock-queue-aborted", name = "Thumb Drive"))
                && text.contains("I/O error")
        }));
    }

    #[test]
    fn cancel_transfers_and_eject_cancels_active_jobs_and_proceeds_when_stopped() {
        let (_dir, mut driver, wid, dev, job_id) = setup_active_usb_transfer();
        driver.send(Message::CancelTransfersAndDeviceAction(
            wid,
            Box::new(dev.clone()),
            state::DeviceBusyAction::Eject,
        ));
        assert_eq!(
            driver.with(|app| dev.busy_op(&app.busy_devices)),
            Some(disks::DeviceOp::Ejecting)
        );
        assert!(driver.with(|app| app.pending_device_actions.contains_key(dev.busy_key())));

        finish_job_event(&mut driver, job_id, crate::ops::JobStatus::Cancelled, None);
        assert!(driver.with(|app| app.pending_device_actions.is_empty()));
        assert_eq!(
            driver.with(|app| dev.busy_op(&app.busy_devices)),
            Some(disks::DeviceOp::Ejecting)
        );
        assert!(driver.with(|app| app.device_op_tokens.contains_key(dev.busy_key())));
    }

    #[test]
    fn slow_eject_shows_writing_toast_ignores_stale_token_and_confirms_safe_removal() {
        let dir = tempfile::tempdir().unwrap();
        let dev = test_usb_device(dir.path().to_path_buf());
        let key = dev.busy_key().to_owned();
        let key_setup = key.clone();
        let name_setup = dev.name.clone();
        let (mut driver, wid) = driven_window_as(dir.path(), move |app| {
            let wid = app.windows[0].id;
            app.set_device_busy(key_setup.clone(), disks::DeviceOp::Ejecting);
            app.begin_device_slow_timer(wid, &key_setup, name_setup);
        });
        let token = driver.with(|app| app.device_op_tokens[&key]);

        driver.send(Message::DeviceOpSlow(
            wid,
            key.clone(),
            token.wrapping_add(1),
            dev.name.clone(),
        ));
        assert!(!driver.shows(&tr!("drive-writing-data", name = "Thumb Drive")));

        driver.send(Message::DeviceOpSlow(
            wid,
            key.clone(),
            token,
            dev.name.clone(),
        ));
        assert!(driver.shows(&tr!("drive-writing-data", name = "Thumb Drive")));

        driver.send(Message::DeviceUnmounted(
            wid,
            Some(key.clone()),
            None,
            None,
            Ok(crate::disks::UnmountOutcome::Ejected),
        ));
        assert!(driver.shows(&tr!("drive-safe-to-remove", name = "Thumb Drive")));
        assert!(driver.with(|app| app.busy_devices.is_empty()));

        let key_fast = key.clone();
        let name_fast = dev.name.clone();
        let (mut fast_driver, fast_wid) = driven_window_as(dir.path(), move |app| {
            let wid = app.windows[0].id;
            app.set_device_busy(key_fast.clone(), disks::DeviceOp::Ejecting);
            app.begin_device_slow_timer(wid, &key_fast, name_fast);
        });
        fast_driver.send(Message::DeviceUnmounted(
            fast_wid,
            Some(key),
            None,
            None,
            Ok(crate::disks::UnmountOutcome::Ejected),
        ));
        assert!(fast_driver.shows(&tr!("drive-ejected")));
    }

    #[test]
    fn eject_or_lock_while_already_busy_does_not_reopen_transfers_dialog() {
        let (_dir, mut driver, wid, dev, _job_id) = setup_active_usb_transfer();
        driver.send(Message::QueueDeviceAction(
            wid,
            Box::new(dev.clone()),
            state::DeviceBusyAction::Eject,
        ));
        assert_eq!(
            driver.with(|app| dev.busy_op(&app.busy_devices)),
            Some(disks::DeviceOp::WaitingForTransfers)
        );

        driver.send(Message::EjectDevice(wid, Box::new(dev.clone())));
        assert!(
            driver.with(|app| app.win(wid).unwrap().dialog.is_none()),
            "second eject click while waiting for transfers must not reopen dialog"
        );
        driver.send(Message::LockDevice(wid, Box::new(dev.clone())));
        assert!(
            driver.with(|app| app.win(wid).unwrap().dialog.is_none()),
            "lock click while waiting for transfers must not reopen dialog"
        );
        assert_eq!(
            driver.with(|app| dev.busy_op(&app.busy_devices)),
            Some(disks::DeviceOp::WaitingForTransfers)
        );

        let (_dir2, mut driver2, wid2, dev2, _job_id2) = setup_active_usb_transfer();
        driver2.send(Message::CancelTransfersAndDeviceAction(
            wid2,
            Box::new(dev2.clone()),
            state::DeviceBusyAction::Eject,
        ));
        assert_eq!(
            driver2.with(|app| dev2.busy_op(&app.busy_devices)),
            Some(disks::DeviceOp::Ejecting)
        );
        driver2.send(Message::EjectDevice(wid2, Box::new(dev2.clone())));
        assert!(
            driver2.with(|app| app.win(wid2).unwrap().dialog.is_none()),
            "eject click while canceling transfers must not reopen dialog"
        );
    }

    #[test]
    fn search_and_folder_reads_cancel_on_query_change_tab_close_split_close_or_window_close() {
        use std::sync::atomic::Ordering;
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["alpha.txt", "beta.txt"]);

        // Query change immediately cancels the prior worker flag.
        driver.send(Message::ToggleSearch(wid));
        driver.send(Message::SearchInput(wid, "alp".into()));
        let first_flag = driver.with(|app| app.win(wid).unwrap().pane().search_cancel.flag());
        assert!(!first_flag.load(Ordering::Relaxed));
        driver.send(Message::SearchInput(wid, "alpha".into()));
        assert!(first_flag.load(Ordering::Relaxed));

        // Closing a split pane cancels its active search and load worker flags.
        driver.send(Message::ToggleSplitPane(wid));
        driver.send(Message::FocusPane(wid, 1));
        driver.send(Message::ToggleSearch(wid));
        driver.send(Message::SearchInput(wid, "bet".into()));
        let (split_search, split_load) = driver.with(|app| {
            let p = &app.win(wid).unwrap().tab().panes[1];
            (p.search_cancel.flag(), p.load_cancel.flag())
        });
        assert!(!split_search.load(Ordering::Relaxed));
        driver.send(Message::ToggleSplitPane(wid));
        assert!(split_search.load(Ordering::Relaxed));
        assert!(split_load.load(Ordering::Relaxed));

        // Closing a tab cancels its active search and load worker flags.
        driver.send(Message::NewTab(wid, None));
        driver.send(Message::ToggleSearch(wid));
        driver.send(Message::SearchInput(wid, "alpha".into()));
        let (tab_search, tab_load) = driver.with(|app| {
            let p = app.win(wid).unwrap().pane();
            (p.search_cancel.flag(), p.load_cancel.flag())
        });
        assert!(!tab_search.load(Ordering::Relaxed));
        driver.send(Message::CloseTab(wid, 1));
        assert!(tab_search.load(Ordering::Relaxed));
        assert!(tab_load.load(Ordering::Relaxed));

        // Closing the window cancels remaining active search and load worker flags.
        driver.send(Message::SearchInput(wid, "beta".into()));
        let (win_search, win_load) = driver.with(|app| {
            let p = app.win(wid).unwrap().pane();
            (p.search_cancel.flag(), p.load_cancel.flag())
        });
        assert!(!win_search.load(Ordering::Relaxed));
        driver.send(Message::CloseWindow(wid));
        assert!(win_search.load(Ordering::Relaxed));
        assert!(win_load.load(Ordering::Relaxed));
    }

    fn driven_sized(
        dir: &Path,
        count: usize,
        width: f32,
        height: f32,
    ) -> (meridian_toolkit::testing::AppDriver<SpiralApp>, WindowId) {
        for i in 0..count {
            fs::write(dir.join(format!("item_{i:02}.txt")), "x").unwrap();
        }
        let root = dir.to_path_buf();
        let mut driver = meridian_toolkit::testing::AppDriver::with_size(width, height, |sender| {
            let mut app = SpiralApp::for_test(sender, Location::Path(root));
            let pane = app.windows[0].pane_mut();
            pane.view_mode = ViewMode::Grid;
            pane.grid_zoom = 64;
            app
        });
        let wid = driver.with(|app| app.windows[0].id);
        load_pane_sync(&mut driver, wid, 0, 0, Location::Path(dir.to_path_buf()));
        (driver, wid)
    }

    fn load_pane_sync(
        driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>,
        wid: WindowId,
        tab: usize,
        pane: usize,
        loc: Location,
    ) {
        let listing = crate::folder::load(&loc, false, SortKey::Name, false);
        let generation = driver.with(|app| app.win(wid).unwrap().tabs[tab].panes[pane].load_gen);
        driver.send(Message::FolderLoaded {
            win: wid,
            tab,
            pane,
            generation,
            entries: listing.entries,
            error: None,
            finished: true,
        });
    }

    fn select_first_two(
        driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>,
        wid: WindowId,
        pane_idx: usize,
    ) {
        let ctrl = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        driver.send(Message::ClearSelection(wid));
        driver.send(Message::ItemClick(wid, pane_idx, 0, ctrl));
        driver.send(Message::ItemClick(wid, pane_idx, 1, ctrl));
    }

    fn test_local_devices(count: usize) -> Vec<DiskDevice> {
        (0..count)
            .map(|i| DiskDevice {
                id: format!("disk-{i}"),
                object_path: None,
                drive_path: None,
                encrypted_path: None,
                name: format!("Drive {i}"),
                mount_point: Some(PathBuf::from(format!("/mnt/d{i}"))),
                device_path: Some(format!("/dev/nvme0n1p{i}")),
                fs_type: "ext4".to_owned(),
                icon_name: "drive-harddisk".to_owned(),
                group: crate::disks::DeviceGroup::Local,
                is_system: i == 0,
                is_mounted: true,
                is_encrypted: false,
                can_eject: false,
                ejectable: false,
                can_power_off: false,
                has_active_siblings: false,
                protocol_tag: None,
                free_bytes: Some(100 << 30),
                total_bytes: Some(500 << 30),
                vfs_mount_id: None,
                remote_uri: None,
                is_saved_server: false,
                subtitle: None,
            })
            .collect()
    }

    #[test]
    fn under_toolbar_grid_clears_toolbar_scrolls_underneath_and_keeps_step_visible() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven_sized(dir.path(), 32, 920.0, 420.0);
        let first_path = dir.path().join("item_00.txt");
        select_first_two(&mut driver, wid, 0);

        let toolbar_h = meridian_toolkit::toolbar_height(driver.with(|app| app.corner_scale));
        let spacing = views::grid_spacing();
        let path_bar = driver
            .drawn_background_of_key("path-bar")
            .expect("toolbar path-bar drawn")
            .rect;
        assert!(path_bar.y + path_bar.height <= toolbar_h + 0.5);

        let first_at_top = driver
            .drawn_background_of_key(&first_path)
            .expect("first selected tile drawn")
            .rect;
        assert!(
            (first_at_top.y - (toolbar_h + spacing)).abs() < 1.5,
            "grid tile y={} must match toolbar_h ({toolbar_h}) + spacing ({spacing}) once",
            first_at_top.y
        );

        driver.scroll_in("item_00.txt", 96.0);
        let scrolled = driver
            .drawn_background_of_key(&first_path)
            .expect("scrolled tile remains rendered under toolbar")
            .rect;
        assert!(scrolled.y < toolbar_h);

        // Clicking the toolbar handle while scrolled tiles sit behind it must not alter selection.
        let before_sel = chosen(&mut driver);
        driver.click_at(path_bar.x - 4.0, toolbar_h / 2.0);
        assert_eq!(chosen(&mut driver), before_sel);

        // Stepping back to item 0 after scrolling past it restores it cleanly below the toolbar.
        driver.scroll_in("item_00.txt", 220.0);
        driver.send(Message::Step(wid, 0, 1, Modifiers::default()));
        driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
        select_first_two(&mut driver, wid, 0);
        let revealed = driver
            .drawn_background_of_key(&first_path)
            .expect("stepped tile visible")
            .rect;
        assert!(revealed.y >= toolbar_h + spacing - 0.5);
    }

    #[test]
    fn under_toolbar_list_and_columns_clear_toolbar_and_filters() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven_sized(dir.path(), 28, 920.0, 440.0);
        let first_path = dir.path().join("item_00.txt");
        let toolbar_h = meridian_toolkit::toolbar_height(driver.with(|app| app.corner_scale));
        let header_h = meridian_toolkit::density_metrics().table_row;

        driver.send(Message::SetViewMode(wid, ViewMode::List));
        select_first_two(&mut driver, wid, 0);
        let list_row = driver
            .drawn_background_of_key(views::list_row_key(wid, 0, &first_path))
            .expect("list row 0 drawn")
            .rect;
        assert!(
            list_row.y >= toolbar_h + header_h - 0.5 && list_row.y < 2.0 * toolbar_h + header_h,
            "list row 0 y={} must clear toolbar ({toolbar_h}) + header ({header_h}) once",
            list_row.y
        );

        driver.send(Message::ToggleSearch(wid));
        let filter_pill = driver
            .drawn_background_of_key("filter-kind")
            .expect("list search filter pill drawn")
            .rect;
        let search_row = driver
            .drawn_background_of_key(views::list_row_key(wid, 0, &first_path))
            .expect("list row 0 drawn with search open")
            .rect;
        assert!(filter_pill.y >= toolbar_h + 3.5);
        assert!(search_row.y >= filter_pill.y + filter_pill.height + header_h - 0.5);
        driver.send(Message::ClearSearch(wid));

        driver.scroll_in("item_00.txt", 40.0);
        let list_scrolled = driver
            .drawn_background_of_key(views::list_row_key(wid, 0, &first_path))
            .expect("list row 0 remains rendered while scrolling under header band")
            .rect;
        assert!(
            list_scrolled.y < toolbar_h + header_h,
            "scrolled list row 0 y={} must flow under sticky header band ({})",
            list_scrolled.y,
            toolbar_h + header_h
        );

        driver.send(Message::SetViewMode(wid, ViewMode::Columns));
        let col_row = driver
            .drawn_background_of_key(views::list_row_key(wid, 0, &first_path))
            .expect("columns row 0 drawn")
            .rect;
        assert!((col_row.y - (toolbar_h + 6.0)).abs() < 1.5);
        driver.scroll_in("item_00.txt", 80.0);
        let col_scrolled = driver
            .drawn_background_of_key(views::list_row_key(wid, 0, &first_path))
            .expect("columns row 0 rendered after scroll")
            .rect;
        assert!(col_scrolled.y < toolbar_h);
    }

    #[test]
    fn under_toolbar_computer_and_banners_clear_toolbar() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven_sized(dir.path(), 4, 920.0, 440.0);
        let toolbar_h = meridian_toolkit::toolbar_height(driver.with(|app| app.corner_scale));
        let dev_gen = driver.with(SpiralApp::devices_generation);
        driver.send(Message::DevicesRefreshed(dev_gen, test_local_devices(10)));
        driver.send(Message::Navigate(wid, 0, Location::Computer));
        let summary_top = driver
            .drawn_background_of_key("computer-summary")
            .expect("computer summary drawn")
            .rect;
        assert!((summary_top.y - (toolbar_h + 20.0)).abs() < 1.5);
        driver.scroll(90.0);
        let summary_scrolled = driver
            .drawn_background_of_key("computer-summary")
            .expect("computer summary rendered after scroll")
            .rect;
        assert!(summary_scrolled.y < toolbar_h);

        let trash_a = FileEntry {
            path: dir.path().join("trashed_a.txt"),
            name: "trashed_a.txt".to_owned(),
            display_name: "trashed_a.txt".to_owned(),
            ..FileEntry::default()
        };
        let trash_b = FileEntry {
            path: dir.path().join("trashed_b.txt"),
            name: "trashed_b.txt".to_owned(),
            display_name: "trashed_b.txt".to_owned(),
            ..FileEntry::default()
        };
        let trash_path = trash_a.path.clone();
        let mut trash_driver =
            meridian_toolkit::testing::AppDriver::with_size(920.0, 440.0, |sender| {
                let mut app = SpiralApp::for_test(sender, Location::Computer);
                let pane = app.windows[0].pane_mut();
                pane.location = Location::Trash;
                pane.listed_at = Some(Location::Trash);
                pane.listed = true;
                pane.loading = false;
                pane.view_mode = ViewMode::Grid;
                pane.grid_zoom = 64;
                pane.entries = Rc::new(vec![trash_a, trash_b]);
                app
            });
        let trash_wid = trash_driver.with(|app| app.windows[0].id);
        let trash_toolbar_h =
            meridian_toolkit::toolbar_height(trash_driver.with(|app| app.corner_scale));
        select_first_two(&mut trash_driver, trash_wid, 0);
        let banner = trash_driver
            .drawn_background_of_key("trash-banner")
            .expect("trash banner drawn")
            .rect;
        assert!((banner.y - (trash_toolbar_h + 4.0)).abs() < 1.5);
        let trashed_tile = trash_driver
            .drawn_background_of_key(&trash_path)
            .expect("trashed tile drawn")
            .rect;
        assert!(
            trashed_tile.y >= banner.y + banner.height - 0.5
                && trashed_tile.y < banner.y + banner.height + 32.0
        );

        let net_driver = meridian_toolkit::testing::AppDriver::with_size(920.0, 440.0, |sender| {
            let mut app = SpiralApp::for_test(sender, Location::Computer);
            let pane = app.windows[0].pane_mut();
            pane.location = Location::Network;
            pane.listed_at = Some(Location::Network);
            pane.listed = true;
            pane.loading = false;
            app
        });
        let net_toolbar_h =
            meridian_toolkit::toolbar_height(net_driver.with(|app| app.corner_scale));
        let connect_btn = net_driver
            .drawn_background_of_key("connect-to-server")
            .expect("network connect button drawn")
            .rect;
        assert!(connect_btn.y >= net_toolbar_h + 3.5);
    }

    fn tab_pill_rects(
        driver: &meridian_toolkit::testing::AppDriver<SpiralApp>,
        toolbar_h: f32,
        below_y: f32,
    ) -> Vec<meridian_canvas::Rect> {
        let capsule_h = meridian_toolkit::density_metrics().capsule_height;
        driver
            .drawn_backgrounds()
            .into_iter()
            .map(|r| r.rect)
            .filter(|r| {
                (r.height - capsule_h).abs() < 1.5
                    && r.y >= toolbar_h - 0.5
                    && r.y + r.height <= below_y + 0.5
                    && r.width >= capsule_h - 1.0
            })
            .collect()
    }

    fn dual_folder_tabs_driver(
        dir: &Path,
    ) -> (
        meridian_toolkit::testing::AppDriver<SpiralApp>,
        WindowId,
        PathBuf,
        PathBuf,
    ) {
        let left_dir = dir.join("left");
        let right_dir = dir.join("right");
        fs::create_dir(&left_dir).unwrap();
        fs::create_dir(&right_dir).unwrap();
        for i in 0..64 {
            fs::write(left_dir.join(format!("left_{i:02}.txt")), "l").unwrap();
            fs::write(right_dir.join(format!("right_{i:02}.txt")), "r").unwrap();
        }
        let root = left_dir.clone();
        let mut driver = meridian_toolkit::testing::AppDriver::with_size(1100.0, 560.0, |sender| {
            let mut app = SpiralApp::for_test(sender, Location::Path(root));
            let pane = app.windows[0].pane_mut();
            pane.view_mode = ViewMode::Grid;
            pane.grid_zoom = 64;
            app
        });
        let wid = driver.with(|app| app.windows[0].id);
        load_pane_sync(&mut driver, wid, 0, 0, Location::Path(left_dir.clone()));
        driver.send(Message::NewTab(
            wid,
            Some(Location::Path(right_dir.clone())),
        ));
        driver.send(Message::SelectTab(wid, 0));
        (driver, wid, left_dir, right_dir)
    }

    #[test]
    fn tabs_strip_and_search_filters_clear_toolbar_in_single_pane() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid, left_dir, _) = dual_folder_tabs_driver(dir.path());
        let left_first = left_dir.join("left_00.txt");
        driver.send(Message::ToggleSearch(wid));
        select_first_two(&mut driver, wid, 0);

        let toolbar_h = meridian_toolkit::toolbar_height(driver.with(|app| app.corner_scale));
        let search_bar = driver
            .drawn_background_of_key(toolbar::search_bar_key(wid))
            .expect("search bar pill drawn")
            .rect;
        let filter_pill = driver
            .drawn_background_of_key("filter-kind")
            .expect("search filter pill drawn")
            .rect;
        let tab_pills = tab_pill_rects(&driver, toolbar_h, filter_pill.y);
        assert!(tab_pills.len() >= 2);
        let tab_pill = tab_pills[0];
        let tab_bottom = tab_pill.y + tab_pill.height;
        let filter_bottom = filter_pill.y + filter_pill.height;
        let first_tile = driver
            .drawn_background_of_key(&left_first)
            .expect("first grid tile drawn")
            .rect;

        assert!(search_bar.y + search_bar.height <= toolbar_h + 0.5);
        assert!(tab_pill.y >= toolbar_h + toolbar::TABS_STRIP_TOP - 0.5);
        assert!(filter_pill.y >= tab_bottom + toolbar::TABS_STRIP_BOTTOM - 0.5);
        assert!(first_tile.y >= filter_bottom - 0.5);

        driver.scroll_in("left_00.txt", 120.0);
        let tab_after = tab_pill_rects(&driver, toolbar_h, filter_pill.y)[0];
        let filter_after = driver
            .drawn_background_of_key("filter-kind")
            .expect("filter pill stays pinned after scroll")
            .rect;
        let tile_after = driver
            .drawn_background_of_key(&left_first)
            .expect("scrolled tile remains rendered")
            .rect;
        assert!((tab_after.y - tab_pill.y).abs() < 0.5);
        assert!((filter_after.y - filter_pill.y).abs() < 0.5);
        assert!(tile_after.y < tab_bottom);
    }

    #[test]
    fn tabs_strip_and_search_filters_clear_toolbar_in_split_pane() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid, left_dir, right_dir) = dual_folder_tabs_driver(dir.path());
        let left_first = left_dir.join("left_00.txt");
        let right_first = right_dir.join("right_00.txt");

        driver.send(Message::ToggleSplitPane(wid));
        driver.send(Message::Navigate(wid, 1, Location::Path(right_dir.clone())));
        load_pane_sync(&mut driver, wid, 0, 1, Location::Path(right_dir));
        select_first_two(&mut driver, wid, 0);
        driver.send(Message::FocusPane(wid, 1));
        driver.send(Message::ToggleSearch(wid));
        select_first_two(&mut driver, wid, 1);

        let toolbar_h = meridian_toolkit::toolbar_height(driver.with(|app| app.corner_scale));
        let split_divider = driver
            .drawn_background_of_key("split-divider-line")
            .expect("split divider line drawn")
            .rect;
        assert!(
            split_divider.y >= toolbar_h - 0.5,
            "split divider y={} must clear toolbar ({toolbar_h})",
            split_divider.y
        );
        let active_indicator = driver
            .drawn_background_of_key("active-pane-indicator")
            .expect("active split pane indicator drawn")
            .rect;
        assert!(active_indicator.y > toolbar_h);

        let split_filter = driver
            .drawn_background_of_key("filter-kind")
            .expect("pane 1 filter pill drawn in split mode")
            .rect;
        let split_tabs = tab_pill_rects(&driver, toolbar_h, split_filter.y);
        assert!(split_tabs.len() >= 2);
        let split_tab_bottom = split_tabs[0].y + split_tabs[0].height;
        let split_filter_bottom = split_filter.y + split_filter.height;
        assert!(split_tabs[0].y >= toolbar_h + toolbar::TABS_STRIP_TOP - 0.5);
        assert!(split_filter.y >= split_tab_bottom + toolbar::TABS_STRIP_BOTTOM - 0.5);

        let pane0_tile = driver
            .drawn_background_of_key(&left_first)
            .expect("pane 0 tile drawn in split mode")
            .rect;
        let pane1_tile = driver
            .drawn_background_of_key(&right_first)
            .expect("pane 1 tile drawn in split mode")
            .rect;
        assert!(pane0_tile.y >= split_tab_bottom + toolbar::TABS_STRIP_BOTTOM - 0.5);
        assert!(pane1_tile.y >= split_filter_bottom - 0.5);

        driver.scroll_in("right_00.txt", 120.0);
        let pane1_scrolled = driver
            .drawn_background_of_key(&right_first)
            .expect("scrolled pane 1 tile remains rendered")
            .rect;
        assert!(pane1_scrolled.y < split_tab_bottom);
    }

    #[test]
    fn toggle_split_pane_focuses_loading_pane_key() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven_sized(dir.path(), 4, 1000.0, 560.0);
        driver.focus(&tr!("search"));
        assert_eq!(driver.focused().as_deref(), Some(tr!("search").as_str()));
        driver.send(Message::ToggleSplitPane(wid));
        assert_ne!(
            driver.focused().as_deref(),
            Some(tr!("search").as_str()),
            "toggling split view must move focus to the new pane's loading view key"
        );
    }

    #[test]
    fn fresh_local_window_preloads_initial_entries_before_first_frame() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("alpha.txt"), "a").unwrap();
        fs::write(dir.path().join("beta.txt"), "b").unwrap();

        let root = dir.path().to_path_buf();
        let initial = Rc::new(std::cell::RefCell::new(None));
        let capture = Rc::clone(&initial);
        let driver = meridian_toolkit::testing::AppDriver::new(move |sender| {
            let app = SpiralApp::for_test(sender, Location::Path(root));
            let pane = app.windows[0].pane();
            let names: Vec<String> = pane
                .visible_entries()
                .iter()
                .map(|e| e.name.clone())
                .collect();
            *capture.borrow_mut() = Some((pane.listed, pane.loading, names));
            app
        });
        assert_eq!(
            initial.borrow().clone(),
            Some((true, false, vec!["alpha.txt".into(), "beta.txt".into()])),
            "fresh local window must preload initial entries synchronously before the first frame"
        );
        assert!(driver.shows("alpha.txt"));
        assert!(driver.shows("beta.txt"));
    }

    #[test]
    fn toggle_search_clears_filters_and_restores_exact_y_across_grid_list_and_columns() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven_sized(dir.path(), 12, 920.0, 440.0);
        let first_path = dir.path().join("item_00.txt");

        // Grid
        select_first_two(&mut driver, wid, 0);
        let grid_before = driver
            .drawn_background_of_key(&first_path)
            .expect("grid tile drawn")
            .rect
            .y;
        driver.send(Message::ToggleSearch(wid));
        let filter_rect = driver
            .drawn_background_of_key("filter-kind")
            .expect("grid filter pill drawn")
            .rect;
        let grid_open = driver
            .drawn_background_of_key(&first_path)
            .expect("grid tile drawn with search open")
            .rect
            .y;
        assert!(grid_open >= filter_rect.y + filter_rect.height - 0.5);
        driver.send(Message::ToggleSearch(wid));
        let grid_closed = driver
            .drawn_background_of_key(&first_path)
            .expect("grid tile drawn after closing search")
            .rect
            .y;
        assert!((grid_closed - grid_before).abs() < 0.5);

        // List
        driver.send(Message::SetViewMode(wid, ViewMode::List));
        let list_before = driver
            .drawn_background_of_key(views::list_row_key(wid, 0, &first_path))
            .expect("list row drawn")
            .rect
            .y;
        driver.send(Message::ToggleSearch(wid));
        let list_open = driver
            .drawn_background_of_key(views::list_row_key(wid, 0, &first_path))
            .expect("list row drawn with search open")
            .rect
            .y;
        assert!(list_open > list_before + 20.0);
        driver.send(Message::ToggleSearch(wid));
        let list_closed = driver
            .drawn_background_of_key(views::list_row_key(wid, 0, &first_path))
            .expect("list row drawn after closing search")
            .rect
            .y;
        assert!((list_closed - list_before).abs() < 0.5);

        // Columns
        driver.send(Message::SetViewMode(wid, ViewMode::Columns));
        let col_before = driver
            .drawn_background_of_key(views::list_row_key(wid, 0, &first_path))
            .expect("columns row drawn")
            .rect
            .y;
        driver.send(Message::ToggleSearch(wid));
        let col_open = driver
            .drawn_background_of_key(views::list_row_key(wid, 0, &first_path))
            .expect("columns row drawn with search open")
            .rect
            .y;
        assert!(col_open > col_before + 20.0);
        driver.send(Message::ToggleSearch(wid));
        let col_closed = driver
            .drawn_background_of_key(views::list_row_key(wid, 0, &first_path))
            .expect("columns row drawn after closing search")
            .rect
            .y;
        assert!((col_closed - col_before).abs() < 0.5);
    }

    #[test]
    fn default_app_save_runs_off_thread_and_toasts_on_error() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven_sized(dir.path(), 1, 900.0, 500.0);
        let main_thread = std::thread::current().id();
        let ran_off_main = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran_off_main);
        let sender = driver.with(|app| app.sender.clone());

        report_default_app_save(sender, wid, move || {
            flag.store(
                std::thread::current().id() != main_thread,
                Ordering::Relaxed,
            );
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "cannot write mimeapps.list",
            ))
        });

        driver.run_until("default app error toast displayed", |d| {
            d.with(|app| {
                app.win(wid)
                    .and_then(|w| w.toast.as_ref())
                    .is_some_and(|t| t.message.contains("cannot write mimeapps.list"))
            })
        });
        assert!(
            ran_off_main.load(Ordering::Relaxed),
            "default app save must execute off the UI thread"
        );
    }

    #[test]
    fn thumbnails_ready_updates_visible_pane_without_cloning_entries_rc() {
        let dir = tempfile::tempdir().unwrap();
        let other_dir = tempfile::tempdir().unwrap();
        let photo_path = dir.path().join("photo.png");
        let second_path = dir.path().join("second.png");
        let other_path = other_dir.path().join("other.png");
        fs::write(&photo_path, b"img").unwrap();
        fs::write(&second_path, b"img").unwrap();
        fs::write(&other_path, b"img").unwrap();

        let entries = vec![
            file_utils::inspect_path(&photo_path, false).unwrap(),
            file_utils::inspect_path(&second_path, false).unwrap(),
        ];
        let other_entries = vec![file_utils::inspect_path(&other_path, false).unwrap()];
        let photo_mtime = crate::thumbnails::mtime_of(&entries[0]);
        let root = dir.path().to_path_buf();
        let other_root = other_dir.path().to_path_buf();
        let fake_thumb = dir.path().join("thumb.png");
        let bg_thumb = dir.path().join("thumb2.png");

        let _driver = meridian_toolkit::testing::Driver::new(move |sender| {
            let mut app = SpiralApp::for_test(sender, Location::Path(root.clone()));
            app.windows[0].pane_mut().entries = Rc::new(entries);
            app.windows[0].pane_mut().loading = false;
            let entries_before = Rc::clone(&app.windows[0].pane().entries);
            let initial_gen = app.windows[0].pane().thumb_gen;
            assert!(
                Rc::strong_count(&entries_before) >= 2,
                "held Rc simulates GridKey/ListKey memo reference"
            );

            assert!(
                !App::update_changed(
                    &mut app,
                    Message::ThumbnailsReady(vec![(
                        other_root.join("missing.png"),
                        1,
                        fake_thumb.clone(),
                    )]),
                ),
                "unrelated thumbnail batch must return false from update_changed"
            );
            assert_eq!(app.windows[0].pane().thumb_gen, initial_gen);
            assert!(Rc::ptr_eq(&app.windows[0].pane().entries, &entries_before));

            assert!(
                App::update_changed(
                    &mut app,
                    Message::ThumbnailsReady(vec![(
                        photo_path.clone(),
                        photo_mtime,
                        fake_thumb.clone(),
                    )]),
                ),
                "matching visible pane thumbnail batch must return true from update_changed"
            );
            assert_eq!(app.windows[0].pane().thumb_gen, initial_gen + 1);
            assert!(
                Rc::ptr_eq(&app.windows[0].pane().entries, &entries_before),
                "on_thumbnails_ready must not clone Rc<Vec<FileEntry>>"
            );
            assert_eq!(
                app.thumbnails
                    .thumbnail_for(&app.windows[0].pane().entries[0]),
                Some(fake_thumb.clone())
            );

            // Switch to a second tab so tab 0 becomes a background tab; batches
            // for tab 0 bump its thumb_gen without forcing a visible rebuild.
            let mut second_tab = TabState::new(Location::Path(other_root));
            second_tab.pane_mut().entries = Rc::new(other_entries);
            second_tab.pane_mut().loading = false;
            app.windows[0].tabs.push(second_tab);
            app.windows[0].active_tab = 1;

            let bg_gen_before = app.windows[0].tabs[0].panes[0].thumb_gen;
            assert!(
                !App::update_changed(
                    &mut app,
                    Message::ThumbnailsReady(vec![(photo_path, photo_mtime, bg_thumb)]),
                ),
                "background-tab-only thumbnail batch must not rebuild visible window"
            );
            assert_eq!(app.windows[0].tabs[0].panes[0].thumb_gen, bg_gen_before + 1);
            assert!(Rc::ptr_eq(
                &app.windows[0].tabs[0].panes[0].entries,
                &entries_before
            ));
            app
        });
    }

    #[test]
    fn noop_drag_band_and_layout_messages_return_false_from_update_changed() {
        let dir = tempfile::tempdir().unwrap();
        let a_path = dir.path().join("a.txt");
        let b_path = dir.path().join("b.txt");
        fs::write(&a_path, b"a").unwrap();
        fs::write(&b_path, b"b").unwrap();
        let entries = vec![
            file_utils::inspect_path(&a_path, false).unwrap(),
            file_utils::inspect_path(&b_path, false).unwrap(),
        ];
        let root = dir.path().to_path_buf();

        let _driver = meridian_toolkit::testing::Driver::new(move |sender| {
            let mut app = SpiralApp::for_test(sender, Location::Path(root));
            let wid = app.windows[0].id;
            app.windows[0].pane_mut().entries = Rc::new(entries);
            app.windows[0].pane_mut().loading = false;

            assert!(!App::update_changed(
                &mut app,
                Message::DragTab(wid, 0, DragPhase::Moved)
            ));
            assert!(!App::update_changed(
                &mut app,
                Message::DragSidebarItem(
                    wid,
                    SidebarSection::Bookmarks,
                    "x".into(),
                    0,
                    DragPhase::Moved
                )
            ));
            assert!(!App::update_changed(&mut app, Message::TabOver(wid, 0)));
            assert!(!App::update_changed(
                &mut app,
                Message::SidebarItemOver(wid, SidebarSection::Bookmarks, 0)
            ));

            // First SearchFiltersSized records height and redraws; identical or <=0.5px skips.
            assert!(App::update_changed(
                &mut app,
                Message::SearchFiltersSized(wid, 0, 34.0)
            ));
            assert!(!App::update_changed(
                &mut app,
                Message::SearchFiltersSized(wid, 0, 34.2)
            ));
            assert!(App::update_changed(
                &mut app,
                Message::SearchFiltersSized(wid, 0, 68.0)
            ));

            // SplitSized ignores <=0.5px jitter.
            assert!(App::update_changed(
                &mut app,
                Message::SplitSized(wid, 800.0)
            ));
            assert!(!App::update_changed(
                &mut app,
                Message::SplitSized(wid, 800.3)
            ));
            assert!(App::update_changed(
                &mut app,
                Message::SplitSized(wid, 820.0)
            ));

            // EditLeftOut redraws only on state flip.
            assert!(!App::update_changed(
                &mut app,
                Message::EditLeftOut(wid, false)
            ));
            assert!(App::update_changed(
                &mut app,
                Message::EditLeftOut(wid, true)
            ));
            assert!(!App::update_changed(
                &mut app,
                Message::EditLeftOut(wid, true)
            ));

            // BandSelect skips view rebuilds and Rc reallocation when selected indices match.
            assert!(App::update_changed(
                &mut app,
                Message::BandSelect(
                    wid,
                    0,
                    BandPick {
                        cells: vec![0],
                        keys: Modifiers::default(),
                        ended: false,
                    },
                )
            ));
            let sel_before = Rc::clone(&app.windows[0].pane().selection);
            assert!(!App::update_changed(
                &mut app,
                Message::BandSelect(
                    wid,
                    0,
                    BandPick {
                        cells: vec![0],
                        keys: Modifiers::default(),
                        ended: false,
                    },
                )
            ));
            assert!(Rc::ptr_eq(&app.windows[0].pane().selection, &sel_before));
            assert!(App::update_changed(
                &mut app,
                Message::BandSelect(
                    wid,
                    0,
                    BandPick {
                        cells: vec![0, 1],
                        keys: Modifiers::default(),
                        ended: true,
                    },
                )
            ));
            app
        });
    }

    #[test]
    fn closed_details_panel_skips_building_details_content_until_opened() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven_sized(dir.path(), 2, 1000.0, 600.0);
        assert!(driver.with(|app| !app.windows[0].details_visible));
        assert!(
            !driver.shows(&tr!("properties")),
            "closed details panel must skip details::build"
        );
        driver.send(Message::ToggleDetails(wid));
        assert!(driver.with(|app| app.windows[0].details_visible));
        assert!(
            driver.shows(&tr!("properties")),
            "opening details panel must build and show details content"
        );
    }

    #[test]
    fn background_tab_watch_event_defers_reload_until_selected_and_diffs_watches() {
        let active_dir = tempfile::tempdir().unwrap();
        let bg_dir = tempfile::tempdir().unwrap();
        fs::write(active_dir.path().join("stay.txt"), b"stay").unwrap();
        fs::write(bg_dir.path().join("before.txt"), b"before").unwrap();

        let (mut driver, wid) = driven(bg_dir.path(), &["before.txt"]);
        driver.send(Message::NewTab(
            wid,
            Some(Location::Path(active_dir.path().to_path_buf())),
        ));
        driver.run_until("second tab active", |d| {
            d.with(|app| {
                app.windows[0].tabs.len() == 2
                    && app.windows[0].active_tab == 1
                    && !app.windows[0].pane().loading
            })
        });

        let bg_gen_before = driver.with(|app| app.windows[0].tabs[0].panes[0].load_gen);
        let watcher_fd_before = driver.with(|app| {
            app.dir_watcher
                .as_ref()
                .map(|w| std::os::fd::AsRawFd::as_raw_fd(&w.watch.borrow().as_fd()))
        });
        assert!(
            driver.with(|app| app.watched_dirs().contains(bg_dir.path())),
            "clean background tab starts watched"
        );

        // Write a new file into the background tab's folder and deliver a watch event.
        fs::write(bg_dir.path().join("after.txt"), b"after").unwrap();
        driver.send(Message::DirWatchedChanged(bg_dir.path().to_path_buf()));
        driver.with(|app| {
            let bg_pane = &app.windows[0].tabs[0].panes[0];
            assert!(
                bg_pane.stale,
                "background tab must be marked stale instead of reloading eagerly"
            );
            assert_eq!(
                bg_pane.load_gen, bg_gen_before,
                "background tab must not spawn a folder load while inactive"
            );
            assert!(
                !app.watched_dirs().contains(bg_dir.path()),
                "stale background tab drops its watch until selected"
            );
            let watcher_fd_after = app
                .dir_watcher
                .as_ref()
                .map(|w| std::os::fd::AsRawFd::as_raw_fd(&w.watch.borrow().as_fd()));
            assert_eq!(
                watcher_fd_after, watcher_fd_before,
                "DirWatcher must diff watches on the same inotify fd instead of recreating it"
            );
        });

        // Selecting the stale tab clears stale and reloads the new file.
        driver.send(Message::SelectTab(wid, 0));
        driver.run_until("stale background tab reloaded on selection", |d| {
            d.with(|app| {
                let pane = app.windows[0].pane();
                !pane.loading && !pane.stale && pane.entries.iter().any(|e| e.name == "after.txt")
            })
        });
        assert!(
            driver.with(|app| app.watched_dirs().contains(bg_dir.path())),
            "reselected tab restores directory watch"
        );
    }

    #[test]
    fn stale_background_tab_reloads_when_promoted_by_close_move_or_drag() {
        let make_stale_pair = || {
            let active_dir = tempfile::tempdir().unwrap();
            let bg_dir = tempfile::tempdir().unwrap();
            fs::write(active_dir.path().join("stay.txt"), b"stay").unwrap();
            fs::write(bg_dir.path().join("before.txt"), b"before").unwrap();

            let (mut driver, wid) = driven(bg_dir.path(), &["before.txt"]);
            driver.send(Message::NewTab(
                wid,
                Some(Location::Path(active_dir.path().to_path_buf())),
            ));
            driver.run_until("second tab active", |d| {
                d.with(|app| {
                    app.windows[0].tabs.len() == 2
                        && app.windows[0].active_tab == 1
                        && !app.windows[0].pane().loading
                })
            });
            fs::write(bg_dir.path().join("after.txt"), b"after").unwrap();
            driver.send(Message::DirWatchedChanged(bg_dir.path().to_path_buf()));
            assert!(driver.with(|app| app.windows[0].tabs[0].panes[0].stale));
            (driver, wid, active_dir, bg_dir)
        };

        // 1. Closing the active tab promotes the stale background tab.
        {
            let (mut driver, wid, _active_dir, _bg_dir) = make_stale_pair();
            driver.send(Message::CloseTab(wid, 1));
            driver.run_until("close active tab reloads newly active stale tab", |d| {
                d.with(|app| {
                    let pane = app.windows[0].pane();
                    !pane.loading
                        && !pane.stale
                        && pane.entries.iter().any(|e| e.name == "after.txt")
                })
            });
        }

        // 2. Closing other tabs around the stale background tab promotes it.
        {
            let (mut driver, wid, _active_dir, _bg_dir) = make_stale_pair();
            driver.send(Message::CloseOtherTabs(wid, 0));
            driver.run_until("close other tabs reloads kept stale tab", |d| {
                d.with(|app| {
                    let pane = app.windows[0].pane();
                    !pane.loading
                        && !pane.stale
                        && pane.entries.iter().any(|e| e.name == "after.txt")
                })
            });
        }

        // 3. Moving the stale background tab to a new window activates it there.
        {
            let (mut driver, wid, _active_dir, _bg_dir) = make_stale_pair();
            driver.send(Message::MoveTabToNewWindow(wid, 0));
            driver.run_until("moving stale tab to new window reloads it", |d| {
                d.with(|app| {
                    app.windows.len() == 2 && {
                        let pane = app.windows[1].pane();
                        !pane.loading
                            && !pane.stale
                            && pane.entries.iter().any(|e| e.name == "after.txt")
                    }
                })
            });
        }

        // 4. Moving the active tab to a new window exposes the stale tab in the source window.
        {
            let (mut driver, wid, _active_dir, _bg_dir) = make_stale_pair();
            driver.send(Message::MoveTabToNewWindow(wid, 1));
            driver.run_until("moving active tab away reloads exposed stale tab", |d| {
                d.with(|app| {
                    app.windows.len() == 2 && {
                        let pane = app.windows[0].pane();
                        !pane.loading
                            && !pane.stale
                            && pane.entries.iter().any(|e| e.name == "after.txt")
                    }
                })
            });
        }

        // 5. Dragging a stale background tab across windows promotes it in the destination.
        {
            let (mut driver, wid, _active_dir, _bg_dir) = make_stale_pair();
            let other_dir = tempfile::tempdir().unwrap();
            fs::write(other_dir.path().join("other.txt"), b"other").unwrap();
            driver.send(Message::NewWindow(Some(Location::Path(
                other_dir.path().to_path_buf(),
            ))));
            driver.run_until("second window ready", |d| {
                d.with(|app| app.windows.len() == 2 && !app.windows[1].pane().loading)
            });
            let other_wid = driver.with(|app| app.windows[1].id);
            driver.send(Message::DragTab(wid, 0, DragPhase::Began));
            driver.send(Message::TabOver(other_wid, 0));
            driver.send(Message::DragTab(wid, 0, DragPhase::Ended));
            driver.run_until("dragging stale tab across windows reloads it", |d| {
                d.with(|app| {
                    let pane = app.win(other_wid).unwrap().pane();
                    !pane.loading
                        && !pane.stale
                        && pane.entries.iter().any(|e| e.name == "after.txt")
                })
            });
        }
    }

    #[test]
    fn inactive_columns_tab_watches_strip_columns_and_syncs_after_tab_over() {
        let root = tempfile::tempdir().unwrap();
        let child = root.path().join("child");
        let leaf = child.join("leaf");
        let other = tempfile::tempdir().unwrap();
        fs::create_dir_all(&leaf).unwrap();
        fs::write(child.join("inside.txt"), b"inside").unwrap();
        fs::write(leaf.join("deep.txt"), b"deep").unwrap();
        fs::write(other.path().join("other.txt"), b"other").unwrap();

        let (mut driver, wid) = driven(&child, &["inside.txt"]);
        driver.send(Message::SetViewMode(wid, ViewMode::Columns));
        driver.run_until("columns strip loaded", |d| {
            d.with(|app| {
                let pane = app.windows[0].pane();
                pane.strip
                    .iter()
                    .any(|col| col.dir == root.path() && col.entries.is_some())
                    && pane.strip.iter().all(|col| col.entries.is_some())
            })
        });
        // Select the child folder `leaf` so `strip_next` populates.
        let leaf_idx = driver.with(|app| {
            app.windows[0]
                .pane()
                .entries
                .iter()
                .position(|e| e.path == leaf)
                .expect("leaf entry")
        });
        driver.send(Message::Step(wid, 0, leaf_idx, Modifiers::default()));
        driver.run_until("strip_next loaded", |d| {
            d.with(|app| {
                app.windows[0]
                    .pane()
                    .strip_next
                    .as_ref()
                    .is_some_and(|col| col.dir == leaf && col.entries.is_some())
            })
        });

        // Open a second tab so the Columns tab moves to the background.
        driver.send(Message::NewTab(
            wid,
            Some(Location::Path(other.path().to_path_buf())),
        ));
        driver.run_until("second tab active", |d| {
            d.with(|app| app.windows[0].active_tab == 1 && !app.windows[0].pane().loading)
        });
        let sibling_churn = tempfile::tempdir().unwrap();
        drop(sibling_churn);
        driver.send(Message::Noop);
        driver.with(|app| {
            let watched = app.watched_dirs();
            assert!(
                watched.contains(root.path()),
                "inactive Columns tab must watch parent strip column"
            );
            assert!(
                watched.contains(&leaf),
                "inactive Columns tab must watch child strip_next column"
            );
        });

        // Editing the child column marks the background Columns tab stale and drops its watches.
        fs::write(leaf.join("added.txt"), b"added").unwrap();
        driver.send(Message::DirWatchedChanged(leaf.clone()));
        driver.with(|app| {
            assert!(app.windows[0].tabs[0].panes[0].stale);
            assert!(!app.watched_dirs().contains(&leaf));
        });

        // Dragging the stale Columns tab via TabOver in update_changed reloads and syncs watches.
        driver.send(Message::NewWindow(Some(Location::Path(
            other.path().to_path_buf(),
        ))));
        driver.run_until("second window ready", |d| {
            d.with(|app| app.windows.len() == 2 && !app.windows[1].pane().loading)
        });
        let other_wid = driver.with(|app| app.windows[1].id);
        driver.send(Message::DragTab(wid, 0, DragPhase::Began));
        driver.send(Message::TabOver(other_wid, 0));
        driver.send(Message::DragTab(wid, 0, DragPhase::Ended));
        driver.run_until(
            "TabOver syncs strips and watched dirs after cross-window move",
            |d| {
                d.with(|app| {
                    let pane = app.win(other_wid).unwrap().pane();
                    !pane.loading
                        && !pane.stale
                        && app.watched_dirs().contains(&child)
                        && app
                            .dir_watcher
                            .as_ref()
                            .is_some_and(|w| w.dirs.contains(&child))
                })
            },
        );
    }
}
