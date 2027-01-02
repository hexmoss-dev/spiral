//! File manager UI built on `meridian-toolkit` (`Component` + `AppWindow`).

mod appimage_actions;
mod desktop;
mod desktop_actions;
pub mod details;
mod devices;
mod dialog_actions;
pub mod dialogs;
mod dispatch;
pub(crate) mod drag;
mod file_actions;
mod jobs;
mod launch;
mod loading;
mod menu_bar;
mod navigation;
mod prefs_actions;
pub mod preview;
mod preview_actions;
mod properties;
mod selection;
pub mod sidebar;
mod sidebar_actions;
pub mod state;
pub(crate) mod syntax;
mod tabs;
pub mod toolbar;
pub mod vfs_dialogs;
mod vfs_ops;
pub mod views;
mod windows;

use crate::config::APP_ID;
use crate::config::DESKTOP_APP_ID;
use crate::config::VERSION;
use crate::dbus::connect::{self, ConnectClient, ConnectDevice};
use crate::dbus::file_manager1;
use crate::dbus::transfers;
use crate::dbus::transfers::TransfersClient;
use crate::disks;
use crate::disks::DiskDevice;
use crate::location::Location;
use crate::ops::JobId;
use crate::ops::JobManager;
use crate::prefs::DesktopPrefs;
use crate::prefs::General;
use crate::prefs::Views;
use crate::tr;
use crate::ui::state::Message;
use crate::ui::state::SidebarDrag;
use crate::ui::state::TabDrag;
use crate::ui::state::ToastAction;
use crate::ui::state::ToastNotice;
use crate::ui::state::WindowId;
use crate::ui::state::WindowKind;
use crate::ui::state::WindowState;
use meridian_toolkit::About;
use meridian_toolkit::App;
use meridian_toolkit::Body;
use meridian_toolkit::Context;
use meridian_toolkit::Display;
use meridian_toolkit::DragPhase;
use meridian_toolkit::ExtraWindow;
use meridian_toolkit::Modifiers;
use meridian_toolkit::Page;
use meridian_toolkit::Program;
use meridian_toolkit::Sender;
use meridian_toolkit::Subscription;
use meridian_toolkit::notifications::Notifier;
use meridian_toolkit::surface::Component;
use meridian_toolkit::surface::Surface;
use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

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
    pending_launch: Option<launch::LaunchMode>,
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
    connect: Option<ConnectClient>,
    connect_devices: Rc<Vec<ConnectDevice>>,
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
    background_watches: BackgroundWatches,
    jobs_rx_task: Option<meridian_loop::Task>,
    dir_watcher: Option<loading::DirWatcher>,
    discovery_lease: Option<crate::vfs::DiscoveryLease>,
}

#[derive(Default)]
#[expect(
    dead_code,
    reason = "RAII handles held for Drop to keep background tasks and watches alive"
)]
struct BackgroundWatches {
    fm1_task: Option<meridian_loop::Task>,
    fm1_rx_task: Option<meridian_loop::Task>,
    transfers_task: Option<meridian_loop::Task>,
    transfers_rx_task: Option<meridian_loop::Task>,
    connect_task: Option<meridian_loop::Task>,
    connect_rx_task: Option<meridian_loop::Task>,
    theme_watch: Option<meridian_loop::Source>,
    vfs_watch_task: Option<meridian_loop::Task>,
    device_watch: Option<disks::DeviceWatch>,
    appimage_monitor: Option<crate::appimage::watch::AppImageMonitor>,
    appimage_scheduler: Option<crate::appimage::scheduler::AppImageScheduler>,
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
        app.sync_appimage_monitor();
        app
    }

    fn default_fields(sender: Sender<Message>, display: Option<Display>, jobs: JobManager) -> Self {
        Self {
            sender,
            display,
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
            jobs,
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
            connect: None,
            connect_devices: Rc::new(Vec::new()),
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
            background_watches: BackgroundWatches::default(),
            jobs_rx_task: None,
            dir_watcher: None,
            discovery_lease: None,
        }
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

        let notifier = display
            .is_some()
            .then(|| Notifier::new(if file_manager { APP_ID } else { DESKTOP_APP_ID }, "Spiral"));
        let (transfers, transfers_task, transfers_rx_task) = if display.is_some() {
            let app_id = if file_manager { APP_ID } else { DESKTOP_APP_ID };
            let (client, rx, task) = transfers::start(file_manager, app_id);
            let rx_task = launch::spawn_transfers_rx_task(rx, sender.clone());
            (Some(client), Some(task), Some(rx_task))
        } else {
            (None, None, None)
        };
        let (connect, connect_task, connect_rx_task) = if display.is_some() {
            let (client, rx, task) = connect::start();
            let rx_task = launch::spawn_connect_rx_task(rx, sender.clone());
            (Some(client), Some(task), Some(rx_task))
        } else {
            (None, None, None)
        };
        let mut app = Self::default_fields(sender, display, jobs);
        app.notifier = notifier;
        app.transfers = transfers;
        app.connect = connect;
        app.jobs_rx_task = Some(jobs_rx_task);
        app.background_watches = BackgroundWatches {
            fm1_task,
            fm1_rx_task,
            transfers_task,
            transfers_rx_task,
            connect_task,
            connect_rx_task,
            theme_watch,
            vfs_watch_task: Some(vfs_watch_task),
            device_watch,
            appimage_monitor: None,
            appimage_scheduler: None,
        };
        app.refresh_devices_async();
        app.refresh_trash_async();
        app.sync_watched_dirs();
        app
    }

    fn bare(sender: Sender<Message>, start: Location) -> Self {
        let mut app = Self::default_fields(sender, None, JobManager::new());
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
        app.jobs_rx_task = Some(meridian_loop::Task::start(async move {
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

    fn win(&self, id: WindowId) -> Option<&WindowState> {
        self.windows.iter().find(|w| w.id == id)
    }

    fn win_mut(&mut self, id: WindowId) -> Option<&mut WindowState> {
        self.windows.iter_mut().find(|w| w.id == id)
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

    fn close_menu(&mut self, win_id: WindowId) {
        if let Some(w) = self.win_mut(win_id) {
            w.context_menu = None;
        }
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

    fn sync_after_change(&mut self) {
        self.sync_discovery_lease();
        self.follow_strips();
        self.keep_desktop_places();
        self.sync_watched_dirs();
    }

    fn update_desktop_on(&mut self, output: String, inner: Message) -> bool {
        match inner {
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
        }
    }

    fn on_action_pill_clearance_changed(&mut self, wid: WindowId, clearance: f32) -> bool {
        let Some(win) = self.win_mut(wid) else {
            return false;
        };
        let changed = (win.action_pill_clearance - clearance).abs() > 1e-4;
        win.action_pill_clearance = clearance;
        changed
    }

    fn update_dir_watched(&mut self, dir: PathBuf) -> bool {
        let active_changed = self.on_dir_watched_changed(dir);
        self.sync_watched_dirs();
        active_changed
    }
}

impl App for SpiralApp {
    type Message = Message;

    fn shows(&self) -> bool {
        false
    }

    fn update(&mut self, message: Message) {
        self.handle(message);
        self.sync_after_change();
    }

    fn update_changed(&mut self, message: Message) -> bool {
        match message {
            Message::Noop
            | Message::DragTab(_, _, DragPhase::Moved)
            | Message::DragSidebarItem(_, _, _, _, DragPhase::Moved) => false,
            Message::DesktopPlaceDrag(_, _, drag)
                if drag.phase == meridian_toolkit::DragPhase::Moved =>
            {
                false
            }
            Message::DesktopOn(output, inner) => self.update_desktop_on(output, *inner),
            Message::DesktopBehind(output, light) => self
                .desktop
                .as_mut()
                .is_some_and(|desktop| desktop.set_behind(output, light)),
            Message::DesktopSurfaceSized(output, width, height) => {
                let changed = self.on_desktop_surface_sized(output, width, height);
                if changed {
                    self.keep_desktop_places();
                }
                changed
            }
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
            Message::ActionPillClearanceChanged(wid, clearance) => {
                self.on_action_pill_clearance_changed(wid, clearance)
            }
            msg @ (Message::PaneScrolled(..)
            | Message::StripScrolled(..)
            | Message::StripColumnScrolled(..)) => {
                let _ = self.record_pane_scroll(msg);
                false
            }
            Message::DevicesChanged => {
                self.refresh_devices_async();
                false
            }
            Message::DevicesRefreshed(generation, devs) => {
                let changed = self.on_devices_refreshed(generation, devs);
                if changed {
                    self.keep_desktop_places();
                }
                changed
            }
            Message::TrashFullRefreshed(full) => {
                let changed = self.on_trash_full_refreshed(full);
                if changed {
                    self.keep_desktop_places();
                }
                changed
            }
            Message::ConnectDevicesChanged(devices) => self.on_connect_devices_changed(devices),
            Message::DesktopPlaceFacts(facts) => self.on_desktop_place_facts(facts),
            Message::ThumbnailsReady(batch) => self.on_thumbnails_ready(&batch),
            Message::TabOver(wid, before) => {
                let changed = self.on_tab_over(wid, before);
                if changed {
                    self.sync_after_change();
                }
                changed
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
                let changed = self.on_band_select(wid, pane_idx, band);
                if changed {
                    self.sync_after_change();
                }
                changed
            }
            Message::DirWatchedChanged(dir) => self.update_dir_watched(dir),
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

#[cfg(test)]
mod tests;
