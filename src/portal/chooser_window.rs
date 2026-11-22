//! File chooser windows shown for `org.freedesktop.impl.portal.FileChooser` requests.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::tr;
use ashpd::PortalError;
use ashpd::desktop::file_chooser::{Choice, FileFilter, SelectedFiles};
use ashpd::{Uri, WindowIdentifierType};
use futures_channel::oneshot;
use meridian_desktop::exec::uri_of_path;
use meridian_files::user;
use meridian_style::{DIM, DISABLED};
use meridian_toolkit::{
    Align, Answer, AppWindow, AppWindowMessage, Axis, Body, Component, Context, Crumb, Display,
    Font, Insets, MenuItem, Modifiers, Page, Paint, Running, Selection, Sender, Sorted, Surface,
    TOOLBAR, TableColumn, View, Widget, WidgetAccess, WidgetInput, WidgetLayout, WidgetLook,
    WidgetMaterial, WindowOptions, alert, button, capsule, column, combo_row, empty, empty_state,
    entry, entry_row, first_fitting, form_dialog, icon_button, label, lazy_grid, overlay, paint,
    path_bar, pill, row, scrim, scroll, search_entry, sidebar, sidebar_item, sidebar_title,
    spinner, switch_row, table,
};

use crate::config::APP_ID;
use crate::disks::DiskDevice;
use crate::enums::{SortKey, ViewMode};
use crate::file_utils::FileEntry;
use crate::location::Location;
use crate::naming::Verdict;

use super::{Kind, Request};

const DOUBLE_CLICK_MS: u128 = 450;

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
    entries: Vec<FileEntry>,
    selection: Selection,
    view_mode: ViewMode,
    sort_key: SortKey,
    sort_reversed: bool,
    show_hidden: bool,
    search_open: bool,
    search_text: String,
    /// What a search from the folder shown found so far, while one is typed.
    search_results: Option<Vec<FileEntry>>,
    searching: bool,
    search_cancel: Arc<AtomicBool>,
    search_gen: u64,
    save_name: String,
    error: Option<String>,
    last_click: Option<(usize, Instant)>,
    reply: Option<oneshot::Sender<ashpd::backend::Result<SelectedFiles>>>,
    chrome: AppWindow,
    /// The location typed in place of the path, while it is.
    location_input: Option<String>,
    /// What completes `location_input`, as it was when it was typed.
    location_completion: Option<String>,
    sort_menu: bool,
    grid_zoom: u32,
    /// The name of the folder being made, while it is asked for.
    new_folder: Option<String>,
    /// Files saving would replace, while the user is asked whether to.
    replacing: Option<Vec<PathBuf>>,
    /// Files the user agreed to replace, for the save that asked.
    replace_agreed: Vec<PathBuf>,
    /// The folder just made, chosen once the listing has it.
    select_after: Option<PathBuf>,
}

#[derive(Clone)]
enum Message {
    Incoming(Arc<Mutex<Option<Request>>>),
    Navigate(u64, Location),
    GoBack(u64),
    GoForward(u64),
    ToggleView(u64),
    ToggleHidden(u64),
    SetSort(u64, SortKey, bool),
    ToggleSearch(u64),
    SearchInput(u64, String),
    /// What the search of its generation found, and whether it has ended.
    SearchLoaded(u64, u64, Vec<FileEntry>, bool),
    SaveNameInput(u64, String),
    SelectFilter(u64, usize),
    SetChoice(u64, String, String),
    ItemClick(u64, usize),
    Accept(u64),
    Cancel(u64),
    FolderLoaded(u64, Vec<FileEntry>),
    Chrome(u64, AppWindowMessage),
    GoUp(u64),
    StartEditLocation(u64),
    EditLocationInput(u64, String),
    /// What completes the location typed, the text it completes first.
    LocationCompleted(u64, String, String),
    SubmitLocation(u64),
    CancelEditLocation(u64),
    SortMenu(u64, bool),
    Zoom(u64, bool),
    OpenNewFolder(u64),
    NewFolderInput(u64, String),
    ConfirmNewFolder(u64),
    DismissNewFolder(u64),
    ConfirmReplace(u64),
    DismissReplace(u64),
    Devices(Vec<DiskDevice>),
    ActivateDevice(u64, Box<DiskDevice>),
    DeviceMounted(u64, Result<PathBuf, String>),
    /// The thumbnail of the file at the path, as it was when last written at the time.
    ThumbnailReady(PathBuf, u64, PathBuf),
}

struct PortalApp {
    display: Display,
    sender: Sender<Message>,
    next_id: u64,
    sessions: Vec<ChooserSession>,
    /// The disks the sidebar lists, as last read.
    devices: Vec<DiskDevice>,
    _rx_task: meridian_loop::Task,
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
    let shown_on = display.clone();
    let _running = Running::new(&display, move |sender| {
        let thumbnails = sender.clone();
        crate::thumbnails::serve(Box::new(move |path, modified, thumb| {
            thumbnails.send(Message::ThumbnailReady(path, modified, thumb));
        }));
        let s = sender.clone();
        let rx_task = meridian_loop::Task::start(async move {
            while let Ok(req) = rx.recv().await {
                s.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
            }
        });
        PortalApp {
            display: shown_on,
            sender,
            next_id: 1,
            sessions: Vec::new(),
            devices: Vec::new(),
            _rx_task: rx_task,
        }
    });
    let _ = event_loop.run();
    ExitCode::SUCCESS
}

impl PortalApp {
    fn session_mut(&mut self, id: u64) -> Option<&mut ChooserSession> {
        self.sessions.iter_mut().find(|s| s.id == id)
    }

    fn load_session(&self, id: u64, loc: Location, show_hidden: bool, sort: SortKey, rev: bool) {
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let listing =
                blocking::unblock(move || crate::folder::load(&loc, show_hidden, sort, rev)).await;
            sender.send(Message::FolderLoaded(id, listing.entries));
        })
        .detach();
    }

    /// Searches for what is typed from the folder shown, and in what is in
    /// it, as the window's search does; a list is searched among what it
    /// lists.
    fn search(&mut self, id: u64) {
        let sender = self.sender.clone();
        let Some(s) = self.session_mut(id) else {
            return;
        };
        s.search_cancel.store(true, Ordering::Relaxed);
        s.search_cancel = Arc::new(AtomicBool::new(false));
        s.search_gen += 1;
        s.selection.clear();
        let query = crate::search::SearchQuery {
            text: s.search_text.clone(),
            show_hidden: s.show_hidden,
            recursive: crate::prefs::recursive_search_for(&s.location),
            ..crate::search::SearchQuery::default()
        };
        if query.is_empty() {
            s.search_results = None;
            s.searching = false;
            return;
        }
        let Some(root) = s.location.as_path().map(Path::to_path_buf) else {
            let hits = s.entries.iter().filter(|e| query.matches_name(e));
            s.search_results = Some(hits.cloned().collect());
            s.searching = false;
            return;
        };
        s.search_results = Some(Vec::new());
        s.searching = true;
        let generation = s.search_gen;
        let cancel = Arc::clone(&s.search_cancel);
        crate::search::start(root, query, cancel, move |entries, finished| {
            sender.send(Message::SearchLoaded(id, generation, entries, finished));
        });
    }

    /// Reads the disks off the main thread, for the sidebar.
    fn read_devices(&self) {
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let devices = blocking::unblock(crate::disks::list_devices).await;
            sender.send(Message::Devices(devices));
        })
        .detach();
    }

    fn finish_session(&mut self, id: u64, res: ashpd::backend::Result<SelectedFiles>) {
        if let Some(pos) = self.sessions.iter().position(|s| s.id == id) {
            let mut sess = self.sessions.remove(pos);
            if let Some(reply) = sess.reply.take() {
                let _ = reply.send(res);
            }
        }
    }
}

impl Component for PortalApp {
    type Message = Message;

    /// Glass is the shell's alone: Spiral's windows, menus and dialogs are
    /// opaque, told apart by shade.
    fn choices(
        &self,
        session: meridian_toolkit::style::Choices,
    ) -> meridian_toolkit::style::Choices {
        meridian_toolkit::style::Choices {
            app: true,
            ..session
        }
    }

    fn update(&mut self, message: Message) {
        match message {
            Message::Incoming(slot) => {
                let Some(req) = slot.lock().ok().and_then(|mut g| g.take()) else {
                    return;
                };
                let id = self.next_id;
                self.next_id += 1;
                let chrome = AppWindow::new(
                    Some(&self.display),
                    crate::ui::SpiralApp::about(),
                    &self.sender,
                    move |told| Message::Chrome(id, told),
                );
                let sess = build_session(id, req, chrome);
                let loc = sess.location.clone();
                let show_hidden = sess.show_hidden;
                let sort = sess.sort_key;
                let rev = sess.sort_reversed;
                self.sessions.push(sess);
                self.load_session(id, loc, show_hidden, sort, rev);
                self.read_devices();
            }
            Message::Devices(devices) => self.devices = devices,
            Message::ThumbnailReady(path, modified, thumb) => {
                let files = self.sessions.iter_mut().flat_map(|s| &mut s.entries);
                for e in files.filter(|e| {
                    e.path == path && !e.is_dir && crate::thumbnails::mtime_of(e) == modified
                }) {
                    e.thumbnail = Some(thumb.clone());
                }
            }
            Message::ActivateDevice(id, dev) => {
                if let Some(mount_point) = dev.mount_point {
                    self.update(Message::Navigate(id, Location::Path(mount_point)));
                } else if !dev.is_encrypted
                    && let Some(object_path) = dev.object_path
                {
                    let sender = self.sender.clone();
                    meridian_loop::Task::start(async move {
                        let mounted = crate::disks::mount_device(&object_path).await;
                        sender.send(Message::DeviceMounted(id, mounted));
                    })
                    .detach();
                }
            }
            Message::DeviceMounted(id, mounted) => {
                self.read_devices();
                match mounted {
                    Ok(mount_point) => {
                        self.update(Message::Navigate(id, Location::Path(mount_point)))
                    }
                    Err(error) => {
                        if let Some(s) = self.session_mut(id) {
                            s.error = Some(error);
                        }
                    }
                }
            }
            Message::Navigate(id, loc) => {
                let params = self.session_mut(id).map(|s| {
                    s.history.truncate(s.history_pos + 1);
                    s.history.push(loc.clone());
                    s.history_pos = s.history.len() - 1;
                    s.location = loc.clone();
                    s.selection.clear();
                    s.end_search();
                    s.error = None;
                    (s.show_hidden, s.sort_key, s.sort_reversed)
                });
                if let Some((h, k, r)) = params {
                    if loc == Location::Computer {
                        self.read_devices();
                    }
                    self.load_session(id, loc, h, k, r);
                }
            }
            Message::GoBack(id) => {
                let params = self.session_mut(id).and_then(|s| {
                    if s.history_pos == 0 {
                        return None;
                    }
                    s.history_pos -= 1;
                    s.location = s.history[s.history_pos].clone();
                    s.selection.clear();
                    s.end_search();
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
            Message::GoForward(id) => {
                let params = self.session_mut(id).and_then(|s| {
                    if s.history_pos + 1 >= s.history.len() {
                        return None;
                    }
                    s.history_pos += 1;
                    s.location = s.history[s.history_pos].clone();
                    s.selection.clear();
                    s.end_search();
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
            Message::ToggleView(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.view_mode = match s.view_mode {
                        ViewMode::Grid => ViewMode::List,
                        _ => ViewMode::Grid,
                    };
                    let mode = s.view_mode;
                    crate::prefs::change_views(|v| v.chooser_view_mode = mode);
                }
            }
            Message::ToggleHidden(id) => {
                let params = self.session_mut(id).map(|s| {
                    s.show_hidden = !s.show_hidden;
                    (
                        s.location.clone(),
                        s.show_hidden,
                        s.sort_key,
                        s.sort_reversed,
                    )
                });
                if let Some((loc, h, k, r)) = params {
                    self.load_session(id, loc, h, k, r);
                }
            }
            Message::SetSort(id, key, rev) => {
                crate::prefs::change_views(|v| {
                    v.chooser_sort_key = key;
                    v.chooser_sort_reversed = rev;
                });
                if let Some(s) = self.session_mut(id) {
                    s.sort_menu = false;
                    s.sort_key = key;
                    s.sort_reversed = rev;
                    let folders_first = crate::prefs::folders_first();
                    crate::file_utils::sort_entries(&mut s.entries, key, rev, folders_first);
                    if let Some(results) = &mut s.search_results {
                        crate::file_utils::sort_entries(results, key, rev, folders_first);
                    }
                }
            }
            Message::ToggleSearch(id) => {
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
                    self.sender.focus("search-bar");
                }
            }
            Message::SearchInput(id, text) => {
                if let Some(s) = self.session_mut(id) {
                    s.search_text = text;
                }
                self.search(id);
            }
            Message::SearchLoaded(id, generation, entries, finished) => {
                if let Some(s) = self.session_mut(id)
                    && s.search_gen == generation
                {
                    let results = s.search_results.get_or_insert_with(Vec::new);
                    results.extend(entries);
                    crate::file_utils::sort_entries(
                        results,
                        s.sort_key,
                        s.sort_reversed,
                        crate::prefs::folders_first(),
                    );
                    if finished {
                        s.searching = false;
                    }
                }
            }
            Message::SaveNameInput(id, text) => {
                if let Some(s) = self.session_mut(id) {
                    s.save_name = text;
                    s.error = None;
                }
            }
            Message::SelectFilter(id, idx) => {
                if let Some(s) = self.session_mut(id) {
                    s.active_filter = idx;
                }
            }
            Message::SetChoice(id, key, value) => {
                if let Some(s) = self.session_mut(id) {
                    s.choice_values.insert(key, value);
                }
            }
            Message::ItemClick(id, idx) => {
                let mut open_dir = None;
                let mut accept_now = false;
                if let Some(s) = self.session_mut(id) {
                    let visible = s.visible_entries();
                    if let Some(entry) = visible.get(idx).cloned() {
                        let now = Instant::now();
                        let is_double = s.last_click.is_some_and(|(li, at)| {
                            li == idx && now.duration_since(at).as_millis() <= DOUBLE_CLICK_MS
                        });
                        s.last_click = Some((idx, now));
                        let multiple = matches!(s.mode, Mode::Open { multiple: true, .. });
                        if multiple && !is_double {
                            s.selection.press(
                                idx,
                                Modifiers {
                                    control: true,
                                    ..Modifiers::default()
                                },
                            );
                        } else {
                            s.selection.press(idx, Modifiers::default());
                        }
                        if matches!(s.mode, Mode::Save) && !entry.is_dir {
                            s.save_name = entry.display_name.clone();
                        }
                        if is_double {
                            if entry.is_dir {
                                open_dir = Some(Location::Path(entry.path));
                            } else {
                                accept_now = true;
                            }
                        }
                    }
                }
                if let Some(loc) = open_dir {
                    self.update(Message::Navigate(id, loc));
                } else if accept_now {
                    self.update(Message::Accept(id));
                }
            }
            Message::FolderLoaded(id, entries) => {
                if let Some(s) = self.session_mut(id) {
                    s.entries = entries;
                    if let Some(made) = s.select_after.take()
                        && let Some(at) = s.visible_entries().iter().position(|e| e.path == made)
                    {
                        s.selection.clear();
                        s.selection.press(at, Modifiers::default());
                    }
                }
            }
            Message::Accept(id) => {
                enum Outcome {
                    Reply(ashpd::backend::Result<SelectedFiles>),
                    Enter(Location),
                    Stay,
                }
                let outcome = self.session_mut(id).map_or(Outcome::Stay, |s| {
                    if s.location == Location::Computer {
                        return Outcome::Stay;
                    }
                    let visible = s.visible_entries();
                    let chosen: Vec<FileEntry> = s
                        .selection
                        .chosen()
                        .filter_map(|i| visible.get(i).cloned())
                        .collect();
                    let paths: Vec<PathBuf> = match &s.mode {
                        Mode::Open {
                            multiple,
                            directory,
                        } => {
                            let mut list: Vec<PathBuf> = chosen
                                .iter()
                                .filter(|e| *directory == e.is_dir)
                                .map(|e| e.path.clone())
                                .collect();
                            if list.is_empty()
                                && *directory
                                && let Some(dir) = s.location.as_path()
                            {
                                list.push(dir.to_path_buf());
                            }
                            if list.is_empty() {
                                if let [only] = chosen.as_slice()
                                    && only.is_dir
                                {
                                    return Outcome::Enter(Location::Path(only.path.clone()));
                                }
                                return Outcome::Stay;
                            }
                            if !*multiple {
                                list.truncate(1);
                            }
                            list
                        }
                        Mode::Save => {
                            let name = s.save_name.trim();
                            if name.is_empty() || name == "." || name == ".." || name.contains('/')
                            {
                                s.error = Some(tr!("enter-a-valid-file-name"));
                                return Outcome::Stay;
                            }
                            let Some(dir) = s.location.as_path() else {
                                return Outcome::Stay;
                            };
                            vec![dir.join(name)]
                        }
                        Mode::SaveFiles(names) => {
                            let Some(dir) = s.location.as_path() else {
                                return Outcome::Stay;
                            };
                            names
                                .iter()
                                .filter_map(|n| n.file_name())
                                .map(|n| dir.join(n))
                                .collect()
                        }
                    };

                    if matches!(s.mode, Mode::Save | Mode::SaveFiles(_)) {
                        // The application is given the right to write what is chosen: an
                        // existing file is replaced only once the user says so, a folder
                        // never.
                        match taken(&paths) {
                            Err(()) => {
                                s.error = Some(tr!("a-folder-with-this-name-already"));
                                return Outcome::Stay;
                            }
                            Ok(existing)
                                if !existing.is_empty()
                                    && std::mem::take(&mut s.replace_agreed) != existing =>
                            {
                                s.replacing = Some(existing);
                                return Outcome::Stay;
                            }
                            Ok(_) => {}
                        }
                    }
                    let mut sel = SelectedFiles::default();
                    for p in paths {
                        if let Ok(uri) = Uri::parse(&uri_of_path(&p)) {
                            sel = sel.uri(uri);
                        }
                    }
                    for (k, v) in &s.choice_values {
                        sel = sel.choice(k, v);
                    }
                    if let Some(f) = s.filters.get(s.active_filter) {
                        sel = sel.current_filter(Some(f.clone()));
                    }
                    Outcome::Reply(Ok(sel))
                });

                match outcome {
                    Outcome::Reply(res) => self.finish_session(id, res),
                    Outcome::Enter(loc) => self.update(Message::Navigate(id, loc)),
                    Outcome::Stay => {}
                }
            }
            Message::Chrome(id, told) => {
                if let Some(s) = self.session_mut(id) {
                    s.chrome.update(told);
                }
            }
            Message::GoUp(id) => {
                if let Some(parent) = self.session_mut(id).and_then(|s| s.location.parent()) {
                    self.update(Message::Navigate(id, parent));
                }
            }
            Message::StartEditLocation(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.end_search();
                    s.location_input = Some(s.location.editable_text());
                    s.location_completion = None;
                }
                self.sender.focus("location-bar");
            }
            Message::EditLocationInput(id, text) => {
                let sender = self.sender.clone();
                if let Some(s) = self.session_mut(id) {
                    // Completed after typing only, so deleting never fights the completion.
                    let grew = text.len() > s.location_input.as_ref().map_or(0, String::len);
                    s.location_input = Some(text.clone());
                    s.location_completion = None;
                    if grew {
                        let current = s.location.clone();
                        meridian_loop::Task::start(async move {
                            let typed = text.clone();
                            let suffix = blocking::unblock(move || {
                                crate::location::folder_completion(&typed, &current)
                            })
                            .await;
                            if let Some(suffix) = suffix {
                                sender.send(Message::LocationCompleted(id, text, suffix));
                            }
                        })
                        .detach();
                    }
                }
            }
            Message::LocationCompleted(id, typed, suffix) => {
                if let Some(s) = self.session_mut(id)
                    && s.location_input.as_ref() == Some(&typed)
                {
                    s.location_completion = Some(suffix);
                }
            }
            Message::SubmitLocation(id) => {
                let found = self.session_mut(id).and_then(|s| {
                    let typed = s.location_input.take()?;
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
            Message::CancelEditLocation(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.location_input = None;
                    s.location_completion = None;
                }
            }
            Message::SortMenu(id, open) => {
                if let Some(s) = self.session_mut(id) {
                    s.sort_menu = open;
                }
            }
            Message::Zoom(id, inward) => {
                if let Some(s) = self.session_mut(id) {
                    s.grid_zoom =
                        crate::ui::zoomed(&crate::ui::GRID_ZOOM_SIZES, s.grid_zoom, inward);
                    let size = s.grid_zoom;
                    crate::prefs::change_views(|v| v.grid_zoom = size);
                }
            }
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
            Message::ConfirmNewFolder(id) => {
                let made = self.session_mut(id).and_then(|s| {
                    let name = s.new_folder.take()?;
                    let path = s.location.as_path()?.join(name.trim());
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
            Message::Cancel(id) => {
                self.finish_session(id, Err(PortalError::Cancelled("cancelled".into())));
            }
        }
    }

    fn view(&self, cx: &Context) -> Vec<Surface<Message>> {
        let corner_scale = cx.style().corner_scale;
        self.sessions
            .iter()
            .map(|s| {
                let id = s.id;
                let opts = WindowOptions {
                    title: s.title.clone(),
                    app_id: format!("{APP_ID}.Chooser"),
                    size: (920, 620),
                    least: (420, 360),
                    parent: s.parent.clone(),
                    modal: s.modal,
                    ..WindowOptions::default()
                };
                s.chrome.window(
                    ("portal-chooser", id),
                    opts,
                    chooser_body(s, &self.devices),
                    move |told| Message::Chrome(id, told),
                    Message::Cancel(id),
                    corner_scale,
                )
            })
            .collect()
    }
}

impl ChooserSession {
    /// Ends the search it shows, going back to the folder's files.
    fn end_search(&mut self) {
        self.search_cancel.store(true, Ordering::Relaxed);
        self.search_gen += 1;
        self.searching = false;
        self.search_results = None;
        self.search_open = false;
        self.search_text.clear();
    }

    /// Whether a search is typed and the files it finds are shown.
    fn searched(&self) -> bool {
        self.search_open && !self.search_text.trim().is_empty()
    }

    fn visible_entries(&self) -> Vec<FileEntry> {
        let dir_only = matches!(
            self.mode,
            Mode::Open {
                directory: true,
                ..
            }
        );
        let filter = self.filters.get(self.active_filter);

        self.search_results
            .as_ref()
            .unwrap_or(&self.entries)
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
            .collect()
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

fn build_session(id: u64, req: Request, chrome: AppWindow) -> ChooserSession {
    let vp = crate::prefs::views();
    let parent = req.parent.as_ref().and_then(|p| match p {
        WindowIdentifierType::Wayland(handle) => Some(handle.clone()),
        _ => None,
    });
    let (mode, accept_label, modal, mut filters, current_filter, choices, start, save_name) =
        match req.kind {
            Kind::Open(o) => (
                Mode::Open {
                    multiple: o.multiple().unwrap_or(false),
                    directory: o.directory().unwrap_or(false),
                },
                o.accept_label().map(str::to_owned),
                o.modal().unwrap_or(true),
                o.filters().to_vec(),
                o.current_filter().cloned(),
                o.choices().to_vec(),
                o.current_folder().map(|p| p.as_ref().to_path_buf()),
                String::new(),
            ),
            Kind::Save(o) => {
                let start = o
                    .current_file()
                    .and_then(|f| f.as_ref().parent().map(Path::to_path_buf))
                    .or_else(|| o.current_folder().map(|p| p.as_ref().to_path_buf()));
                let name = o
                    .current_name()
                    .and_then(|n| Path::new(n).file_name())
                    .or_else(|| o.current_file().and_then(|f| f.as_ref().file_name()))
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                (
                    Mode::Save,
                    o.accept_label().map(str::to_owned),
                    o.modal().unwrap_or(true),
                    o.filters().to_vec(),
                    o.current_filter().cloned(),
                    o.choices().to_vec(),
                    start,
                    name,
                )
            }
            Kind::SaveFiles(o) => (
                Mode::SaveFiles(o.files().iter().map(|f| f.as_ref().to_path_buf()).collect()),
                o.accept_label().map(str::to_owned),
                o.modal().unwrap_or(true),
                Vec::new(),
                None,
                o.choices().to_vec(),
                o.current_folder().map(|p| p.as_ref().to_path_buf()),
                String::new(),
            ),
        };

    if let Some(cur) = &current_filter
        && !filters.contains(cur)
    {
        filters.push(cur.clone());
    }
    let active_filter = current_filter
        .as_ref()
        .and_then(|cur| filters.iter().position(|f| f == cur))
        .unwrap_or(0);

    let start_dir = start.filter(|p| p.is_dir()).unwrap_or_else(user::home);
    let start_loc = Location::Path(start_dir);

    let mut choice_values = HashMap::new();
    for c in &choices {
        choice_values.insert(c.id().to_owned(), c.initial_selection().to_owned());
    }

    let accept = accept_label
        .map(|s| s.replace('_', ""))
        .unwrap_or_else(|| match mode {
            Mode::Open {
                directory: true, ..
            } => tr!("choose"),
            Mode::Open { .. } => tr!("open"),
            Mode::Save | Mode::SaveFiles(_) => tr!("save"),
        });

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
        entries: Vec::new(),
        selection: Selection::default(),
        view_mode: vp.chooser_view_mode,
        sort_key: vp.chooser_sort_key,
        sort_reversed: vp.chooser_sort_reversed,
        show_hidden: vp.show_hidden,
        search_open: false,
        search_text: String::new(),
        search_results: None,
        searching: false,
        search_cancel: Arc::new(AtomicBool::new(false)),
        search_gen: 0,
        save_name,
        error: None,
        chrome,
        location_input: None,
        location_completion: None,
        sort_menu: false,
        grid_zoom: vp.grid_zoom,
        new_folder: None,
        replacing: None,
        replace_agreed: Vec::new(),
        select_after: None,
        last_click: None,
        reply: Some(req.reply),
    }
}

fn chooser_body(s: &ChooserSession, devices: &[DiskDevice]) -> Body<Message> {
    let id = s.id;
    let crumbs: Vec<Crumb<Message>> = s
        .location
        .crumbs()
        .into_iter()
        .map(|(ic, name, target)| Crumb {
            icon: ic,
            name,
            open: Message::Navigate(id, target),
        })
        .collect();

    let middle: View<Message> = if s.search_open {
        search_entry(&s.search_text, tr!("search-folder"), move |t| {
            Message::SearchInput(id, t)
        })
        .max_width(360.0)
        .min_size(200.0, 34.0)
        .shortcut("Escape", Message::ToggleSearch(id))
        .key("search-bar")
    } else if let Some(typed) = &s.location_input {
        // The location typed on a pill in place of the path's, the edit
        // button lit on its own pill beside it.
        let field = |least: f32| {
            let field = entry(typed)
                .placeholder(tr!("enter-location"))
                .completion(s.location_completion.as_deref().unwrap_or_default())
                .on_input(move |t| Message::EditLocationInput(id, t))
                .on_submit(Message::SubmitLocation(id))
                .align(Align::Fill, Align::Center)
                .autofocus()
                .shortcut("Escape", Message::CancelEditLocation(id));
            pill(
                field,
                Insets {
                    left: 12.0,
                    ..Insets::all(3.0)
                },
            )
            .min_size(least, 0.0)
            .expand_width()
            .focus_within()
        };
        let done = icon_button("document-edit-symbolic", tr!("edit-location"))
            .small()
            .on_press(Message::CancelEditLocation(id));
        row![
            first_fitting([field(crate::ui::toolbar::LOCATION_WIDE), field(0.0)])
                .key("location-bar"),
            capsule([done]),
        ]
        .spacing(8.0)
        .max_width(460.0)
        .into()
    } else {
        let edit = icon_button("document-edit-symbolic", tr!("edit-location"))
            .flat()
            .small()
            .on_press(Message::StartEditLocation(id));
        row![path_bar(crumbs), capsule([edit])]
            .spacing(8.0)
            .max_width(460.0)
            .align(Align::Center, Align::Center)
            .into()
    };

    let can_back = s.history_pos > 0;
    let can_forward = s.history_pos + 1 < s.history.len();
    let has_parent = s.location.parent().is_some();
    let back = icon_button("go-previous-symbolic", tr!("back"))
        .enabled(can_back)
        .on_press_maybe(can_back.then_some(Message::GoBack(id)));
    let forward = icon_button("go-next-symbolic", tr!("forward"))
        .enabled(can_forward)
        .on_press_maybe(can_forward.then_some(Message::GoForward(id)));
    let up = icon_button("go-up-symbolic", tr!("parent-folder"))
        .enabled(has_parent)
        .on_press_maybe(has_parent.then_some(Message::GoUp(id)));
    // The Computer page is no folder: nothing to search, no order to
    // choose, nothing to pick or save in.
    let computer = s.location == Location::Computer;
    let search = icon_button("system-search-symbolic", tr!("search"))
        .enabled(!computer)
        .on_press_maybe((!computer).then_some(Message::ToggleSearch(id)));
    let other_view = match s.view_mode {
        ViewMode::Grid => ViewMode::List,
        _ => ViewMode::Grid,
    };
    let switch_view =
        icon_button(other_view.icon(), other_view.label()).on_press(Message::ToggleView(id));
    let makes_folders = matches!(
        s.mode,
        Mode::Save
            | Mode::SaveFiles(_)
            | Mode::Open {
                directory: true,
                ..
            }
    );

    let mut menu = Vec::new();
    if !computer {
        menu.push(MenuItem::new(tr!("sort"), Message::SortMenu(id, true)).opens_submenu());
    }
    menu.push(
        MenuItem::new(tr!("show-hidden-files"), Message::ToggleHidden(id)).checked(s.show_hidden),
    );
    if s.view_mode == ViewMode::Grid && !computer {
        menu.extend([
            MenuItem::new(tr!("larger-icons"), Message::Zoom(id, true)),
            MenuItem::new(tr!("smaller-icons"), Message::Zoom(id, false)),
        ]);
    }
    let sorts = [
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
    .collect();

    let place_row = |icon: &str, name: String, location: Location| {
        sidebar_item(
            icon,
            name,
            s.location == location,
            Message::Navigate(id, location),
        )
    };
    // The window's places but the trash, which holds nothing to choose.
    let places: Vec<View<Message>> = crate::ui::sidebar::places()
        .into_iter()
        .filter(|(_, _, location)| *location != Location::Trash)
        .map(|(icon, name, location)| place_row(icon, name, location))
        .collect();
    let marked: Vec<View<Message>> = crate::ui::sidebar::bookmarked()
        .into_iter()
        .map(|(icon, name, location, _)| place_row(icon, name, location))
        .collect();
    let hidden = crate::prefs::hidden_places();
    let is_hidden = |key: &str| hidden.iter().any(|h| h == key);
    let disks: Vec<View<Message>> = if is_hidden("section:devices") {
        Vec::new()
    } else {
        devices
            .iter()
            .filter(|dev| !dev.is_system && !is_hidden(&dev.id))
            .map(|dev| {
                let symbol = if dev.is_encrypted && !dev.is_mounted {
                    "changes-prevent-symbolic"
                } else if dev.can_eject {
                    "drive-removable-media-symbolic"
                } else {
                    "drive-harddisk-symbolic"
                };
                let chosen = dev
                    .mount_point
                    .as_ref()
                    .is_some_and(|mp| s.location == Location::Path(mp.clone()));
                let row = sidebar_item(
                    symbol,
                    dev.name.clone(),
                    chosen,
                    Message::ActivateDevice(id, Box::new(dev.clone())),
                )
                .tooltip(dev.tooltip());
                if dev.is_mounted {
                    row
                } else {
                    row.opacity(DISABLED)
                }
            })
            .collect()
    };
    // A tag lists files from anywhere: something to open, nowhere to save.
    let opening = matches!(s.mode, Mode::Open { .. });
    let tagged: Vec<View<Message>> =
        if opening && crate::prefs::views().use_tags && !is_hidden("section:tags") {
            crate::tags::all()
                .into_iter()
                .filter(|tag| !is_hidden(&Location::Tag(tag.name.clone()).to_uri()))
                .map(|tag| {
                    let location = Location::Tag(tag.name.clone());
                    let chosen = s.location == location;
                    let content = crate::ui::sidebar::tag_content(&tag);
                    let item = overlay![if chosen {
                        content.foreground(paint::ACCENT_TEXT)
                    } else {
                        content
                    }]
                    .min_size(0.0, 40.0)
                    .radius(8.0)
                    .hover_background(paint::LIST_ROW_HOVER)
                    .pressed_background(paint::LIST_ROW_PRESSED)
                    .on_press(Message::Navigate(id, location))
                    .accessible_name(tag.name.clone());
                    if chosen {
                        item.background(Paint::Foreground(0.1))
                    } else {
                        item
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
    let mut sections = vec![(sidebar_title(tr!("places")), places)];
    for (title, rows) in [
        (tr!("bookmarks"), marked),
        (tr!("devices"), disks),
        (tr!("tags"), tagged),
    ] {
        if !rows.is_empty() {
            sections.push((sidebar_title(title), rows));
        }
    }
    let side = sidebar(sections);

    let visible: Rc<[FileEntry]> = s.visible_entries().into();
    let thumbnails = crate::prefs::thumbnails_for(&s.location);
    let list_area: View<Message> = if computer {
        let actions = crate::ui::views::ComputerActions {
            activate: Rc::new(move |dev: &DiskDevice| {
                Message::ActivateDevice(id, Box::new(dev.clone()))
            }),
            eject: None,
            menu: None,
            show_hidden: None,
        };
        crate::ui::views::computer_page(devices, s.view_mode == ViewMode::List, actions)
    } else if visible.is_empty() && s.searched() && s.searching {
        overlay![spinner().align(Align::Center, Align::Center)].expand()
    } else if visible.is_empty() && s.searched() {
        empty_state("system-search-symbolic", tr!("no-results-found"))
            .description(tr!("try-a-different-search-term-or"))
            .into()
    } else if visible.is_empty() {
        empty_state("folder-open-symbolic", tr!("folder-is-empty")).into()
    } else if s.view_mode == ViewMode::Grid {
        let sel = s.selection.clone();
        #[expect(clippy::cast_precision_loss, reason = "an icon size")]
        let zoom = s.grid_zoom as f32;
        let cell = crate::ui::views::grid_cell(zoom, 0.0);
        let grid = lazy_grid(4, visible.len(), cell, move |idx| {
            let e = &visible[idx];
            let chosen = sel.is_chosen(idx);
            if thumbnails {
                crate::thumbnails::want(e, idx);
            }
            let ic: View<Message> = crate::ui::views::file_icon(e, zoom, 8.0);
            overlay![
                column![
                    ic.align(Align::Center, Align::Start),
                    label(e.display_name.clone())
                        .ellipsize_in_middle()
                        .max_lines(2)
                        .centered()
                        .max_text_width(cell.0 - 16.0)
                        .align(Align::Center, Align::Start),
                ]
                .spacing(6.0)
                .margin(Insets::all(8.0))
            ]
            .radius(10.0)
            .selected(chosen)
            .washed_item(chosen)
            .on_press(Message::ItemClick(id, idx))
            .key(e.path.clone())
        })
        .spacing(6.0)
        .fit_columns(2, 8);
        scroll(Axis::Down, grid.margin(Insets::all(10.0)))
            .expand()
            .into()
    } else {
        // Search results come from folders in this one too: where each is
        // shows beside its name.
        let searched = s.search_results.is_some();
        let column = |title, width, align| TableColumn {
            title,
            width,
            align,
            resizable: false,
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
        let sel = s.selection.clone();
        let vis_cell = Rc::clone(&visible);
        let sorted_by = |kind| kinds.iter().position(|&k| k == kind).unwrap_or(0);
        let sorted = Some(Sorted {
            column: match s.sort_key {
                SortKey::Size => sorted_by(Shown::Size),
                SortKey::Modified => sorted_by(Shown::Modified),
                _ => 0,
            },
            ascending: !s.sort_reversed,
        });
        let kinds: Rc<[Shown]> = kinds.into();
        let sorting = Rc::clone(&kinds);
        View::from(
            table(
                &cols,
                visible.len(),
                sorted,
                move |st| {
                    let key = match sorting.get(st.column) {
                        Some(Shown::Size) => SortKey::Size,
                        Some(Shown::Modified) => SortKey::Modified,
                        _ => SortKey::Name,
                    };
                    Message::SetSort(id, key, !st.ascending)
                },
                move |idx, _| Message::ItemClick(id, idx),
                move |idx| sel.is_chosen(idx),
                move |row_idx, col_idx| {
                    let e = &vis_cell[row_idx];
                    match kinds.get(col_idx).copied().unwrap_or(Shown::Name) {
                        Shown::Name => row![
                            {
                                if thumbnails {
                                    crate::thumbnails::want(e, row_idx);
                                }
                                crate::ui::views::file_icon(e, 20.0, 4.0)
                                    .align(Align::Center, Align::Center)
                            },
                            label(e.display_name.clone())
                                .ellipsize_in_middle()
                                .expand_width(),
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
                        .ellipsize()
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
                                .map(crate::prefs::date)
                                .unwrap_or_default(),
                        )
                        .font(Font::SMALL)
                        .opacity(DIM)
                        .into(),
                    }
                },
            )
            .row_spacing(8.0)
            .washed(),
        )
        .margin(Insets {
            top: 0.0,
            right: 12.0,
            bottom: 8.0,
            left: 12.0,
        })
    };

    let save_input = matches!(s.mode, Mode::Save).then(|| {
        overlay![
            entry(&s.save_name)
                .placeholder(tr!("file-name"))
                .on_input(move |t| Message::SaveNameInput(id, t))
                .on_submit(Message::Accept(id))
                .margin(Insets::x(12.0))
                .align(Align::Fill, Align::Center)
        ]
        .min_size(200.0, 34.0)
        .radius(17.0)
        .background(Paint::Foreground(0.08))
        .expand_width()
    });

    let filter_picker = (!s.filters.is_empty()).then(|| {
        let names: Vec<String> = s.filters.iter().map(|f| f.label().to_owned()).collect();
        combo_row(tr!("filter"), &names, s.active_filter, move |idx| {
            Message::SelectFilter(id, idx)
        })
        .max_width(240.0)
    });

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

    let footer = column![
        ..s.error
            .as_ref()
            .map(|e| label(e.clone()).font(Font::SMALL).color(paint::ERROR_TEXT)),
        ..(!choice_controls.is_empty()).then(|| column(choice_controls).spacing(4.0)),
        row![
            ..filter_picker,
            ..save_input,
            empty().expand_width(),
            button(tr!("cancel")).on_press(Message::Cancel(id)),
            button(s.accept_label.clone())
                .suggested()
                .enabled(!computer)
                .on_press_maybe((!computer).then_some(Message::Accept(id))),
        ]
        .spacing(8.0)
        .align(Align::Fill, Align::Center),
    ]
    .spacing(8.0)
    .margin(Insets {
        top: 12.0,
        right: 16.0,
        bottom: 12.0,
        left: 16.0,
    });

    let content = column![
        list_area.expand(),
        empty()
            .min_size(0.0, 1.0)
            .background(Paint::Foreground(meridian_style::LINE))
            .expand_width(),
        footer,
    ]
    .margin(Insets {
        top: TOOLBAR,
        ..Insets::default()
    });

    let mut page = Page::new(content)
        .leading(back)
        .leading(forward)
        .up(up)
        .middle(middle)
        .action(search);
    if makes_folders {
        page = page.action(
            icon_button("folder-new-symbolic", tr!("new-folder"))
                .on_press(Message::OpenNewFolder(id)),
        );
    }
    page = page.action(switch_view).menu(menu);
    if s.sort_menu {
        page = page.submenu(tr!("sort"), Message::SortMenu(id, false), vec![sorts]);
    }

    let mut body = Body::sidebar(side, page);
    if let Some(name) = &s.new_folder {
        body = body.over([scrim(None), new_folder_dialog(s, name)]);
    }
    if let Some(replacing) = &s.replacing {
        body = body.over([scrim(None), replace_dialog(s, replacing)]);
    }
    [
        ("Escape", Message::Cancel(id)),
        ("<Control>h", Message::ToggleHidden(id)),
        ("<Control>f", Message::ToggleSearch(id)),
        ("<Control>l", Message::StartEditLocation(id)),
        ("<Alt>Left", Message::GoBack(id)),
        ("<Alt>Right", Message::GoForward(id)),
        ("<Alt>Up", Message::GoUp(id)),
        ("<Control>plus", Message::Zoom(id, true)),
        ("<Control>equal", Message::Zoom(id, true)),
        ("<Control>minus", Message::Zoom(id, false)),
    ]
    .into_iter()
    .fold(body, |body, (accelerator, told)| {
        body.shortcut(accelerator, told)
    })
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
        Verdict::Warning(warning) => (true, Some(warning)),
        Verdict::Error(error) => (false, (!error.is_empty()).then_some(error)),
    };
    let (valid, note) = if valid && dir.is_some_and(|dir| dir.join(name.trim()).exists()) {
        (false, Some(tr!("a-folder-with-this-name-already")))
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
        ..note.map(|note| label(note).font(Font::SMALL).color(paint::ERROR_TEXT)),
    ]
    .spacing(8.0)
    .margin(Insets {
        top: 0.0,
        right: 20.0,
        bottom: 16.0,
        left: 20.0,
    });
    form_dialog(
        tr!("new-folder"),
        400.0,
        (tr!("cancel"), Message::DismissNewFolder(id)),
        (tr!("create"), confirm),
        content,
    )
}

#[cfg(test)]
mod tests {
    use ashpd::desktop::file_chooser::FileFilter;

    use super::{filter_matches, taken};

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
}
