//! Window lifecycle, chrome assembly, and keyboard shortcuts for [`SpiralApp`].

use super::SpiralApp;
use super::desktop;
use super::details;
use super::dialogs;
use super::launch;
use super::loading::is_hidden_path;
use super::sidebar;
use super::toolbar;
use super::views;
use crate::config::APP_ID;
use crate::enums::ViewMode;
use crate::location::Location;
use crate::sort;
use crate::tr;
use crate::ui::state::Message;
use crate::ui::state::PaneState;
use crate::ui::state::TabState;
use crate::ui::state::WindowId;
use crate::ui::state::WindowKind;
use crate::ui::state::WindowState;
use meridian_toolkit::Body;
use meridian_toolkit::ExtraWindow;
use meridian_toolkit::MenuItem;
use meridian_toolkit::Page;
use meridian_toolkit::ShortcutSection;
use meridian_toolkit::surface::Surface;
use meridian_toolkit::surface::WindowOptions;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

impl SpiralApp {
    pub(super) fn shortcut_sections() -> Vec<ShortcutSection> {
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

    pub(super) fn open_window(&mut self, start: Location) -> WindowId {
        self.open_window_with_select(start, Vec::new())
    }

    pub(super) fn open_window_with_select(
        &mut self,
        start: Location,
        mut select: Vec<PathBuf>,
    ) -> WindowId {
        let (start, single) = launch::split_file_target(start);
        if let Some(path) = single {
            select.push(path);
        }
        self.open_window_as_with_select(start, WindowKind::Window, select)
    }

    pub(super) fn open_window_as(&mut self, start: Location, kind: WindowKind) -> WindowId {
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
        sort::sort_entries(&mut entries, sort_key, sort_reversed, folders_first);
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
    pub(super) fn open_window_holding(&mut self, tab: TabState, kind: WindowKind) -> WindowId {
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

    pub(super) fn close_window(&mut self, wid: WindowId) {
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

    pub(super) fn desktop_window_surfaces(
        &self,
        win: &WindowState,
        clock_24h: bool,
    ) -> Vec<Surface<Message>> {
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
        let details_view = details::build(win, &self.thumbnails, self.clock_24h);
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

    pub(super) fn file_extra_window(
        &self,
        win: &WindowState,
        wp: (u32, u32, bool),
    ) -> ExtraWindow<Message> {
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

    pub(super) fn on_window_changed(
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

    pub(super) fn on_toggle_details(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.details_visible = !w.details_visible;
            let info = w.details_visible;
            crate::prefs::change_window(move |wp| wp.details_visible = info);
        }
        self.refresh_details_metadata(wid);
    }

    pub(super) fn on_quit(&mut self) {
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

    pub(super) fn on_new_window(&mut self, loc: Option<Location>) {
        let target = loc.unwrap_or_else(Self::default_start_location);
        if self.desktop.is_some() {
            desktop::open_in_files(&target);
        } else {
            self.open_window(target);
        }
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
