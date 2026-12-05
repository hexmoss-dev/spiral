//! File manager UI built on `meridian-toolkit` (`Component` + `AppWindow`).

mod desktop;
pub mod details;
pub mod dialogs;
mod jobs;
pub mod preview;
pub mod sidebar;
pub mod state;
pub mod toolbar;
pub mod views;

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::tr;
use meridian_desktop::exec::{path_of_uri, uri_of_path};
use meridian_toolkit::{
    About, AppWindow, AppWindowMessage, Body, Component, Context, Display, DragPhase, DropAction,
    MenuItem, Modifiers, Page, Program, Sender, ShortcutSection, Subscription, Surface,
    WindowOptions,
};

use crate::config::{APP_ID, DESKTOP_APP_ID, VERSION};
use crate::dbus::file_manager1::{self, FileManager1Request};
use crate::desktop::positions::Place;
use crate::disks::{self, DiskDevice};
use crate::enums::{SortKey, ViewMode};
use crate::file_utils::{self, FileEntry};
use crate::location::Location;
use crate::ops::JobManager;
use crate::ops::{JobId, JobKind};
use crate::prefs::{DesktopPrefs, General, Views};
use crate::ui::state::{
    Choosing, ContextMenu, DiskPage, DropChoice, Dropped, Message, NamedPlace, PaneState, Pasting,
    SidebarDrag, SidebarSection, StripColumn, StripMenuTarget, TabDrag, TabState, ToastAction,
    ToastNotice, WindowDialog, WindowId, WindowKind, WindowState,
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

pub struct SpiralApp {
    sender: Sender<Message>,
    display: Option<Display>,
    next_win_id: u64,
    windows: Vec<WindowState>,
    devices: Rc<Vec<DiskDevice>>,
    trash_full: bool,
    jobs: JobManager,
    /// The questions file operations wait on, the first one on screen.
    asking: VecDeque<jobs::Asking>,
    /// The window each running job was started from.
    job_windows: HashMap<JobId, WindowId>,
    /// Takes finished jobs out of the list once they have been seen done.
    job_timer: Option<meridian_toolkit::Timer>,
    /// The URIs of the files cut to the clipboard, until they leave it.
    cut: Rc<HashSet<String>>,
    /// The desktop's displays and places, when this runs the desktop.
    desktop: Option<desktop::Desktop>,
    /// Counts the files previewed, in any window, so that what was loaded for one passed
    /// over is dropped.
    preview_generation: u64,
    props_generation: u64,
    /// Counts the folder reads begun, in any pane, so that a read's
    /// result goes to no other pane come to its place.
    folder_reads: u64,
    /// The tab dragged, while it is.
    tab_drag: Option<TabDrag>,
    /// The sidebar bookmark or tag row dragged, while it is.
    sidebar_drag: Option<SidebarDrag>,
    _fm1_task: Option<meridian_loop::Task>,
    _fm1_rx_task: Option<meridian_loop::Task>,
    _jobs_rx_task: Option<meridian_loop::Task>,
    _theme_watch: Option<meridian_loop::Source>,
}

/// Entry point for the `spiral` file manager binary.
pub fn run() -> ExitCode {
    Program::new(APP_ID)
        .name("Spiral")
        .on_arguments(|args| vec![Message::OpenArguments(args.to_vec())])
        .run_component(|sender, display| SpiralApp::new(sender, Some(display.clone())))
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
        display.on_outputs(move |outputs| told.send(Message::DesktopOutputs(outputs.to_vec())));
        app.desktop = Some(desktop::Desktop::new(
            id,
            display.outputs(),
            crate::desktop::displays::Displays::open(
                &crate::desktop::displays::Displays::default_path(),
            ),
            crate::desktop::positions::Positions::open(
                &crate::desktop::positions::Positions::default_path(),
            ),
        ));
        app.read_specials();
        app
    }

    /// Reads home, the trash and the drives the desktop shows off the main
    /// thread.
    fn read_specials(&self) {
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let (specials, facts) = blocking::unblock(|| {
                let specials = crate::desktop::specials::list();
                let facts = if crate::prefs::desktop().show_captions {
                    desktop::place_facts(&specials)
                } else {
                    HashMap::new()
                };
                (specials, facts)
            })
            .await;
            sender.send(Message::DesktopSpecials(specials, facts));
        })
        .detach();
    }

    fn started(sender: Sender<Message>, display: Option<Display>, file_manager: bool) -> Self {
        crate::sandbox::check();
        let thumbnails = sender.clone();
        crate::thumbnails::serve(Box::new(move |batch| {
            thumbnails.send(Message::ThumbnailsReady(batch));
        }));
        let redraw_icons = sender.clone();
        crate::custom_icon::serve_redraw(Box::new(move || {
            redraw_icons.send(Message::Noop);
        }));
        let theme_sender = sender.clone();
        let theme_watch = crate::custom_icon::watch_theme(move || {
            theme_sender.send(Message::Noop);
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

        let app = Self {
            sender,
            display,
            next_win_id: 1,
            windows: Vec::new(),
            devices,
            trash_full: false,
            jobs,
            asking: VecDeque::new(),
            job_windows: HashMap::new(),
            job_timer: None,
            cut: Rc::new(HashSet::new()),
            desktop: None,
            preview_generation: 0,
            props_generation: 0,
            folder_reads: 0,
            tab_drag: None,
            sidebar_drag: None,
            _fm1_task: fm1_task,
            _fm1_rx_task: fm1_rx_task,
            _jobs_rx_task: Some(jobs_rx_task),
            _theme_watch: theme_watch,
        };
        app.refresh_devices_async();
        app.refresh_trash_async();
        app
    }

    /// Build a headless instance for `AppDriver` tests (no D-Bus or Wayland display).
    #[cfg(test)]
    pub fn for_test(sender: Sender<Message>, start: Location) -> Self {
        let mut app = Self {
            sender,
            display: None,
            next_win_id: 1,
            windows: Vec::new(),
            devices: Rc::new(Vec::new()),
            trash_full: false,
            jobs: JobManager::new(),
            asking: VecDeque::new(),
            job_windows: HashMap::new(),
            job_timer: None,
            cut: Rc::new(HashSet::new()),
            desktop: None,
            preview_generation: 0,
            props_generation: 0,
            folder_reads: 0,
            tab_drag: None,
            sidebar_drag: None,
            _fm1_task: None,
            _fm1_rx_task: None,
            _jobs_rx_task: None,
            _theme_watch: None,
        };
        app.open_window(start);
        app
    }

    fn default_start_location() -> Location {
        if crate::prefs::start_at_computer() {
            Location::Computer
        } else {
            Location::home()
        }
    }

    pub(crate) fn about() -> About {
        About {
            icon: APP_ID.to_owned(),
            name: "Spiral".to_owned(),
            version: VERSION.to_owned(),
            developer: "sachesi".to_owned(),
            website: Some("https://github.com/sachesi/spiral".to_owned()),
            issues: Some("https://github.com/sachesi/spiral/issues".to_owned()),
            license: "GPL-3.0-or-later".to_owned(),
            copyright: String::new(),
            comments: String::new(),
            translators: String::new(),
        }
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
                    (tr!("grid-view"), vec!["<Control>1".into()]),
                    (tr!("list-view"), vec!["<Control>2".into()]),
                    (tr!("column-view"), vec!["<Control>3".into()]),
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
                    (tr!("move-to-trash"), vec!["Delete".into()]),
                    (tr!("delete-permanently"), vec!["<Shift>Delete".into()]),
                    (tr!("undo"), vec!["<Control>z".into()]),
                    (tr!("redo"), vec!["<Control><Shift>z".into()]),
                    (tr!("show-hidden-files"), vec!["<Control>h".into()]),
                    (tr!("invert-selection"), vec!["<Control><Shift>i".into()]),
                ],
            },
        ]
    }

    fn open_window(&mut self, start: Location) -> WindowId {
        self.open_window_as(start, WindowKind::Window)
    }

    fn open_window_as(&mut self, start: Location, kind: WindowKind) -> WindowId {
        let wp = crate::prefs::window();
        let mut tab = TabState::new(start);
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
        self.load_pane(id, 0, 0);
        if split {
            self.load_pane(id, 0, 1);
        }
        id
    }

    /// Opens a window of `kind` showing `tab` as it is.
    fn open_window_holding(&mut self, tab: TabState, kind: WindowKind) -> WindowId {
        let id = WindowId(self.next_win_id);
        self.next_win_id += 1;
        let wp = crate::prefs::window();
        let chrome = AppWindow::new(
            self.display.as_ref(),
            Self::about(),
            &self.sender,
            move |msg| Message::Chrome(id, msg),
        )
        .shortcuts(Self::shortcut_sections())
        .sidebar_hidden(!wp.sidebar_visible)
        .info_hidden(!wp.details_visible);
        let win = WindowState {
            id,
            kind,
            chrome,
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
        id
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
        }
        let Some(w) = self.win_mut(to_win) else {
            return false;
        };
        let to_at = to_at.min(w.tabs.len());
        w.tabs.insert(to_at, tab);
        w.active_tab = to_at;
        if !emptied {
            self.read_again_where_moved(from_win);
            self.refresh_details_metadata(from_win);
        }
        self.read_again_where_moved(to_win);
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
                let Some(from) = visible.iter().position(|loc| loc == &moved) else {
                    return;
                };
                let others: Vec<&Location> = visible.iter().filter(|loc| *loc != &moved).collect();
                let to = drag.at.min(others.len());
                if to == from {
                    return;
                }
                if let Some(before) = others.get(to) {
                    crate::bookmarks::move_to(&moved, Some((before, false)));
                } else if let Some(last) = others.last() {
                    crate::bookmarks::move_to(&moved, Some((last, true)));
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
                let Some(from) = visible.iter().position(|name| name == &drag.item) else {
                    return;
                };
                let others: Vec<&str> = visible
                    .iter()
                    .map(String::as_str)
                    .filter(|&name| name != drag.item)
                    .collect();
                let to = drag.at.min(others.len());
                if to == from {
                    return;
                }
                if let Some(&before) = others.get(to) {
                    crate::tags::move_to(&drag.item, Some((before, false)));
                } else if let Some(&last) = others.last() {
                    crate::tags::move_to(&drag.item, Some((last, true)));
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

    /// Moves the desktop's icons of the files named `names`, with the
    /// places chosen beside them, to where a drag let them go, `at`.
    fn move_desktop_icons(&mut self, names: Vec<String>, at: (f32, f32)) {
        let Some(mut desktop) = self.desktop.take() else {
            return;
        };
        let grabbed = desktop.grabbed.take();
        if let Some(w) = self.win(desktop.win)
            && let Some((from, grab)) = grabbed
            && let Some(to) = desktop.on.clone()
        {
            let mut moved: Vec<Place> = names.into_iter().map(Place::File).collect();
            moved.extend(
                (desktop.specials.iter())
                    .filter(|special| desktop.chosen.contains(&special.id))
                    .map(|special| Place::Special(special.id.clone())),
            );
            desktop.move_places(w.pane().visible_entries(), &moved, (&from, grab), (&to, at));
        }
        self.desktop = Some(desktop);
    }

    /// A drag over the empty desktop: the icons its band touches are
    /// chosen, and nothing else, until it is let go.
    fn band_desktop(&mut self, wid: WindowId, drag: meridian_toolkit::Drag) {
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
                let selection = &mut w.pane_mut().selection;
                selection.clear();
                for idx in files {
                    selection.press(idx, ctrl_held());
                }
            }
        }
        self.desktop = Some(desktop);
        self.refresh_details_metadata(wid);
    }

    /// Home, the trash or a drive dragged on the desktop: chosen as it is
    /// taken up, unless it was, and moved with what is chosen beside it
    /// as it is let go.
    fn drag_desktop_place(&mut self, wid: WindowId, id: String, drag: meridian_toolkit::Drag) {
        use meridian_toolkit::DragPhase;
        match drag.phase {
            DragPhase::Began => {
                self.close_menu(wid);
                let Some(desktop) = &mut self.desktop else {
                    return;
                };
                let alone = !desktop.chosen.contains(&id);
                if alone {
                    desktop.chosen = HashSet::from([id]);
                }
                desktop.grabbed =
                    (desktop.on.clone()).map(|on| (on, (drag.x - drag.dx, drag.y - drag.dy)));
                if alone && let Some(w) = self.win_mut(wid) {
                    w.pane_mut().selection.clear();
                }
            }
            DragPhase::Moved | DragPhase::Ended | DragPhase::Refused => {}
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
                pane.selection.clear();
            }
            let at = file.and_then(|name| {
                let entries = pane.visible_entries();
                let idx = entries.iter().position(|entry| entry.name == name)?;
                Some((idx, entries[idx].path.clone()))
            });
            if let Some((idx, path)) = at {
                if !pane.selection.is_chosen(idx) {
                    pane.selection.press(idx, ctrl_held());
                }
                pane.cursor = Some(path);
            }
        }
        self.refresh_details_metadata(wid);
    }

    /// Gives `path` the permissions `mode`, and Properties showing it the
    /// same; or tells that it could not.
    fn set_mode(&mut self, wid: WindowId, path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) = fs::set_permissions(path, fs::Permissions::from_mode(mode)) {
            tracing::warn!(
                "could not set the mode of {} to {mode:o}: {err}",
                path.display()
            );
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
        if let Some(w) = self.win_mut(id) {
            w.toast = Some(ToastNotice {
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
            pane.load_cancel.store(true, Ordering::Relaxed);
            pane.load_cancel = Arc::new(AtomicBool::new(false));
            pane.load_gen = read;
            pane.loading = true;
            pane.listed = false;
            pane.stopped = false;
            pane.error = None;
            (
                pane.location.clone(),
                pane.show_hidden,
                pane.sort_key,
                pane.sort_reversed,
                pane.load_gen,
                Arc::clone(&pane.load_cancel),
                // The folder shown read again stays as it is until it is in.
                pane.listed_at.as_ref() != Some(&pane.location),
            )
        };

        if location == Location::Computer {
            self.refresh_devices_async();
            if let Some(win) = self.win_mut(win_id)
                && let Some(pane) = win
                    .tabs
                    .get_mut(tab_idx)
                    .and_then(|t| t.panes.get_mut(pane_idx))
            {
                pane.loading = false;
                Rc::make_mut(&mut pane.entries).clear();
                pane.listed_at = Some(Location::Computer);
            }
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
                            let _ = found.send_blocking(std::mem::take(&mut held));
                            handed = Instant::now();
                        }
                    },
                );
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

    fn refresh_devices_async(&self) {
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let devs = disks::list_devices_async().await;
            sender.send(Message::DevicesRefreshed(devs));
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
            if win.chrome.is_info_hidden() {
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
                p.listed = true;
                p.listed_at = Some(p.location.clone());
                if p.pending_select.is_empty() {
                    p.pending_select = p.selected_paths();
                }
                // Files read again as they were keep the thumbnails they showed.
                p.carried = (Rc::make_mut(&mut p.entries).drain(..))
                    .filter(|e| !e.is_dir)
                    .filter_map(|e| {
                        let made = (crate::thumbnails::mtime_of(&e), e.size);
                        Some((e.path, (made.0, made.1, e.thumbnail?)))
                    })
                    .collect();
                p.pending_select.clone()
            };
            for e in entries.iter_mut().filter(|e| e.thumbnail.is_none()) {
                if let Some((mtime, size, thumb)) = p.carried.get(&e.path)
                    && (*mtime, *size) == (crate::thumbnails::mtime_of(e), e.size)
                {
                    e.thumbnail = Some(thumb.clone());
                }
            }
            let pane_entries = Rc::make_mut(&mut p.entries);
            pane_entries.extend(entries);
            if p.location.as_path().is_some() {
                let folders_first = crate::prefs::folders_first();
                file_utils::sort_entries(pane_entries, p.sort_key, p.sort_reversed, folders_first);
            }
            if !finished {
                p.relist_tree();
                p.select_read(&wanted);
                return Some(false);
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
            p.select_read(&wanted);
            p.reveal = false;
            let again = std::mem::take(&mut p.search_again);
            Some(again && w.active_tab == tab && w.tab().active_pane == pane)
        });
        if let Some(again) = listed {
            self.refresh_details_metadata(win);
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
        if let Some(w) = self.win_mut(win)
            && let Some(p) = w.tabs.get_mut(tab).and_then(|t| t.panes.get_mut(pane))
            && p.search_gen == generation
        {
            let kept = p.selected_paths();
            let results = Rc::make_mut(p.search_results.get_or_insert_with(|| Rc::new(Vec::new())));
            // A search going on from results brought back adds only what
            // they do not hold.
            let held: HashSet<PathBuf> = results.iter().map(|e| e.path.clone()).collect();
            results.extend(entries.into_iter().filter(|e| !held.contains(&e.path)));
            let folders_first = crate::prefs::folders_first();
            file_utils::sort_entries(results, p.sort_key, p.sort_reversed, folders_first);
            if finished {
                p.searching = false;
            }
            p.select_paths(&kept);
            // The first result is chosen until another is, so Return opens it.
            if p.selection.chosen().next().is_none() && !p.visible_entries().is_empty() {
                p.select_paths(&[p.visible_entries()[0].path.clone()]);
            }
        }
    }

    /// Takes out of the results a pane brought back what has gone since.
    fn prune_search(&self, win: WindowId, tab: usize, pane: usize) {
        let Some(results) = self
            .win(win)
            .and_then(|w| w.tabs.get(tab)?.panes.get(pane)?.search_results.as_ref())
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
        pane.stop_search();
        pane.search_cancel = Arc::new(AtomicBool::new(false));
        let mut query = pane.search.clone();
        query.show_hidden = pane.show_hidden;
        query.recursive = crate::prefs::recursive_search_for(&pane.location);
        if query.is_empty() {
            pane.search_results = None;
            return;
        }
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
        let cancel = Arc::clone(&pane.search_cancel);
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
        let mut to_reload = Vec::new();
        for win in &self.windows {
            for (ti, tab) in win.tabs.iter().enumerate() {
                for (pi, pane) in tab.panes.iter().enumerate().filter(|(_, p)| !p.stopped) {
                    let hit = match &pane.location {
                        Location::Path(p) => dirs
                            .iter()
                            .any(|d| d == p || d.parent() == Some(p.as_path())),
                        Location::Trash
                        | Location::Favorites
                        | Location::Recent
                        | Location::Tag(_) => true,
                        Location::Computer => false,
                    };
                    if hit {
                        to_reload.push((win.id, ti, pi));
                    }
                }
            }
        }
        for (wid, ti, pi) in to_reload {
            self.load_pane(wid, ti, pi);
        }
        let mut rereads = Vec::new();
        for win in &mut self.windows {
            for pane in win.tabs.iter_mut().flat_map(|t| &mut t.panes) {
                let columns = pane.strip.iter_mut().chain(&mut pane.strip_next);
                let shows = |c: &&mut StripColumn| {
                    (dirs.iter()).any(|d| *d == c.dir || d.parent() == Some(c.dir.as_path()))
                };
                // A column read again shows what it held until the new read comes.
                for column in columns.filter(|c| shows(c) && c.entries.is_some()) {
                    rereads.push((win.id, column.dir.clone(), pane.show_hidden));
                }
            }
        }
        for (wid, dir, hidden) in rereads {
            self.read_strip_column(wid, dir, hidden);
        }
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
        if entry.is_dir {
            self.navigate_pane(win_id, pane_idx, Location::Path(entry.path));
            return;
        }
        if entry.is_launchable_program() {
            self.run_program(win_id, entry);
            return;
        }
        if let Err(e) = file_utils::open_with_default(&entry.path) {
            self.toast(win_id, e, None);
        }
    }

    /// Runs `entry`, a program or a launcher; one not marked as a program yet is run
    /// once the user trusts it. A launcher is no exception: nothing downloaded, sent or
    /// unpacked comes marked, and a launcher among those runs whatever it names.
    fn run_program(&mut self, win_id: WindowId, entry: FileEntry) {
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
        let (is_desktop, folders): (bool, Vec<PathBuf>) = self
            .win_mut(wid)
            .map(|w| {
                w.context_menu = None;
                let folders = w
                    .pane()
                    .selected_entries()
                    .iter()
                    .filter(|e| e.is_dir)
                    .map(|e| e.path.clone())
                    .collect();
                (w.kind == WindowKind::Desktop, folders)
            })
            .unwrap_or_default();
        if is_desktop {
            for folder in folders {
                desktop::open_in_files(&Location::Path(folder));
            }
            return;
        }
        for folder in folders {
            let location = Some(Location::Path(folder));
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

    fn navigate_pane(&mut self, win_id: WindowId, pane_idx: usize, loc: Location) {
        if self
            .win(win_id)
            .is_some_and(|w| w.kind == WindowKind::Desktop)
        {
            desktop::open_in_files(&loc);
            return;
        }
        let Some(tab_idx) = self.win_mut(win_id).map(|w| {
            let ti = w.active_tab;
            if let Some(tab) = w.tabs.get_mut(ti)
                && let Some(pane) = tab.panes.get_mut(pane_idx)
            {
                pane.push_location(loc);
            }
            w.context_menu = None;
            ti
        }) else {
            return;
        };
        self.load_pane(win_id, tab_idx, pane_idx);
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
            if let Some(res) = &mut pane.search_results {
                file_utils::sort_entries(
                    Rc::make_mut(res).as_mut_slice(),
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

    fn watched_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = BTreeSet::new();
        for win in &self.windows {
            for tab in &win.tabs {
                for pane in &tab.panes {
                    if let Some(p) = pane.location.as_path() {
                        dirs.insert(p.to_path_buf());
                    }
                    let columns = pane.strip.iter().chain(&pane.strip_next);
                    dirs.extend(columns.map(|column| column.dir.clone()));
                }
            }
        }
        dirs.into_iter().collect()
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
    #[expect(clippy::too_many_lines, reason = "central component message dispatch")]
    fn handle(&mut self, message: Message) {
        match message {
            Message::Noop => {}
            Message::Chrome(wid, msg) => {
                let mut save_panels = false;
                let mut save_maximized = None;
                if let Some(w) = self.win_mut(wid) {
                    match &msg {
                        AppWindowMessage::Sidebar | AppWindowMessage::Info => {
                            save_panels = true;
                        }
                        AppWindowMessage::State(state) if w.kind == WindowKind::Window => {
                            if w.maximized != state.maximized {
                                w.maximized = state.maximized;
                                save_maximized = Some(state.maximized);
                            }
                        }
                        AppWindowMessage::Sized(width, height)
                            if w.kind == WindowKind::Window && !w.maximized =>
                        {
                            let width = width.round().max(0.0) as u32;
                            let height = height.round().max(0.0) as u32;
                            if width >= 360 && height >= 348 {
                                w.last_size = Some((width, height));
                            }
                        }
                        _ => {}
                    }
                    w.chrome.update(msg);
                    if save_panels {
                        let sb = !w.chrome.is_sidebar_hidden();
                        let info = !w.chrome.is_info_hidden();
                        crate::prefs::change_window(|wp| {
                            wp.sidebar_visible = sb;
                            wp.details_visible = info;
                        });
                    }
                }
                if let Some(maximized) = save_maximized {
                    crate::prefs::change_window(|wp| wp.maximized = maximized);
                }
                if save_panels {
                    self.refresh_details_metadata(wid);
                }
            }
            Message::CloseWindow(wid) => {
                self.persist_window_geometry(wid);
                self.windows.retain(|w| w.id != wid);
            }
            Message::Quit => {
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
                }
            }
            Message::NewWindow(loc) => {
                let target = loc.unwrap_or_else(Self::default_start_location);
                if self.desktop.is_some() {
                    desktop::open_in_files(&target);
                } else {
                    self.open_window(target);
                }
            }
            Message::OpenArguments(args) => {
                let cwd = std::env::current_dir().unwrap_or_else(|_| meridian_dirs::home());
                let cur = Location::Path(cwd);
                let locs: Vec<Location> = args
                    .iter()
                    .filter(|a| !a.starts_with('-'))
                    .filter_map(|a| Location::from_user_input(a, &cur))
                    .collect();
                if locs.is_empty() {
                    if self.windows.is_empty() {
                        self.open_window(Self::default_start_location());
                    }
                } else {
                    for loc in locs {
                        if let Location::Path(p) = &loc
                            && p.is_file()
                            && let Some(parent) = p.parent()
                        {
                            let wid = self.open_window(Location::Path(parent.to_path_buf()));
                            if let Some(w) = self.win_mut(wid) {
                                w.pane_mut().show_once_read(vec![p.clone()]);
                            }
                        } else {
                            self.open_window(loc);
                        }
                    }
                }
            }

            Message::NewTab(wid, loc) => {
                let target = loc.unwrap_or_else(|| {
                    self.win(wid)
                        .map(|w| w.pane().location.clone())
                        .unwrap_or_else(Self::default_start_location)
                });
                if self.win(wid).is_some_and(|w| w.kind == WindowKind::Desktop) {
                    desktop::open_in_files(&target);
                    return;
                }
                let Some(tab_idx) = self.win_mut(wid).map(|w| {
                    if matches!(w.dialog, Some(WindowDialog::TabOverview)) {
                        w.dialog = None;
                    }
                    w.tabs.push(TabState::new(target));
                    w.active_tab = w.tabs.len() - 1;
                    w.active_tab
                }) else {
                    return;
                };
                self.load_pane(wid, tab_idx, 0);
            }
            Message::OpenTabOverview(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                    w.dialog = Some(WindowDialog::TabOverview);
                }
            }
            Message::SelectTab(wid, idx) => {
                if let Some(w) = self.win_mut(wid)
                    && idx < w.tabs.len()
                {
                    w.active_tab = idx;
                    w.context_menu = None;
                    if matches!(w.dialog, Some(WindowDialog::TabOverview)) {
                        w.dialog = None;
                    }
                }
                self.refresh_details_metadata(wid);
            }
            Message::CloseTab(wid, idx) => {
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
                    self.windows.retain(|w| w.id != wid);
                }
            }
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
            Message::CopyLocation(wid, location) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                }
                let text = match location.as_path() {
                    Some(path) => path.display().to_string(),
                    None => location.to_uri(),
                };
                if let Some(display) = &self.display {
                    display.copy(text);
                }
            }
            Message::MoveTab(wid, index, right) => {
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
            Message::MoveTabToNewWindow(wid, index) => {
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
                    self.read_again_where_moved(id);
                }
            }
            Message::DragTab(wid, index, phase) => match phase {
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
                    }
                }
            },
            Message::TabOver(wid, before) => {
                let Some(mut drag) = self.tab_drag else {
                    return;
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
                }
            }
            Message::DetachTab => {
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
                    self.read_again_where_moved(id);
                    self.refresh_details_metadata(wid);
                    self.tab_drag = Some(TabDrag {
                        at: (id, 0),
                        detached: Some(id),
                        ..drag
                    });
                    self.sender.carry_window(("spiral-win", id.0));
                }
            }
            Message::CloseOtherTabs(wid, index) => {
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
            }
            Message::CloseActiveTab(wid) => {
                if let Some(active) = self.win(wid).map(|w| w.active_tab) {
                    self.update(Message::CloseTab(wid, active));
                }
            }
            Message::RestoreClosedTab(wid) => {
                if let Some(loc) = self.win_mut(wid).and_then(|w| w.closed_tabs.pop()) {
                    self.update(Message::NewTab(wid, Some(loc)));
                }
            }
            Message::ToggleSplitPane(wid) => {
                let load = self.win_mut(wid).and_then(|w| {
                    let ti = w.active_tab;
                    let tab = w.tab_mut();
                    if tab.panes.len() > 1 {
                        tab.panes.truncate(1);
                        tab.active_pane = 0;
                        crate::prefs::change_window(|wp| wp.split_view = false);
                        None
                    } else {
                        let loc = tab.panes[0].location.clone();
                        tab.panes.push(PaneState::new(loc));
                        tab.active_pane = 1;
                        crate::prefs::change_window(|wp| wp.split_view = true);
                        Some((ti, 1))
                    }
                });
                if let Some((ti, pi)) = load {
                    self.load_pane(wid, ti, pi);
                }
            }
            Message::FocusPane(wid, pane_idx) => {
                if let Some(w) = self.win_mut(wid) {
                    let tab = w.tab_mut();
                    if pane_idx < tab.panes.len() {
                        tab.active_pane = pane_idx;
                    }
                }
                self.refresh_details_metadata(wid);
            }
            Message::SplitSized(wid, width) => {
                if let Some(w) = self.win_mut(wid) {
                    w.tab_mut().split_width = width;
                }
            }
            Message::DragSplit(wid, drag) => {
                let Some(w) = self.win_mut(wid) else {
                    return;
                };
                let tab = w.tab_mut();
                match drag.phase {
                    DragPhase::Began => tab.split_drag_from = Some(tab.split_ratio),
                    DragPhase::Moved => {
                        let available = tab.split_width - 7.0;
                        if available > 0.0 {
                            let base = *tab.split_drag_from.get_or_insert(tab.split_ratio);
                            let min_ratio = (160.0 / available).clamp(0.15, 0.5);
                            let max_ratio = (1.0 - min_ratio).max(min_ratio);
                            tab.split_ratio =
                                (base + drag.dx / available).clamp(min_ratio, max_ratio);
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

            Message::Navigate(wid, pane_idx, loc) => {
                self.navigate_pane(wid, pane_idx, loc);
            }
            Message::GoBack(wid) if self.win(wid).is_some_and(|w| w.pane().search_open) => {
                self.update(Message::ClearSearch(wid));
            }
            Message::GoBack(wid) => {
                let load = self.win_mut(wid).and_then(|w| {
                    let ti = w.active_tab;
                    let pi = w.tab().active_pane;
                    let pane = w.pane_mut();
                    if pane.can_go_back() {
                        pane.leave();
                        pane.history_pos -= 1;
                        let target = pane.history[pane.history_pos].clone();
                        pane.switch_to(target);
                        pane.come_back();
                        Some((ti, pi))
                    } else {
                        None
                    }
                });
                if let Some((ti, pi)) = load {
                    self.load_pane(wid, ti, pi);
                    self.prune_search(wid, ti, pi);
                }
            }
            Message::GoForward(wid) => {
                let load = self.win_mut(wid).and_then(|w| {
                    let ti = w.active_tab;
                    let pi = w.tab().active_pane;
                    let pane = w.pane_mut();
                    if pane.can_go_forward() {
                        pane.leave();
                        pane.history_pos += 1;
                        let target = pane.history[pane.history_pos].clone();
                        pane.switch_to(target);
                        pane.come_back();
                        Some((ti, pi))
                    } else {
                        None
                    }
                });
                if let Some((ti, pi)) = load {
                    self.load_pane(wid, ti, pi);
                    self.prune_search(wid, ti, pi);
                }
            }
            Message::BackOrUp(wid) => {
                let back = self.win(wid).is_some_and(|w| w.pane().opened_from_search());
                self.update(if back {
                    Message::GoBack(wid)
                } else {
                    Message::GoUp(wid)
                });
            }
            Message::GoUp(wid) => {
                let parent = self
                    .win(wid)
                    .and_then(|w| w.pane().location.parent().map(|p| (w.tab().active_pane, p)));
                if let Some((pi, p)) = parent {
                    self.navigate_pane(wid, pi, p);
                }
            }
            Message::Reload(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    let pane = w.pane_mut();
                    pane.search_again = pane.search_open && !pane.search.is_empty();
                    if pane.search_again {
                        pane.search_results = Some(Rc::new(Vec::new()));
                    }
                }
                if let Some((ti, pi)) = self.win(wid).map(|w| (w.active_tab, w.tab().active_pane)) {
                    self.load_pane(wid, ti, pi);
                }
            }
            Message::StartEditLocation(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    let pane = w.pane_mut();
                    pane.search_open = false;
                    pane.location_editing = true;
                    pane.location_input = pane.location.editable_text();
                    pane.location_completion = None;
                }
                self.sender.focus("location-bar");
            }
            Message::EditLocationInput(wid, text) => {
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
            Message::LocationCompleted(wid, typed, suffix) => {
                if let Some(w) = self.win_mut(wid) {
                    let pane = w.pane_mut();
                    if pane.location_editing && pane.location_input == typed {
                        pane.location_completion = Some(suffix);
                    }
                }
            }
            Message::SubmitLocation(wid) => {
                let parsed = self.win_mut(wid).and_then(|w| {
                    let pi = w.tab().active_pane;
                    let pane = w.pane_mut();
                    pane.location_editing = false;
                    let current = pane.location.clone();
                    Location::from_user_input(&pane.location_input, &current).map(|l| (pi, l))
                });
                if let Some((pi, loc)) = parsed {
                    self.navigate_pane(wid, pi, loc);
                } else {
                    self.toast(wid, tr!("location-does-not-exist"), None);
                }
            }
            Message::CancelEditLocation(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.pane_mut().location_editing = false;
                }
            }
            Message::ToggleSearch(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    let pane = w.pane_mut();
                    pane.location_editing = false;
                    pane.search_open = !pane.search_open;
                    if pane.search_open {
                        self.sender.focus("search-bar");
                    } else {
                        pane.end_search();
                        pane.search.text.clear();
                    }
                }
            }
            Message::SearchInput(wid, text) => {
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
            Message::SearchKindChanged(wid, kind) => {
                if let Some(w) = self.win_mut(wid) {
                    w.pane_mut().search.kind = kind;
                }
                self.trigger_search(wid, false);
            }
            Message::SearchDateChanged(wid, date) => {
                if let Some(w) = self.win_mut(wid) {
                    w.pane_mut().search.date = date;
                }
                self.trigger_search(wid, false);
            }
            Message::SearchMatchChanged(wid, mode) => {
                if let Some(w) = self.win_mut(wid) {
                    w.pane_mut().search.match_mode = mode;
                }
                self.trigger_search(wid, false);
            }
            Message::ClearSearch(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    let pane = w.pane_mut();
                    pane.end_search();
                    pane.search_open = false;
                    pane.search = crate::search::SearchQuery::default();
                }
            }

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
                gone,
            } => {
                if let Some(p) = self
                    .win_mut(win)
                    .and_then(|w| w.tabs.get_mut(tab)?.panes.get_mut(pane))
                    && let Some(results) = p.search_results.as_ref()
                {
                    let kept = p.selected_paths();
                    let left: Vec<FileEntry> = (results.iter())
                        .filter(|e| !gone.contains(&e.path))
                        .cloned()
                        .collect();
                    p.search_results = Some(Rc::new(left));
                    p.select_paths(&kept);
                }
            }
            Message::Stop(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    let pane = w.pane_mut();
                    if pane.searching {
                        pane.stop_search();
                    } else if pane.loading {
                        pane.stop_listing();
                    }
                }
            }
            Message::ThumbnailsReady(batch) => {
                if batch.is_empty() {
                    return;
                }
                let by_path: HashMap<&Path, (u64, &PathBuf)> = batch
                    .iter()
                    .map(|(path, modified, thumb)| (path.as_path(), (*modified, thumb)))
                    .collect();
                let matches = |e: &FileEntry| -> Option<&PathBuf> {
                    if e.is_dir {
                        return None;
                    }
                    let &(modified, thumb) = by_path.get(e.path.as_path())?;
                    (crate::thumbnails::mtime_of(e) == modified).then_some(thumb)
                };
                let apply_rc = |rc: &mut Rc<Vec<FileEntry>>| {
                    if rc.iter().any(|e| matches(e).is_some()) {
                        for e in Rc::make_mut(rc) {
                            if let Some(thumb) = matches(e) {
                                e.thumbnail = Some(thumb.clone());
                            }
                        }
                    }
                };
                for w in &mut self.windows {
                    for tab in &mut w.tabs {
                        for pane in &mut tab.panes {
                            apply_rc(&mut pane.entries);
                            if let Some(results) = &mut pane.search_results {
                                apply_rc(results);
                            }
                            apply_rc(&mut pane.tree_rows);
                            for e in pane.expanded_children.values_mut().flatten() {
                                if let Some(thumb) = matches(e) {
                                    e.thumbnail = Some(thumb.clone());
                                }
                            }
                            for column in pane.strip.iter_mut().chain(&mut pane.strip_next) {
                                if let Some(entries) = &mut column.entries {
                                    apply_rc(entries);
                                }
                            }
                        }
                    }
                }
            }
            Message::DetailsFactsReady { win, path, facts } => {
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
            Message::DevicesRefreshed(devs) => {
                self.devices = Rc::new(devs);
                self.refresh_trash_async();
            }
            Message::TrashFullRefreshed(full) => {
                self.trash_full = full;
            }
            Message::DirWatchedChanged(dir) => {
                self.reload_panes_in(&[dir]);
            }

            Message::CycleViewMode(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    let pane = w.pane_mut();
                    if pane.location == Location::Computer {
                        pane.computer_list_mode = !pane.computer_list_mode;
                    } else {
                        pane.view_mode = pane.view_mode.next();
                        pane.unfold();
                        if crate::prefs::remember_view() {
                            crate::prefs::set_remembered_view(
                                &pane.location.to_uri(),
                                pane.view_mode,
                                pane.sort_key,
                                pane.sort_reversed,
                            );
                        }
                        crate::prefs::change_views(|v| v.view_mode = pane.view_mode);
                    }
                }
            }
            Message::SetViewMode(wid, mode) => {
                if let Some(w) = self.win_mut(wid) {
                    let pane = w.pane_mut();
                    if pane.location == Location::Computer {
                        match mode {
                            ViewMode::Grid => pane.computer_list_mode = false,
                            ViewMode::List => pane.computer_list_mode = true,
                            ViewMode::Columns => {}
                        }
                    } else {
                        pane.view_mode = mode;
                        pane.unfold();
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
            }
            Message::SetSort(wid, key, reversed) => {
                if let Some(w) = self.win_mut(wid) {
                    let pane = w.pane_mut();
                    pane.sort_key = key;
                    pane.sort_reversed = reversed;
                    w.context_menu = None;
                }
                self.resort_pane(wid);
            }
            Message::ToggleSortColumn(wid, key) => {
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
            Message::ToggleHidden(wid) => {
                if let Some((ti, pi)) = self.win_mut(wid).map(|w| {
                    let pane = w.pane_mut();
                    pane.show_hidden = !pane.show_hidden;
                    pane.strip.clear();
                    pane.strip_next = None;
                    let val = pane.show_hidden;
                    crate::prefs::change_views(|v| v.show_hidden = val);
                    w.context_menu = None;
                    (w.active_tab, w.tab().active_pane)
                }) {
                    self.load_pane(wid, ti, pi);
                }
            }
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
            Message::ZoomPane(wid, pane_idx, steps) => {
                if let Some(pane) = self
                    .win_mut(wid)
                    .and_then(|w| w.tab_mut().panes.get_mut(pane_idx))
                {
                    for _ in 0..steps.unsigned_abs() {
                        zoom_pane(pane, steps > 0);
                    }
                }
            }
            Message::ZoomReset(wid) => {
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
            Message::ToggleTreeDir(wid, pane_idx, dir) => {
                let read = self.win_mut(wid).and_then(|w| {
                    let pane = w.tab_mut().panes.get_mut(pane_idx)?;
                    if pane.expanded_dirs.remove(&dir) {
                        pane.unfold();
                        return None;
                    }
                    pane.expanded_dirs.insert(dir.clone());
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
            Message::UnfoldAtCursor(wid, pane_idx, unfold) => {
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
                self.update(next);
            }
            Message::TreeDirLoaded(wid, pane_idx, dir, entries) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(pane) = w.tab_mut().panes.get_mut(pane_idx)
                    && pane.expanded_dirs.contains(&dir)
                {
                    pane.expanded_children.insert(dir, entries);
                    pane.unfold();
                }
            }
            Message::NavigateChoosing(wid, pane_idx, location, path) => {
                self.navigate_pane(wid, pane_idx, location);
                if let Some(pane) = self
                    .win_mut(wid)
                    .and_then(|w| w.tab_mut().panes.get_mut(pane_idx))
                {
                    pane.show_once_read(vec![path]);
                }
            }
            Message::StripLoaded { win, dir, entries } => {
                if let Some(w) = self.win_mut(win) {
                    let shared = Rc::new(entries);
                    let panes = w.tabs.iter_mut().flat_map(|t| &mut t.panes);
                    let columns = panes.flat_map(|p| p.strip.iter_mut().chain(&mut p.strip_next));
                    for column in columns.filter(|c| c.dir == dir) {
                        column.entries = Some(Rc::clone(&shared));
                    }
                }
            }
            Message::StripNextDue(wid, dir) => {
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

            Message::ItemClick(wid, pane_idx, idx, mods) => {
                let single_click = crate::prefs::single_click();
                let mut activate: Option<FileEntry> = None;
                let ctrl = Modifiers {
                    control: true,
                    ..Modifiers::default()
                };
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                    let tab = w.tab_mut();
                    tab.active_pane = pane_idx;
                    let pane = tab.pane_mut();
                    pane.cursor = pane
                        .visible_entries()
                        .get(idx)
                        .map(|entry| entry.path.clone());
                    if pane.selection_mode {
                        pane.selection.press(idx, ctrl);
                    } else if mods.control || mods.shift {
                        pane.selection.press(idx, mods);
                    } else {
                        let now = Instant::now();
                        let is_double = pane.last_click.is_some_and(|(last_idx, at)| {
                            last_idx == idx && now.duration_since(at).as_millis() <= DOUBLE_CLICK_MS
                        });
                        pane.selection.press(idx, Modifiers::default());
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
            Message::BandSelect(wid, pane_idx, band) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                    let tab = w.tab_mut();
                    tab.active_pane = pane_idx;
                    let pane = tab.pane_mut();
                    let base = pane.band_base.get_or_insert_with(|| pane.selection.clone());
                    let mut selection = base.clone();
                    selection.band(band.cells, band.keys);
                    pane.selection = selection;
                    if band.ended {
                        pane.band_base = None;
                    }
                }
                self.refresh_details_metadata(wid);
            }
            Message::ColumnResize(wid, pane_idx, key, width, resize) => {
                if let Some(w) = self.win_mut(wid) {
                    let tab = w.tab_mut();
                    tab.active_pane = pane_idx;
                    let pane = tab.pane_mut();
                    let from = *pane.resized_from.get_or_insert(width);
                    pane.column_widths
                        .insert(key, (from + resize.wider).max(COLUMN_LEAST));
                    if resize.ended {
                        pane.resized_from = None;
                    }
                }
            }
            Message::Step(wid, pane_idx, to, keys) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                    let tab = w.tab_mut();
                    tab.active_pane = pane_idx;
                    let pane = tab.pane_mut();
                    pane.cursor = pane
                        .visible_entries()
                        .get(to)
                        .map(|entry| entry.path.clone());
                    pane.stepped += 1;
                    // Ctrl alone moves the cursor and leaves the selection.
                    if keys.shift || !keys.control {
                        pane.selection.press(to, keys);
                    }
                }
                self.refresh_details_metadata(wid);
            }
            Message::ToggleCursor(wid) => {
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
                        pane.selection.press(at, ctrl);
                    }
                }
                self.refresh_details_metadata(wid);
            }
            Message::TypeToSearch(wid, typed) => {
                let Some(w) = self.win_mut(wid) else {
                    return;
                };
                let pane = w.pane_mut();
                if !pane.location.is_local() {
                    return;
                }
                pane.location_editing = false;
                pane.search_open = true;
                pane.search.text.push_str(&typed);
                self.sender.focus_typing("search-bar");
                self.trigger_search(wid, false);
            }
            Message::ItemActivate(wid, pane_idx, idx) => {
                let entry = self
                    .win(wid)
                    .and_then(|w| w.tab().panes.get(pane_idx))
                    .and_then(|p| p.visible_entries().get(idx).cloned());
                if let Some(entry) = entry {
                    self.activate_entry(wid, pane_idx, entry);
                }
            }
            Message::SelectAll(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    let pane = w.pane_mut();
                    let entries = pane.visible_entries();
                    let n = entries.len();
                    let first = entries.first().map(|e| e.path.clone());
                    pane.selection.all(n);
                    if pane.cursor.is_none() {
                        pane.cursor = first;
                    }
                    w.context_menu = None;
                }
                self.refresh_details_metadata(wid);
            }
            Message::InvertSelection(wid) => {
                let ctrl = Modifiers {
                    control: true,
                    ..Modifiers::default()
                };
                if let Some(w) = self.win_mut(wid) {
                    let pane = w.pane_mut();
                    let n = pane.visible_entries().len();
                    for i in 0..n {
                        pane.selection.press(i, ctrl);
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
            Message::ClearSelection(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.pane_mut().selection.clear();
                    w.pane_mut().selection_mode = false;
                }
                self.refresh_details_metadata(wid);
            }
            Message::EnterSelectionMode(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                    if w.kind != WindowKind::Desktop {
                        w.pane_mut().selection_mode = true;
                    }
                }
            }
            Message::ExitSelectionMode(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    let pane = w.pane_mut();
                    pane.selection_mode = false;
                    pane.selection.clear();
                }
            }
            Message::OpenSelected(wid) => {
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

            Message::OpenItemMenu(wid, pane_idx, idx, at, by_finger) => {
                if let Some(w) = self.win_mut(wid) {
                    w.tab_mut().active_pane = pane_idx;
                    let pane = w.pane_mut();
                    if !pane.selection.is_chosen(idx) {
                        pane.selection.press(idx, Modifiers::default());
                    }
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
            Message::OpenBgMenu(wid, pane_idx, at) => {
                if let Some(w) = self.win_mut(wid) {
                    w.tab_mut().active_pane = pane_idx;
                    if w.pane().location != Location::Computer {
                        let dir = w.pane().location.as_path().map(Path::to_path_buf);
                        w.context_menu = Some(ContextMenu::Background { at, dir });
                    }
                }
            }
            Message::OpenStripMenu(target) => {
                self.open_strip_menu(*target);
            }
            Message::OpenSidebarPlaceMenu(target) => {
                let target = *target;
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
            Message::OpenSidebarEmptyMenu(wid, at) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = Some(ContextMenu::SidebarEmpty { at });
                }
            }
            Message::OpenComputerTileMenu(wid, device, is_hidden, at) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = Some(ContextMenu::ComputerTile {
                        at,
                        device: *device,
                        is_hidden,
                    });
                }
            }
            Message::EditLeftOut(wid, out) => {
                if let Some(w) = self.win_mut(wid) {
                    w.edit_left_out = out;
                }
            }
            Message::DismissMenu(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                }
            }

            Message::CopySelected(wid) | Message::CutSelected(wid) => {
                let cut = matches!(message, Message::CutSelected(_));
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
            Message::Paste(wid) => self.read_clipboard(wid, Pasting::Here),
            Message::PasteInto(wid, folder) => self.read_clipboard(wid, Pasting::Into(folder)),
            Message::PasteLinks(wid) => self.read_clipboard(wid, Pasting::Links),
            Message::ClipboardFilesReady(wid, pasting, Some(clip)) => {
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
            Message::ClipboardFilesReady(wid, pasting, None) => {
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
            Message::ClipboardImageReady(wid, parent, image) => match image {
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
            },
            Message::ClipboardFilesLost => {
                if !self.cut.is_empty() {
                    self.cut = Rc::new(HashSet::new());
                }
            }
            Message::TransferToOtherPane(wid, is_move) => {
                let Some((dest, sources)) = self.win_mut(wid).and_then(|w| {
                    w.context_menu = None;
                    let tab = w.tab();
                    let other = tab.panes.get(1 - tab.active_pane.min(1))?;
                    let dest = other.location.as_path()?.to_path_buf();
                    Some((dest, w.pane().selected_paths()))
                }) else {
                    return;
                };
                let pairs: Vec<(PathBuf, PathBuf)> =
                    sources.into_iter().map(|s| (s, dest.clone())).collect();
                if !pairs.is_empty() {
                    self.start_job(wid, JobKind::Transfer { pairs, is_move });
                }
            }
            Message::OpenInNewTabs(wid) => self.open_selected_folders(wid, false),
            Message::OpenInNewWindows(wid) => self.open_selected_folders(wid, true),
            Message::OpenItemLocation(wid, new_tab) => {
                let Some(file) = self.win_mut(wid).and_then(|w| {
                    w.context_menu = None;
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
                    let Some(tab_idx) = self.win_mut(wid).map(|w| {
                        let mut tab = TabState::new(Location::Path(folder));
                        tab.pane_mut().show_once_read(vec![file]);
                        w.tabs.push(tab);
                        w.active_tab = w.tabs.len() - 1;
                        w.active_tab
                    }) else {
                        return;
                    };
                    self.load_pane(wid, tab_idx, 0);
                } else {
                    let pane_idx = self.win(wid).map_or(0, |w| w.tab().active_pane);
                    if let Some(w) = self.win_mut(wid) {
                        w.pane_mut().show_once_read(vec![file]);
                    }
                    self.navigate_pane(wid, pane_idx, Location::Path(folder));
                }
            }
            Message::RunSelected(wid) => {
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
            Message::SetStarred(wid, paths, starred) => {
                for path in &paths {
                    crate::starred::set_starred(path, starred);
                }
                for w in &mut self.windows {
                    w.context_menu = None;
                    for tab in &mut w.tabs {
                        for pane in &mut tab.panes {
                            let mark = |rc: &mut Rc<Vec<FileEntry>>| {
                                if rc.iter().any(|e| paths.contains(&e.path)) {
                                    for e in Rc::make_mut(rc) {
                                        if paths.contains(&e.path) {
                                            e.is_starred = starred;
                                        }
                                    }
                                }
                            };
                            mark(&mut pane.entries);
                            mark(&mut pane.tree_rows);
                            if let Some(results) = &mut pane.search_results {
                                mark(results);
                            }
                            for e in pane.expanded_children.values_mut().flatten() {
                                if paths.contains(&e.path) {
                                    e.is_starred = starred;
                                }
                            }
                        }
                    }
                }
                if self
                    .win(wid)
                    .is_some_and(|w| w.pane().location == Location::Favorites)
                {
                    self.reload_panes_in(&[]);
                }
            }
            Message::OpenNewFolderWithSelection(wid) => {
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
            Message::TrashSelected(wid) => {
                let paths = self
                    .win_mut(wid)
                    .map(|w| {
                        w.context_menu = None;
                        w.pane().selected_paths()
                    })
                    .unwrap_or_default();
                if !paths.is_empty() {
                    self.start_job(wid, JobKind::Trash { files: paths });
                }
            }
            Message::RestoreSelected(wid) => {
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
            Message::AskDeleteSelected(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                    let paths = w.pane().selected_paths();
                    if !paths.is_empty() {
                        w.dialog = Some(WindowDialog::ConfirmDelete { paths });
                    }
                }
            }
            Message::ConfirmDelete(wid) => {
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
            Message::AskEmptyTrash(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.dialog = Some(WindowDialog::ConfirmEmptyTrash);
                }
            }
            Message::ConfirmEmptyTrash(wid) => {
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
            Message::CreateLink(wid) => {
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
            Message::OpenTerminal(wid, dir) => {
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
            Message::ToggleStar(wid, path) => {
                let now_starred = crate::starred::toggle(&path);
                for w in &mut self.windows {
                    w.context_menu = None;
                    for tab in &mut w.tabs {
                        for pane in &mut tab.panes {
                            let mark = |rc: &mut Rc<Vec<FileEntry>>| {
                                if rc.iter().any(|e| e.path == path) {
                                    for e in Rc::make_mut(rc) {
                                        if e.path == path {
                                            e.is_starred = now_starred;
                                        }
                                    }
                                }
                            };
                            mark(&mut pane.entries);
                            mark(&mut pane.tree_rows);
                            if let Some(results) = &mut pane.search_results {
                                mark(results);
                            }
                            for e in pane.expanded_children.values_mut().flatten() {
                                if e.path == path {
                                    e.is_starred = now_starred;
                                }
                            }
                        }
                    }
                }
                if self
                    .win(wid)
                    .is_some_and(|w| w.pane().location == Location::Favorites)
                {
                    self.reload_panes_in(&[]);
                }
            }
            Message::PickIcon(wid, folder) => {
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
            Message::SetIcon(wid, folder, picture) => {
                let sender = self.sender.clone();
                meridian_loop::Task::start(async move {
                    let (folder, set) = blocking::unblock(move || {
                        let set = crate::custom_icon::set(&folder, picture.as_deref());
                        if let Err(error) = &set {
                            tracing::warn!(
                                "could not set the icon of {}: {error}",
                                folder.display()
                            );
                        }
                        (folder, set.is_ok())
                    })
                    .await;
                    sender.send(Message::IconSet(wid, folder, set));
                })
                .detach();
            }
            Message::IconSet(wid, folder, set) => {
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
            Message::AddBookmark(wid, loc) => {
                crate::bookmarks::add(&loc);
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                }
            }
            Message::MoveBookmark(moved, anchor, after) => {
                crate::bookmarks::move_to(&moved, Some((&anchor, after)));
            }
            Message::MoveTag(moved, anchor, after) => {
                crate::tags::move_to(&moved, Some((&anchor, after)));
            }
            Message::DragSidebarItem(wid, section, item, index, phase) => match phase {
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
            },
            Message::SidebarItemOver(wid, section, before) => {
                if let Some(drag) = self
                    .sidebar_drag
                    .as_mut()
                    .filter(|d| d.win == wid && d.section == section)
                {
                    let to = if before > drag.at { before - 1 } else { before };
                    if to != drag.at {
                        drag.at = to;
                    }
                }
            }
            Message::DropSidebarItem(wid, section, slot, fallback) => {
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
            Message::BookmarkFolders(wid, paths) => {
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
            Message::RemoveBookmark(wid, loc) => {
                crate::bookmarks::remove(&loc);
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                }
            }
            Message::ExtractSelected(wid) => {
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
            Message::RunDropIn(wid, entry, paths) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                }
                file_utils::open_with_entry(*entry, paths);
            }
            Message::CreateFromTemplate(wid, template) => {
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
            Message::DropFiles(dropped) => {
                let Dropped {
                    win: wid,
                    dest,
                    uris,
                    action,
                    at,
                } = *dropped;
                if self
                    .desktop
                    .as_ref()
                    .is_some_and(|desktop| desktop.win == wid)
                    && let Location::Path(dir) = &dest
                    && self.win(wid).and_then(|w| w.pane().location.as_path())
                        == Some(dir.as_path())
                {
                    let own: Vec<String> = uris
                        .iter()
                        .filter_map(|uri| path_of_uri(uri))
                        .filter(|path| path.parent() == Some(dir.as_path()))
                        .filter_map(|path| Some(path.file_name()?.to_string_lossy().into_owned()))
                        .collect();
                    if !own.is_empty() {
                        self.move_desktop_icons(own, at);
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
                let files = uris.iter().filter_map(|u| path_of_uri(u));
                match dest {
                    // Trashed whichever way they were dragged.
                    Location::Trash => {
                        let files: Vec<PathBuf> = files.collect();
                        if !files.is_empty() {
                            self.start_job(wid, JobKind::Trash { files });
                        }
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
                                if let Some(w) = self.win_mut(wid) {
                                    w.context_menu = Some(ContextMenu::Drop { at, dest, sources });
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Message::DropAs(wid, dest, sources, choice) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                }
                self.drop_as(wid, dest, sources, choice);
            }
            Message::Undo(wid) => self.undo(wid),
            Message::Redo(wid) => self.redo(wid),

            Message::HideSidebarPlace(wid, key, hide) => {
                crate::prefs::set_place_hidden(&key, hide);
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                }
            }
            Message::ToggleSidebarShowHidden(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.sidebar_show_hidden = !w.sidebar_show_hidden;
                    w.context_menu = None;
                }
            }
            Message::HideComputerPlace(wid, key, hide) => {
                crate::prefs::set_hidden_on_computer(&key, hide);
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                }
            }
            Message::ToggleComputerShowHidden(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.pane_mut().computer_show_hidden = !w.pane().computer_show_hidden;
                }
            }
            Message::ActivateDevice(wid, dev) => {
                let dev = *dev;
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                }
                if let Some(mp) = dev.mount_point {
                    let pi = self.win(wid).map_or(0, |w| w.tab().active_pane);
                    self.navigate_pane(wid, pi, Location::Path(mp));
                } else if dev.is_encrypted {
                    if let Some(obj) = dev.object_path
                        && let Some(w) = self.win_mut(wid)
                    {
                        w.dialog = Some(WindowDialog::UnlockDevice {
                            object_path: obj,
                            name: dev.name,
                            passphrase: meridian_toolkit::Secret::default(),
                        });
                    }
                } else if let Some(obj) = dev.object_path {
                    let sender = self.sender.clone();
                    meridian_loop::Task::start(async move {
                        let res = disks::mount_device(&obj).await;
                        sender.send(Message::DeviceMounted(wid, res));
                    })
                    .detach();
                }
            }
            Message::EjectDevice(wid, dev) => {
                let dev = *dev;
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                }
                let sender = self.sender.clone();
                meridian_loop::Task::start(async move {
                    let res = disks::unmount_device(&dev).await;
                    sender.send(Message::DeviceUnmounted(wid, res));
                })
                .detach();
            }
            Message::DeviceMounted(wid, res) => {
                self.refresh_devices_async();
                match res {
                    Ok(mp) => {
                        let pi = self.win(wid).map_or(0, |w| w.tab().active_pane);
                        self.navigate_pane(wid, pi, Location::Path(mp));
                    }
                    Err(e) => self.toast(wid, e, None),
                }
            }
            Message::DeviceUnmounted(wid, res) => {
                self.refresh_devices_async();
                match res {
                    Ok(()) => self.toast(wid, tr!("drive-ejected"), None),
                    Err(e) => self.toast(wid, e, None),
                }
            }
            Message::DeviceUnlocked(wid, _obj, res) => match res {
                Ok(cleartext) => {
                    let sender = self.sender.clone();
                    meridian_loop::Task::start(async move {
                        let res = disks::mount_device(&cleartext).await;
                        sender.send(Message::DeviceMounted(wid, res));
                    })
                    .detach();
                }
                Err(e) => self.toast(wid, e, None),
            },

            Message::OpenPreferences(wid) => self.handle(Message::OpenPreferencesAt(wid, 0)),
            Message::OpenPreferencesAt(wid, page) => {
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
                        terminals,
                        displays,
                    });
                }
            }
            Message::SetPreferencesPage(wid, page) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::Preferences { page: slot, .. }) = &mut w.dialog
                {
                    *slot = page;
                }
            }
            Message::OpenProperties(wid, explicit) => {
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
                    return;
                }
                let entry = explicit.map(|e| *e).or_else(|| {
                    let w = self.win(wid)?;
                    w.pane()
                        .selected_entries()
                        .first()
                        .copied()
                        .cloned()
                        .or_else(|| {
                            w.pane()
                                .location
                                .as_path()
                                .and_then(|p| file_utils::inspect_path(p, false))
                        })
                });
                let Some(entry) = entry else {
                    return;
                };
                self.props_generation += 1;
                let summary_gen = self.props_generation;
                let is_dir = entry.is_dir;
                let path = entry.path.clone();
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                    w.dialog = Some(WindowDialog::Properties {
                        mode: entry.mode,
                        entry: entry.clone(),
                        page: 0,
                        facts: None,
                        dir_summary: None,
                        enclosed: None,
                        disk: is_dir.then_some(DiskPage::Reading),
                        summary_gen,
                    });
                }
                let sender = self.sender.clone();
                if is_dir {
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
            Message::SetPropertiesPage(wid, page) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::Properties { page: slot, .. }) = &mut w.dialog
                {
                    *slot = page;
                }
            }
            Message::PropertiesDiskReady(wid, path, facts) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::Properties { entry, disk, .. }) = &mut w.dialog
                    && entry.path == path
                {
                    *disk = Some(
                        facts.map_or(DiskPage::Unknown, |facts| DiskPage::Read(Arc::new(facts))),
                    );
                }
            }
            Message::OpenInDisks(device) => {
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
            Message::PropertiesSummaryReady(wid, generation, bytes, count) => {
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
            Message::RevealFromProperties(wid, dir, select) => {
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
            Message::ToggleExecutableBit(wid, path) => {
                if let Ok(meta) = fs::metadata(&path) {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = meta.permissions().mode();
                    let next = if (mode & 0o111) != 0 {
                        mode & !0o111
                    } else {
                        mode | ((mode & 0o444) >> 2) | 0o100
                    };
                    self.set_mode(wid, &path, next);
                }
            }
            Message::SetAccessLevel(wid, shift, level) => {
                if let Some(w) = self.win(wid)
                    && let Some(WindowDialog::Properties { entry, mode, .. }) = &w.dialog
                {
                    let next = file_utils::with_access_level(*mode, shift, level, entry.is_dir);
                    let path = entry.path.clone();
                    self.set_mode(wid, &path, next);
                }
            }
            Message::OpenEnclosedAccess(wid) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::Properties { enclosed, .. }) = &mut w.dialog
                {
                    *enclosed = Some([[0; 3]; 2]);
                }
            }
            Message::SetEnclosedAccess(wid, folders, class, choice) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::Properties {
                        enclosed: Some(picked),
                        ..
                    }) = &mut w.dialog
                {
                    picked[usize::from(folders)][class] = choice;
                }
            }
            Message::DismissEnclosedAccess(wid) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::Properties { enclosed, .. }) = &mut w.dialog
                {
                    *enclosed = None;
                }
            }
            Message::ConfirmEnclosedAccess(wid) => {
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
            Message::OpenPreview(wid) => {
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
                let Some(entry) = self
                    .win(wid)
                    .and_then(|w| w.pane().selected_entries().first().copied().cloned())
                else {
                    return;
                };
                if entry.is_dir {
                    return;
                }
                self.preview_generation += 1;
                let generation = self.preview_generation;
                if let Some(w) = self.win_mut(wid) {
                    w.dialog = Some(WindowDialog::Preview(preview::Preview::of(
                        entry, generation,
                    )));
                }
                self.update(Message::PreviewSettled(wid, generation));
                let sender = self.sender.clone();
                meridian_loop::Task::start(async move {
                    meridian_loop::sleep(preview::REVEAL_DELAY).await;
                    sender.send(Message::PreviewReveal(wid, generation));
                })
                .detach();
            }
            Message::PreviewStep(wid, delta) => {
                self.preview_generation += 1;
                let generation = self.preview_generation;
                let Some(w) = self.win_mut(wid) else {
                    return;
                };
                let Some(WindowDialog::Preview(shown)) = &w.dialog else {
                    return;
                };
                let pane = w.pane();
                let Some(next) =
                    preview::stepped(pane.visible_entries(), &shown.entry.path, delta).cloned()
                else {
                    return;
                };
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
            Message::PreviewSettled(wid, generation) => {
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
            Message::PreviewLoaded {
                win,
                generation,
                shown,
            } => {
                if let Some(w) = self.win_mut(win)
                    && let Some(WindowDialog::Preview(preview)) = &mut w.dialog
                    && preview.generation == generation
                {
                    preview.shown = shown;
                    preview.loading = false;
                    self.read_preview_picture(win);
                }
            }
            Message::PreviewReveal(wid, generation) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::Preview(preview)) = &mut w.dialog
                    && preview.generation == generation
                {
                    preview.revealed = true;
                }
            }
            Message::PreviewPictureRead {
                win,
                generation,
                path,
            } => {
                if let Some(w) = self.win_mut(win)
                    && let Some(WindowDialog::Preview(preview)) = &mut w.dialog
                    && preview.generation == generation
                    && preview.to_read().as_ref() == Some(&path)
                {
                    preview.picture_read = true;
                    preview.revealed = true;
                }
            }
            Message::PreviewOpen(wid) => {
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
            Message::PreviewPage(wid, delta) => {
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
            Message::PreviewPageDrawn {
                win,
                generation,
                page,
                drawn,
            } => {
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
            Message::PreviewZoom(wid, step) => {
                if let Some(w) = self.win_mut(wid) {
                    let room = preview::room(w.chrome.size());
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
            Message::PreviewZoomToggle(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    let room = preview::room(w.chrome.size());
                    if let Some(WindowDialog::Preview(preview)) = &mut w.dialog {
                        preview.zoom = preview.toggled(preview.shape(room));
                        preview.pan = (0.0, 0.0);
                    }
                }
            }
            Message::PreviewPinch(wid, pinch) => {
                if let Some(w) = self.win_mut(wid) {
                    let size = w.chrome.size();
                    let room = preview::room(size);
                    if let Some(WindowDialog::Preview(preview)) = &mut w.dialog {
                        let shape = preview.shape(room);
                        preview.pinch(pinch, shape, size);
                    }
                }
            }
            Message::PreviewScroll(wid, delta) => {
                if let Some(w) = self.win_mut(wid) {
                    let room = preview::room(w.chrome.size());
                    if let Some(WindowDialog::Preview(preview)) = &mut w.dialog {
                        let shape = preview.shape(room);
                        preview.scroll(delta, shape);
                    }
                }
            }
            Message::PreviewPan(wid, drag) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::Preview(preview)) = &mut w.dialog
                {
                    preview::panned(preview, drag);
                }
            }
            Message::PreviewVideo(wid, event) => {
                if let Some(w) = self.win(wid)
                    && let Some(WindowDialog::Preview(preview)) = &w.dialog
                    && let Some(video) = &preview.video
                {
                    video.apply(event);
                }
            }
            Message::PreviewVideoTick(wid, generation) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::Preview(preview)) = &mut w.dialog
                    && preview.generation == generation
                {
                    preview.video_tick = preview.video_tick.wrapping_add(1);
                }
            }

            Message::OpenNewFolder(wid) => {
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
            Message::NewFolderInput(wid, name) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::NewFolder { name: slot, .. }) = &mut w.dialog
                {
                    *slot = name;
                }
            }
            Message::ConfirmNewFolder(wid) => {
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
            Message::OpenNewFile(wid) => {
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
            Message::NewFileInput(wid, name) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::NewFile { name: slot, .. }) = &mut w.dialog
                {
                    *slot = name;
                }
            }
            Message::ConfirmNewFile(wid) => {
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
            Message::OpenRename(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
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
            Message::RenameInput(wid, name) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::Rename { name: slot, .. }) = &mut w.dialog
                {
                    *slot = name;
                }
            }
            Message::ConfirmRename(wid) => {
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
            Message::BatchRenameMode(wid, m) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::BatchRename { mode, .. }) = &mut w.dialog
                {
                    *mode = m;
                }
            }
            Message::BatchRenameFind(wid, s) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::BatchRename { find, .. }) = &mut w.dialog
                {
                    *find = s;
                }
            }
            Message::BatchRenameReplace(wid, s) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::BatchRename { replace, .. }) = &mut w.dialog
                {
                    *replace = s;
                }
            }
            Message::BatchRenameAdd(wid, s) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::BatchRename { add_text, .. }) = &mut w.dialog
                {
                    *add_text = s;
                }
            }
            Message::BatchRenameAtEnd(wid, v) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::BatchRename { at_end, .. }) = &mut w.dialog
                {
                    *at_end = v;
                }
            }
            Message::BatchRenamePrefix(wid, s) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::BatchRename { prefix, .. }) = &mut w.dialog
                {
                    *prefix = s;
                }
            }
            Message::BatchRenameStart(wid, v) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::BatchRename { start, .. }) = &mut w.dialog
                {
                    *start = v.max(0.0) as u32;
                }
            }
            Message::BatchRenamePad(wid, v) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::BatchRename { pad, .. }) = &mut w.dialog
                {
                    *pad = v.clamp(1.0, 6.0) as usize;
                }
            }
            Message::ConfirmBatchRename(wid) => {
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
                    let renames: Vec<(PathBuf, String)> = entries
                        .into_iter()
                        .zip(pairs)
                        .filter(|(entry, (_, new_name))| {
                            *new_name != entry.name && !new_name.contains('/')
                        })
                        .map(|(entry, (_, new_name))| (entry.path, new_name))
                        .collect();
                    if !renames.is_empty() {
                        self.start_job(wid, JobKind::Rename { renames });
                    }
                }
            }

            Message::OpenCompress(wid) => {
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
                                .unwrap_or_else(|| "Archive".to_owned())
                        } else {
                            "Archive".to_owned()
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
            Message::CompressName(wid, name) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::Compress { name: slot, .. }) = &mut w.dialog
                {
                    *slot = name;
                }
            }
            Message::CompressFormat(wid, idx) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::Compress { format_idx, .. }) = &mut w.dialog
                {
                    *format_idx = idx;
                }
            }
            Message::ConfirmCompress(wid) => {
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

            Message::OpenFolderChooser(wid, purpose) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                    let sources = w.pane().selected_paths();
                    if !sources.is_empty() {
                        let current = w
                            .pane()
                            .location
                            .as_path()
                            .map(Path::to_path_buf)
                            .unwrap_or_else(meridian_dirs::home);
                        let listing = crate::folder::load(
                            &Location::Path(current.clone()),
                            false,
                            SortKey::Name,
                            false,
                        );
                        w.dialog = Some(WindowDialog::FolderChooser {
                            purpose,
                            sources,
                            current,
                            entries: listing.entries,
                            selected: None,
                        });
                    }
                }
            }
            Message::FolderChooserOpen(wid, dir) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::FolderChooser {
                        current,
                        entries,
                        selected,
                        ..
                    }) = &mut w.dialog
                {
                    let listing = crate::folder::load(
                        &Location::Path(dir.clone()),
                        false,
                        SortKey::Name,
                        false,
                    );
                    *current = dir;
                    *entries = listing.entries;
                    *selected = None;
                }
            }
            Message::FolderChooserSelect(wid, idx) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::FolderChooser { selected, .. }) = &mut w.dialog
                {
                    *selected = Some(idx);
                }
            }
            Message::ConfirmFolderChooser(wid) => {
                let dlg = self.win_mut(wid).and_then(|w| w.dialog.take());
                if let Some(WindowDialog::FolderChooser {
                    purpose,
                    sources,
                    current,
                    entries,
                    selected,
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

            Message::OpenWithDialog(wid, paths, mime) => {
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
            Message::OpenWithSearch(wid, s) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::OpenWith { search, .. }) = &mut w.dialog
                {
                    *search = s;
                }
            }
            Message::OpenWithToggleDefault(wid) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::OpenWith { set_default, .. }) = &mut w.dialog
                {
                    *set_default = !*set_default;
                }
            }
            Message::OpenWithToggleAll(wid) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::OpenWith { show_all, .. }) = &mut w.dialog
                {
                    *show_all = !*show_all;
                }
            }
            Message::OpenWithChoose(wid, id) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::OpenWith { picked, .. }) = &mut w.dialog
                {
                    *picked = Some(id);
                }
            }
            Message::OpenWithPick(wid, app) => {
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
                    let _ = meridian_desktop::defaults::set_default(&[mime.as_str()], app.id());
                }
                if !paths.is_empty() {
                    file_utils::open_with_entry(*app, paths);
                }
            }
            Message::ConfirmTrustExecutable(wid, path) => {
                if let Some(w) = self.win_mut(wid) {
                    w.dialog = None;
                }
                if let Err(e) = file_utils::mark_executable(&path) {
                    self.toast(wid, e.to_string(), None);
                } else if let Err(e) = file_utils::run_program(&path) {
                    self.toast(wid, e, None);
                }
            }
            Message::UnlockPassphrase(wid, secret) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::UnlockDevice { passphrase, .. }) = &mut w.dialog
                {
                    *passphrase = secret;
                }
            }
            Message::ConfirmUnlock(wid) => {
                let dlg = self.win_mut(wid).and_then(|w| w.dialog.take());
                if let Some(WindowDialog::UnlockDevice {
                    object_path,
                    passphrase,
                    ..
                }) = dlg
                {
                    let sender = self.sender.clone();
                    meridian_loop::Task::start(async move {
                        let res = disks::unlock_device(&object_path, passphrase.as_str()).await;
                        sender.send(Message::DeviceUnlocked(wid, object_path, res));
                    })
                    .detach();
                }
            }
            Message::OpenVisibleColumns(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                    w.dialog = Some(WindowDialog::VisibleColumns);
                }
            }
            Message::ToggleColumn(key) => {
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
            Message::OpenCaptions(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                    w.dialog = Some(WindowDialog::Captions);
                }
            }
            Message::SetCaption(line, key) => {
                crate::prefs::change_views(|v| {
                    v.captions.resize(3, "none".to_owned());
                    if let Some(caption) = v.captions.get_mut(line) {
                        *caption = key.to_owned();
                    }
                });
            }
            Message::OpenSelectPattern(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                    w.dialog = Some(WindowDialog::SelectPattern {
                        pattern: String::new(),
                    });
                }
            }
            Message::SelectPatternInput(wid, p) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::SelectPattern { pattern }) = &mut w.dialog
                {
                    *pattern = p;
                }
            }
            Message::ConfirmSelectPattern(wid) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(WindowDialog::SelectPattern { pattern }) = w.dialog.take()
                {
                    let pane = w.pane_mut();
                    pane.selection.clear();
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
                    for idx in matched {
                        pane.selection.press(idx, ctrl);
                    }
                    if let Some(path) = first {
                        pane.cursor = Some(path);
                        pane.stepped += 1;
                    }
                }
                self.refresh_details_metadata(wid);
            }
            Message::CancelJob(id) => {
                self.jobs.cancel(id);
            }
            Message::DismissDialog(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.dialog = None;
                }
                if let Some(desktop) = &mut self.desktop
                    && desktop.win == wid
                {
                    desktop.preview_size = None;
                }
            }
            Message::DismissToast(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.toast = None;
                }
            }

            // Preferences mutations
            Message::PrefSizeUnits(u) => crate::prefs::change_general(|g| g.size_units = u),
            Message::PrefClickPolicy(p) => crate::prefs::change_general(|g| g.click_policy = p),
            Message::PrefDateFormat(f) => crate::prefs::change_general(|g| g.date_format = f),
            Message::PrefFoldersFirst => {
                crate::prefs::change_general(|g| g.folders_first = !g.folders_first);
                let ids: Vec<WindowId> = self.windows.iter().map(|w| w.id).collect();
                for wid in ids {
                    self.resort_pane(wid);
                }
            }
            Message::PrefTreeView => {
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
            Message::PrefStartLocation(s) => crate::prefs::change_views(|v| v.start_location = s),
            Message::PrefUseTags => crate::prefs::change_views(|v| v.use_tags = !v.use_tags),
            Message::PrefThumbnails(s) => crate::prefs::change_general(|g| g.thumbnails = s),
            Message::PrefRecursiveSearch(s) => {
                crate::prefs::change_general(|g| g.recursive_search = s);
            }
            Message::PrefItemCounts(s) => crate::prefs::change_general(|g| g.item_counts = s),
            Message::PrefThumbnailLimit(mb) => {
                crate::prefs::change_general(|g| g.thumbnail_limit = mb.clamp(1.0, 500.0) as u32);
            }
            Message::PrefAskOnDrop => {
                crate::prefs::change_general(|g| g.ask_on_drop = !g.ask_on_drop)
            }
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
                crate::prefs::invalidate();
                if let Some(id) = self.desktop.as_ref().map(|desktop| desktop.win) {
                    self.read_specials();
                    let prefs = crate::prefs::desktop();
                    let sorted = self
                        .win(id)
                        .map(|w| (w.pane().sort_key, w.pane().sort_reversed));
                    if sorted.is_some_and(|sorted| sorted != (prefs.sort_key, prefs.sort_reversed))
                    {
                        self.handle(Message::SetSort(id, prefs.sort_key, prefs.sort_reversed));
                    }
                }
            }
            Message::DesktopOutputs(outputs) => {
                if let Some(desktop) = &mut self.desktop {
                    desktop.set_outputs(outputs);
                }
            }
            Message::DesktopSpecials(specials, facts) => {
                if let Some(desktop) = &mut self.desktop {
                    desktop.specials = specials;
                    desktop.facts = facts;
                }
            }
            Message::DesktopOn(output, message) => {
                let Some(mut desktop) = self.desktop.take() else {
                    return self.handle(*message);
                };
                let wid = desktop.win;
                let entries = self
                    .win(wid)
                    .map_or(&[][..], |w| w.pane().visible_entries());
                let pressed_unchosen = match &*message {
                    Message::OpenItemMenu(_, _, idx, ..) => self
                        .win(wid)
                        .is_some_and(|w| !w.pane().selection.is_chosen(*idx)),
                    _ => false,
                };
                let mut places_opened = Vec::new();
                let mut all_shown = None;
                desktop.on = Some(output.clone());
                match &*message {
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
                    Message::DragBegan(_, at) => desktop.grabbed = Some((output.clone(), *at)),
                    Message::OpenSelected(_) => {
                        places_opened = desktop
                            .specials
                            .iter()
                            .filter(|special| desktop.chosen.contains(&special.id))
                            .map(|special| special.location.clone())
                            .collect();
                    }
                    Message::SelectAll(_) => {
                        let (files, places) = desktop.shown_on(entries, &output);
                        desktop.chosen = places.into_iter().collect();
                        all_shown = Some(files);
                    }
                    _ => {}
                }
                self.desktop = Some(desktop);
                if let Some(files) = all_shown {
                    if let Some(w) = self.win_mut(wid) {
                        w.context_menu = None;
                        let selection = &mut w.pane_mut().selection;
                        selection.clear();
                        for idx in files {
                            selection.press(idx, ctrl_held());
                        }
                    }
                    self.refresh_details_metadata(wid);
                    return;
                }
                for location in places_opened {
                    desktop::open_in_files(&location);
                }
                self.handle(*message);
            }
            Message::DragBegan(wid, _) => self.close_menu(wid),
            Message::DesktopPlaceDrag(wid, id, drag) => self.drag_desktop_place(wid, id, drag),
            Message::DesktopPlacesDropped(wid, at) => {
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
                self.move_desktop_icons(names, at);
            }
            Message::DesktopBand(wid, drag) => self.band_desktop(wid, drag),
            Message::DesktopStep(wid, step, extend) => {
                let next = self
                    .desktop
                    .as_ref()
                    .zip(self.win(wid))
                    .and_then(|(desktop, w)| desktop.neighbour(w.pane().visible_entries(), step));
                if let Some(place) = next {
                    self.desktop_go_to(wid, place, extend);
                }
            }
            Message::DesktopType(wid, text) => {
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
            Message::DesktopSpecialClick(wid, id, keys) => {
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
                        open = desktop
                            .specials
                            .iter()
                            .find(|special| special.id == id)
                            .map(|special| special.location.clone());
                    }
                    desktop.chosen = HashSet::from([id]);
                    if let Some(w) = self.win_mut(wid) {
                        w.pane_mut().selection.clear();
                    }
                }
                if let Some(location) = open {
                    desktop::open_in_files(&location);
                }
            }
            Message::DesktopSpecialMenu(wid, id, at) => {
                let Some(desktop) = &mut self.desktop else {
                    return;
                };
                let alone = !desktop.chosen.contains(&id);
                if alone {
                    desktop.chosen = HashSet::from([id.clone()]);
                }
                let special = desktop
                    .specials
                    .iter()
                    .find(|special| special.id == id)
                    .cloned();
                if let Some(w) = self.win_mut(wid) {
                    if alone {
                        w.pane_mut().selection.clear();
                    }
                    let paths = w.pane().selected_paths();
                    w.context_menu = if paths.is_empty() {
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
            Message::DesktopOpenSpecial(location) => desktop::open_in_files(&location),
            Message::SetDesktopArrangement(wid, arrangement) => {
                self.close_menu(wid);
                crate::prefs::change_desktop(|desktop| desktop.arrangement = arrangement);
            }
            Message::SetDesktopSort(wid, key) => {
                self.close_menu(wid);
                crate::prefs::change_desktop(|desktop| desktop.sort_key = key);
                self.handle(Message::SettingsReloaded);
            }
            Message::ToggleDesktopSortReversed(wid) => {
                self.close_menu(wid);
                crate::prefs::change_desktop(|desktop| {
                    desktop.sort_reversed = !desktop.sort_reversed
                });
                self.handle(Message::SettingsReloaded);
            }
            Message::SortDesktopNow(wid) => {
                self.close_menu(wid);
                let entries = self
                    .win(wid)
                    .map(|w| w.pane().visible_entries().to_vec())
                    .unwrap_or_default();
                if let Some(desktop) = &mut self.desktop {
                    desktop.sort_now(&entries);
                }
            }
            Message::DesktopPreviewSized(wid, size) => {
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
            Message::DesktopContextMenuKey(wid) => {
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
                let menu = if !paths.is_empty() {
                    ContextMenu::Item {
                        at,
                        paths,
                        by_finger: false,
                    }
                } else if !desktop.chosen.is_empty() {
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
                        ContextMenu::DesktopPlace {
                            at,
                            special: Box::new(special),
                        }
                    } else {
                        ContextMenu::Background { at, dir }
                    }
                } else {
                    ContextMenu::Background { at, dir }
                };
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = Some(menu);
                }
            }
            Message::DesktopBehind(output, light) => {
                if let Some(desktop) = &mut self.desktop {
                    desktop.set_behind(output, light);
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
            Message::ForgetFinishedJobs => self.jobs.forget_finished(),
            Message::ShowFiles(wid, folder, files) => {
                let pane_idx = self.win(wid).map_or(0, |w| w.tab().active_pane);
                if let Some(w) = self.win_mut(wid) {
                    w.toast = None;
                    w.pane_mut().show_once_read(files);
                }
                self.navigate_pane(wid, pane_idx, Location::Path(folder));
            }
            Message::JobEventReceived(slot) => {
                if let Some(event) = slot.lock().ok().and_then(|mut g| g.take()) {
                    self.job_event(event);
                }
            }

            Message::FileManager1(req) => match req {
                FileManager1Request::Folders(locs) => {
                    for loc in locs {
                        self.open_window(loc);
                    }
                }
                FileManager1Request::Items(paths) => {
                    if let Some(first) = paths.first()
                        && let Some(parent) = first.parent()
                    {
                        let wid = self.open_window(Location::Path(parent.to_path_buf()));
                        if let Some(w) = self.win_mut(wid) {
                            w.pane_mut().show_once_read(paths.clone());
                        }
                    }
                }
                FileManager1Request::ItemProperties(paths) => {
                    if let Some(first) = paths.first()
                        && let Some(entry) = file_utils::inspect_path(first, false)
                    {
                        let wid =
                            self.windows.first().map(|w| w.id).unwrap_or_else(|| {
                                self.open_window(Self::default_start_location())
                            });
                        self.update(Message::OpenProperties(wid, Some(Box::new(entry))));
                    }
                }
            },
        }
    }
}

impl Component for SpiralApp {
    type Message = Message;

    /// Glass is the shell's alone: Spiral's windows, menus and dialogs are
    /// opaque, told apart by shade.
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
        self.handle(message);
        self.follow_strips();
        self.keep_desktop_places();
    }

    fn subscriptions(&self, _cx: &Context) -> Vec<Subscription<Message>> {
        let s = crate::prefs::settings();
        let mut subs = vec![
            s.followed::<General>().map(|_| Message::SettingsReloaded),
            s.followed::<Views>().map(|_| Message::SettingsReloaded),
            s.followed::<DesktopPrefs>()
                .map(|_| Message::SettingsReloaded),
        ];
        let dirs = self.watched_dirs();
        if !dirs.is_empty() {
            subs.push(Subscription::new(dirs, watch_dirs));
        }
        subs
    }

    fn view(&self, cx: &Context) -> Vec<Surface<Message>> {
        let (wp_width, wp_height, wp_maximized) =
            crate::prefs::with_window(|wp| (wp.width, wp.height, wp.maximized));
        let corner_scale = cx.style().corner_scale;

        self.windows
            .iter()
            .flat_map(|win| {
                let wid = win.id;
                if win.kind == WindowKind::Desktop {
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
                    );
                    let mut surfaces = self
                        .desktop
                        .as_ref()
                        .map(|desktop| desktop.surfaces(win, over, &self.cut))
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
                    return surfaces;
                }
                let narrow = win.chrome.narrow();
                let pane = win.pane();
                let taking_tab = (self.tab_drag).is_some_and(|drag| drag.detached != Some(wid));
                let dragged_tab = self
                    .tab_drag
                    .filter(|drag| drag.at.0 == wid && drag.detached != Some(wid))
                    .map(|drag| drag.at.1);
                let content = views::build_content(
                    win,
                    &self.devices,
                    narrow,
                    &self.cut,
                    taking_tab,
                    dragged_tab,
                );
                let page = toolbar::decorate(Page::new(content), win, &self.jobs, narrow);

                let app_menu = vec![
                    vec![
                        MenuItem::new(tr!("new-window"), Message::NewWindow(None)),
                        MenuItem::new(tr!("new-tab"), Message::NewTab(wid, None)),
                        MenuItem::new(tr!("show-all-tabs"), Message::OpenTabOverview(wid)),
                        MenuItem::new(tr!("restore-closed-tab"), Message::RestoreClosedTab(wid))
                            .enabled(!win.closed_tabs.is_empty()),
                    ],
                    vec![
                        MenuItem::new(tr!("undo"), Message::Undo(wid))
                            .enabled(self.jobs.can_undo()),
                        MenuItem::new(tr!("redo"), Message::Redo(wid))
                            .enabled(self.jobs.can_redo()),
                    ],
                    vec![MenuItem::new(
                        tr!("preferences"),
                        Message::OpenPreferences(wid),
                    )],
                ];

                let asking = self
                    .asking
                    .front()
                    .filter(|_| self.asking_window() == Some(wid));
                let overlays = dialogs::overlays(win, asking, &self.devices, self.trash_full);

                let sidebar_drag = self.sidebar_drag.as_ref().filter(|d| d.win == wid);
                let mut body = Body::sidebar(
                    sidebar::build(
                        win,
                        &self.devices,
                        &self.jobs,
                        self.trash_full,
                        sidebar_drag,
                    ),
                    page,
                )
                .info(details::build(win))
                .menu(app_menu);
                body = window_shortcuts(body, win);

                body = body.over(overlays);

                let options = WindowOptions {
                    title: format!("{} — Spiral", pane.location.display_name()),
                    app_id: APP_ID.to_owned(),
                    size: (wp_width, wp_height),
                    min_size: (360, 348),
                    maximized: wp_maximized,
                    ..WindowOptions::default()
                };

                vec![win.chrome.window(
                    ("spiral-win", wid.0),
                    options,
                    body,
                    move |msg| Message::Chrome(wid, msg),
                    Message::CloseWindow(wid),
                    corner_scale,
                )]
            })
            .collect()
    }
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
        ("<Control>a", Message::SelectAll(wid)),
        ("<Control>space", Message::ToggleCursor(wid)),
        ("<Control>z", Message::Undo(wid)),
        ("<Control><Shift>z", Message::Redo(wid)),
        ("<Control>s", Message::OpenSelectPattern(wid)),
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
    if pane.searching || pane.loading {
        body = body.shortcut("Escape", Message::Stop(wid));
    } else if pane.search_open {
        body = body.shortcut("Escape", Message::ClearSearch(wid));
    }
    body
}

/// Control held alone, as a press adding to a selection.
fn ctrl_held() -> Modifiers {
    Modifiers {
        control: true,
        ..Modifiers::default()
    }
}

/// Zooms the icons `pane` shows a step, `inward` larger, and starts new
/// views of its kind at that size.
fn zoom_pane(pane: &mut PaneState, inward: bool) {
    if pane.view_mode == ViewMode::Grid {
        pane.grid_zoom = zoomed(&GRID_ZOOM_SIZES, pane.grid_zoom, inward);
        let size = pane.grid_zoom;
        crate::prefs::change_views(|v| v.grid_zoom = size);
    } else {
        pane.list_zoom = zoomed(&LIST_ZOOM_SIZES, pane.list_zoom, inward);
        let size = pane.list_zoom;
        crate::prefs::change_views(|v| v.list_zoom = size);
    }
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

fn watch_dirs(paths: Vec<PathBuf>, sender: Sender<Message>) -> Option<meridian_loop::Source> {
    let mut watch = meridian_files::Watch::new().ok()?;
    for p in &paths {
        let _ = watch.folder(p);
    }
    let fd = watch.as_fd().try_clone_to_owned().ok()?;
    meridian_loop::readable(fd, move || {
        for changed in watch.changes() {
            sender.send(Message::DirWatchedChanged(changed));
        }
        true
    })
    .ok()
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

#[cfg(test)]
mod tests {
    use super::*;
    use meridian_toolkit::ColumnResize;

    /// Each window's tabs, by the folder each shows, and the tab shown.
    fn tabs_of(driver: &meridian_toolkit::testing::Driver<SpiralApp>) -> Vec<(Vec<String>, usize)> {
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
        meridian_toolkit::testing::Driver<SpiralApp>,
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
    ) -> (meridian_toolkit::testing::Driver<SpiralApp>, WindowId) {
        driven_as(dir, names, |_| {})
    }

    /// As `driven`, with `setup` run on the program before it starts.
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

    fn chosen(driver: &mut meridian_toolkit::testing::Driver<SpiralApp>) -> Vec<usize> {
        driver.with(|app| app.windows[0].pane().selection.chosen().collect())
    }

    #[test]
    fn the_tab_overview_goes_to_a_tab_and_opens_another() {
        let dir = tempfile::tempdir().unwrap();
        let (mut driver, wid) = driven(dir.path(), &["notes.txt"]);
        let state = |driver: &meridian_toolkit::testing::Driver<SpiralApp>| {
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
        let search = |driver: &mut meridian_toolkit::testing::Driver<SpiralApp>| {
            driver.send(Message::ToggleSearch(wid));
            driver.send(Message::SearchInput(wid, "inner".into()));
            driver.run_until("the search ended", |driver| {
                driver.with(|app| !app.windows[0].pane().searching)
            });
        };
        let chosen_paths = |driver: &meridian_toolkit::testing::Driver<SpiralApp>| {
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
        let shown = |driver: &meridian_toolkit::testing::Driver<SpiralApp>| {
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
        let names = |driver: &meridian_toolkit::testing::Driver<SpiralApp>| {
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
        let shown = |driver: &meridian_toolkit::testing::Driver<SpiralApp>| {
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
        let previewed = |driver: &meridian_toolkit::testing::Driver<SpiralApp>| {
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
        let text = preview::Shown::Text(std::sync::Arc::new(preview::TextLines {
            lines: vec!["one".into(), "two".into()],
            widest: 3,
        }));
        assert_eq!(
            previewed(&driver).map(|(name, _, shown)| (name, shown)),
            Some(("a.txt".into(), text.clone()))
        );
        let card = |driver: &meridian_toolkit::testing::Driver<SpiralApp>| {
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

    #[test]
    fn a_picture_set_as_a_folder_s_icon_shows_in_its_place_until_it_is_reset() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        fs::create_dir(&folder).unwrap();
        let picture = dir.path().join("picture.png");
        let (mut driver, wid) = driven(dir.path(), &["picture.png"]);
        let shown = {
            let folder = folder.clone();
            move |driver: &meridian_toolkit::testing::Driver<SpiralApp>| {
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
        let names = |driver: &meridian_toolkit::testing::Driver<SpiralApp>| {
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
            let output = meridian_toolkit::Output {
                name: "HEADLESS-1".to_owned(),
                description: String::new(),
                x: 0,
                y: 0,
                width: 1280,
                height: 800,
                transform: meridian_toolkit::Transform::Normal,
                mode: None,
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
                location,
                can_eject: false,
                device_id: None,
            };
            desktop.specials = vec![
                place("home", Location::home()),
                place("trash", Location::Trash),
            ];
            app.desktop = Some(desktop);
        });
        let on = |message| Message::DesktopOn("HEADLESS-1".to_owned(), Box::new(message));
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
        assert!(chosen(&mut driver).is_empty(), "a place pressed alone");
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
        assert!(places(&mut driver).is_empty(), "a file pressed alone");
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
        assert!(chosen(&mut driver).is_empty());

        driver.send(on(Message::SelectAll(wid)));
        assert_eq!(
            (places(&mut driver), chosen(&mut driver)),
            (vec!["home".to_owned(), "trash".to_owned()], vec![0])
        );
        driver.send(on(Message::ClearSelection(wid)));
        assert!(places(&mut driver).is_empty());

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
                meridian_toolkit::Drag {
                    finger: meridian_toolkit::Finger::Pointer,
                    phase,
                    dx: 10.0,
                    dy: 10.0,
                    vx: 0.0,
                    vy: 0.0,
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
                meridian_toolkit::Drag {
                    finger: meridian_toolkit::Finger::Pointer,
                    phase,
                    dx: x - 1200.0,
                    dy: y - 200.0,
                    vx: 0.0,
                    vy: 0.0,
                    x,
                    y,
                    keys: Modifiers::default(),
                },
            ))
        };
        let began = (1220.0, 200.0);
        driver.send(drag(meridian_toolkit::DragPhase::Began, began));
        driver.send(drag(meridian_toolkit::DragPhase::Ended, (60.0, 400.0)));
        assert_eq!(
            saved(),
            before,
            "a drag ending off the desktop moves nothing"
        );
        driver.send(drag(meridian_toolkit::DragPhase::Began, began));
        driver.send(on(Message::DesktopPlacesDropped(wid, (60.0, 60.0))));
        assert_eq!(places(&mut driver), ["trash"]);
        assert!(
            saved() != before && saved().contains("trash"),
            "let go on the desktop: {}",
            saved()
        );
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
        let shown = |driver: &mut meridian_toolkit::testing::Driver<SpiralApp>| {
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
        let chosen_paths = |driver: &mut meridian_toolkit::testing::Driver<SpiralApp>| {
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
        fs::create_dir(dir.path().join("inner")).unwrap();
        let (mut driver, wid) = driven(dir.path(), &["a", "b"]);
        driver.send(Message::SetViewMode(wid, ViewMode::Columns));
        let strip = |driver: &mut meridian_toolkit::testing::Driver<SpiralApp>| {
            driver.with(|app| {
                let pane = app.windows[0].pane();
                let dirs: Vec<PathBuf> = pane.strip.iter().map(|c| c.dir.clone()).collect();
                let next = pane.strip_next.as_ref().map(|c| c.dir.clone());
                (dirs, next)
            })
        };
        let path: Vec<PathBuf> = dir.path().ancestors().skip(1).map(PathBuf::from).collect();
        let path: Vec<PathBuf> = path.into_iter().rev().collect();
        assert_eq!(strip(&mut driver), (path.clone(), None));

        let parent = dir.path().parent().unwrap().to_path_buf();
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
        assert_eq!(kept, Some(Vec::new()), "kept while it is read again");

        driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
        assert_eq!(
            strip(&mut driver),
            (path.clone(), Some(dir.path().join("inner"))),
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
            dir.path().to_path_buf(),
        ));
        let (location, pending) = driver.with(|app| {
            let pane = app.windows[0].pane();
            (pane.location.clone(), pane.pending_select.clone())
        });
        assert_eq!(location, Location::Path(parent));
        assert_eq!(pending, [dir.path().to_path_buf()]);
        assert_eq!(
            strip(&mut driver).0.last(),
            dir.path()
                .parent()
                .and_then(Path::parent)
                .map(Path::to_path_buf)
                .as_ref(),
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
        let offers_select = |driver: &mut meridian_toolkit::testing::Driver<SpiralApp>| {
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
                meridian_toolkit::Band {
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
        let jobs = |driver: &mut meridian_toolkit::testing::Driver<SpiralApp>| {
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
        assert!(
            jobs(&mut driver).is_empty(),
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
        let shown = |driver: &meridian_toolkit::testing::Driver<SpiralApp>| {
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
        let cut = |driver: &mut meridian_toolkit::testing::Driver<SpiralApp>| {
            driver.with(|app| app.cut.iter().cloned().collect::<Vec<_>>())
        };
        assert_eq!(cut(&mut driver), [uri_of_path(&dir.path().join("b"))]);
        driver.send(Message::CopySelected(wid));
        assert!(cut(&mut driver).is_empty(), "copied, not cut");
        driver.send(Message::CutSelected(wid));
        driver.send(Message::ClipboardFilesLost);
        assert!(cut(&mut driver).is_empty());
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
        assert!(crate::tags::read_xattr(&a).is_empty());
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
        assert!(crate::tags::read_xattr(&a).is_empty());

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
        let struck = |keysym, text: &str, repeat| meridian_toolkit::Keystroke {
            keysym,
            plain: keysym,
            latin_keysym: Some(keysym),
            keycode: 0,
            text: text.to_owned(),
            modifiers: Modifiers::default(),
            pressed: true,
            repeat,
        };
        let space = struck(Keysym::space, " ", false);
        assert!(matches!(
            crate::ui::views::files_key(wid, &space),
            Some(Message::OpenPreview(w)) if w == wid
        ));
        assert!(
            crate::ui::views::files_key(wid, &struck(Keysym::space, " ", true)).is_none(),
            "held, it does not open and close the preview over and over"
        );
        assert!(matches!(
            crate::ui::views::files_key(wid, &struck(Keysym::a, "a", false)),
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
            let resize = ColumnResize {
                column: 1,
                wider,
                ended,
            };
            driver.send(Message::ColumnResize(wid, 0, "size", drawn, resize));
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
        let rename = |driver: &mut meridian_toolkit::testing::Driver<SpiralApp>, to: &str| {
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
        let unfolded = |driver: &mut meridian_toolkit::testing::Driver<SpiralApp>| {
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
        driver.send(Message::Chrome(wid, AppWindowMessage::Sized(1240.0, 820.0)));
        driver.send(Message::Chrome(
            wid,
            AppWindowMessage::State(meridian_toolkit::WindowState {
                maximized: true,
                ..Default::default()
            }),
        ));
        // Maximized resize must not overwrite the restored unmaximized dimensions.
        driver.send(Message::Chrome(
            wid,
            AppWindowMessage::Sized(1920.0, 1080.0),
        ));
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
        let drag = |phase, dx| meridian_toolkit::Drag {
            phase,
            finger: meridian_toolkit::Finger::Pointer,
            dx,
            dy: 0.0,
            vx: 0.0,
            vy: 0.0,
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
        driver.send(Message::Chrome(wid, AppWindowMessage::Info));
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
        let window_choices = window_driver.with(|app| app.choices(session));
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
        let desktop_choices = desktop_driver.with(|app| app.choices(session));
        assert!(!desktop_choices.app);
        assert!(desktop_choices.glass);
        assert!((desktop_choices.glass_tint - 1.0).abs() < f32::EPSILON);
        assert_eq!(
            desktop_choices.scheme,
            meridian_toolkit::style::Scheme::Dark
        );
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
        let output = meridian_toolkit::Output {
            name: "HEADLESS-1".to_owned(),
            description: String::new(),
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
            transform: meridian_toolkit::Transform::Normal,
            mode: None,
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
                location: Location::Path(home_dir),
                can_eject: false,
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
                dialogs::desktop_parts(win, None, &app.devices, app.trash_full, None);
            assert!(over.is_empty());
            assert!(toast.is_some());
            assert_eq!(cards.len(), 1);
            assert_eq!(cards[0].title, tr!("new-folder"));
        });

        driver.send(Message::DismissDialog(wid));
        driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
        driver.send(Message::OpenPreview(wid));
        driver.run_until("preview card shown", |d| {
            d.with(|app| {
                !dialogs::desktop_parts(&app.windows[0], None, &app.devices, app.trash_full, None)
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
            );
            assert_eq!(cards.len(), 1);
            assert_eq!(cards[0].title, "report.txt");
            assert!(cards[0].min_size.0 > 0 && cards[0].min_size.1 > 0);
        });

        driver.send(Message::DismissDialog(wid));
        assert!(driver.with(|app| app.desktop.as_ref().and_then(|d| d.preview_size).is_none()));
    }
}
