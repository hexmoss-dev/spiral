//! Global menu bar definition for Spiral windows, published over
//! `meridian-app-menu-v1` and folded into the in-window menu when no panel
//! host is active.

use meridian_toolkit::{MenuItem, TopMenu};

use crate::enums::ViewMode;
use crate::location::Location;
use crate::ops::JobManager;
use crate::tr;
use crate::ui::state::{Message, PaneState, WindowId, WindowState};
use crate::ui::toolbar;

struct MenuContext<'a> {
    win: &'a WindowState,
    wid: WindowId,
    pane: &'a PaneState,
    files: bool,
    browsable: bool,
    is_dir_path: bool,
    in_trash: bool,
    has_selection: bool,
    can_open_folders: bool,
    has_entries: bool,
}

impl<'a> MenuContext<'a> {
    fn new(win: &'a WindowState) -> Self {
        let pane = win.pane();
        let selected = pane.selected_entries();
        let has_selection = !selected.is_empty();
        let can_open_folders = has_selection
            && selected
                .iter()
                .all(|entry| entry.target_location().is_some());
        Self {
            win,
            wid: win.id,
            pane,
            files: pane.location != Location::Computer,
            browsable: pane.supports_selection_mode(),
            is_dir_path: pane.location.as_path().is_some(),
            in_trash: pane.location == Location::Trash,
            has_selection,
            can_open_folders,
            has_entries: !pane.visible_entries().is_empty(),
        }
    }

    fn can_mutate_selection(&self) -> bool {
        self.has_selection && self.browsable && !self.in_trash
    }

    fn can_properties(&self) -> bool {
        self.has_selection || self.is_dir_path
    }

    fn can_bookmark(&self) -> bool {
        self.is_dir_path && !crate::bookmarks::contains(&self.pane.location)
    }
}

pub(super) fn app_menu_preferences(win_id: WindowId) -> MenuItem<Message> {
    MenuItem::new(tr!("preferences"), Message::OpenPreferences(win_id)).shortcut("<Control>comma")
}

pub(super) fn build(win: &WindowState, jobs: &JobManager) -> Vec<TopMenu<Message>> {
    let ctx = MenuContext::new(win);
    vec![
        file_menu(&ctx),
        edit_menu(&ctx, jobs),
        view_menu(&ctx),
        go_menu(&ctx),
        window_menu(&ctx),
    ]
}

fn file_menu(ctx: &MenuContext<'_>) -> TopMenu<Message> {
    let wid = ctx.wid;
    TopMenu::new(
        tr!("file"),
        [
            vec![
                MenuItem::new(tr!("new-window"), Message::NewWindow(None)).shortcut("<Control>n"),
                MenuItem::new(tr!("new-tab"), Message::NewTab(wid, None)).shortcut("<Control>t"),
                MenuItem::new(tr!("new-folder-2"), Message::OpenNewFolder(wid))
                    .shortcut("<Control><Shift>n")
                    .enabled(ctx.is_dir_path),
            ],
            vec![
                MenuItem::new(tr!("open"), Message::OpenSelected(wid))
                    .shortcut("<Control>o")
                    .enabled(ctx.has_selection),
                MenuItem::new(tr!("open-in-new-tab"), Message::OpenInNewTabs(wid))
                    .shortcut("<Control>Return")
                    .enabled(ctx.can_open_folders),
                MenuItem::new(tr!("open-in-new-window"), Message::OpenInNewWindows(wid))
                    .shortcut("<Shift>Return")
                    .enabled(ctx.can_open_folders),
            ],
            vec![
                MenuItem::new(tr!("properties"), Message::OpenProperties(wid, None))
                    .shortcut("<Alt>Return")
                    .enabled(ctx.can_properties()),
            ],
            vec![
                MenuItem::new(tr!("close-tab"), Message::CloseActiveTab(wid))
                    .shortcut("<Control>w"),
                MenuItem::new(tr!("close-window"), Message::CloseWindow(wid))
                    .shortcut("<Control><Shift>w"),
            ],
        ],
    )
    .mnemonic('f')
}

fn edit_menu(ctx: &MenuContext<'_>, jobs: &JobManager) -> TopMenu<Message> {
    let wid = ctx.wid;
    let can_mutate = ctx.can_mutate_selection();
    let can_select = ctx.browsable && ctx.has_entries;
    TopMenu::new(
        tr!("edit"),
        [
            vec![
                MenuItem::new(tr!("undo"), Message::Undo(wid))
                    .shortcut("<Control>z")
                    .enabled(jobs.can_undo()),
                MenuItem::new(tr!("redo"), Message::Redo(wid))
                    .shortcut("<Control><Shift>z")
                    .enabled(jobs.can_redo()),
            ],
            vec![
                MenuItem::new(tr!("cut"), Message::CutSelected(wid))
                    .shortcut("<Control>x")
                    .enabled(can_mutate),
                MenuItem::new(tr!("copy-2"), Message::CopySelected(wid))
                    .shortcut("<Control>c")
                    .enabled(ctx.has_selection && ctx.browsable),
                MenuItem::new(tr!("paste"), Message::Paste(wid))
                    .shortcut("<Control>v")
                    .enabled(ctx.is_dir_path),
            ],
            vec![
                MenuItem::new(tr!("select-all"), Message::SelectAll(wid))
                    .shortcut("<Control>a")
                    .enabled(can_select),
                MenuItem::new(tr!("invert-selection"), Message::InvertSelection(wid))
                    .shortcut("<Control><Shift>i")
                    .enabled(can_select),
            ],
            vec![
                MenuItem::new(tr!("rename-2"), Message::OpenRename(wid))
                    .shortcut("F2")
                    .enabled(can_mutate),
                MenuItem::new(tr!("move-to-trash"), Message::TrashSelected(wid))
                    .shortcut("Delete")
                    .enabled(can_mutate)
                    .destructive(),
            ],
            vec![
                MenuItem::new(tr!("search"), Message::ToggleSearch(wid))
                    .shortcut("<Control>f")
                    .enabled(ctx.files),
            ],
        ],
    )
    .mnemonic('e')
}

fn view_mode_items(ctx: &MenuContext<'_>) -> Vec<MenuItem<Message>> {
    let wid = ctx.wid;
    let pane = ctx.pane;
    [
        (tr!("grid"), ViewMode::Grid, "<Control>1"),
        (tr!("list"), ViewMode::List, "<Control>2"),
        (tr!("columns"), ViewMode::Columns, "<Control>3"),
    ]
    .into_iter()
    .filter(|(_, mode, _)| {
        *mode != ViewMode::Columns
            || (ctx.files && (crate::prefs::column_view() || pane.view_mode == ViewMode::Columns))
    })
    .map(|(label, mode, accel)| {
        let selected = if ctx.files {
            pane.view_mode == mode
        } else {
            match mode {
                ViewMode::Grid => !pane.computer_list_mode,
                ViewMode::List => pane.computer_list_mode,
                ViewMode::Columns => false,
            }
        };
        MenuItem::new(label, Message::SetViewMode(wid, mode))
            .radio(selected)
            .shortcut(accel)
    })
    .collect()
}

fn view_mode_options(ctx: &MenuContext<'_>) -> Option<Vec<MenuItem<Message>>> {
    if !ctx.files {
        return None;
    }
    match ctx.pane.view_mode {
        ViewMode::List => Some(vec![MenuItem::new(
            tr!("visible-columns-2"),
            Message::OpenVisibleColumns(ctx.wid),
        )]),
        ViewMode::Grid => Some(vec![MenuItem::new(
            tr!("captions-2"),
            Message::OpenCaptions(ctx.wid),
        )]),
        ViewMode::Columns => None,
    }
}

fn view_menu(ctx: &MenuContext<'_>) -> TopMenu<Message> {
    let wid = ctx.wid;
    let pane = ctx.pane;
    let win = ctx.win;
    let mut sections = vec![
        view_mode_items(ctx),
        vec![
            MenuItem::submenu(tr!("sort"), [toolbar::sort_menu_items(wid, pane)])
                .enabled(ctx.files),
            MenuItem::new(tr!("show-hidden-files"), Message::ToggleHidden(wid))
                .checked(pane.show_hidden)
                .shortcut("<Control>h")
                .enabled(ctx.files),
        ],
        vec![
            MenuItem::new(tr!("larger-icons"), Message::ZoomIn(wid))
                .shortcut("<Control>plus")
                .enabled(ctx.files),
            MenuItem::new(tr!("smaller-icons"), Message::ZoomOut(wid))
                .shortcut("<Control>minus")
                .enabled(ctx.files),
            MenuItem::new(tr!("normal-size"), Message::ZoomReset(wid))
                .shortcut("<Control>0")
                .enabled(ctx.files),
        ],
    ];
    if let Some(options) = view_mode_options(ctx) {
        sections.push(options);
    }
    sections.push(vec![
        MenuItem::new(tr!("split-view"), Message::ToggleSplitPane(wid))
            .checked(win.tab().panes.len() > 1)
            .shortcut("F3")
            .enabled(!win.narrow),
        MenuItem::new(tr!("details"), Message::ToggleDetails(wid))
            .checked(win.details_visible)
            .shortcut("F8"),
    ]);
    sections.push(vec![
        MenuItem::new(tr!("reload"), Message::Reload(wid)).shortcut("<Control>r"),
    ]);
    TopMenu::new(tr!("view"), sections).mnemonic('v')
}

fn go_menu(ctx: &MenuContext<'_>) -> TopMenu<Message> {
    let wid = ctx.wid;
    let pane = ctx.pane;
    let active_pane = ctx.win.tab().active_pane;
    TopMenu::new(
        tr!("go"),
        [
            vec![
                MenuItem::new(tr!("back"), Message::GoBack(wid))
                    .shortcut("<Alt>Left")
                    .enabled(pane.can_go_back() || pane.search_open),
                MenuItem::new(tr!("forward"), Message::GoForward(wid))
                    .shortcut("<Alt>Right")
                    .enabled(pane.can_go_forward()),
                MenuItem::new(tr!("parent-folder"), Message::GoUp(wid))
                    .shortcut("<Alt>Up")
                    .enabled(pane.location.parent().is_some()),
            ],
            vec![
                MenuItem::new(
                    tr!("home"),
                    Message::Navigate(wid, active_pane, Location::home()),
                )
                .shortcut("<Alt>Home"),
                MenuItem::new(tr!("edit-location"), Message::StartEditLocation(wid))
                    .shortcut("<Control>l"),
            ],
            vec![
                MenuItem::new(
                    tr!("add-to-bookmarks"),
                    Message::AddBookmark(wid, pane.location.clone()),
                )
                .shortcut("<Control>d")
                .enabled(ctx.can_bookmark()),
            ],
        ],
    )
    .mnemonic('g')
}

fn window_menu(ctx: &MenuContext<'_>) -> TopMenu<Message> {
    let wid = ctx.wid;
    let win = ctx.win;
    let tabs = win.tabs.len().max(1);
    let next_tab = (win.active_tab + 1) % tabs;
    let prev_tab = (win.active_tab + tabs - 1) % tabs;
    TopMenu::new(
        tr!("window"),
        [
            vec![
                MenuItem::new(tr!("show-all-tabs"), Message::OpenTabOverview(wid))
                    .shortcut("<Control><Shift>o"),
                MenuItem::new(tr!("next-tab"), Message::SelectTab(wid, next_tab))
                    .shortcut("<Control>Page_Down")
                    .enabled(tabs > 1),
                MenuItem::new(tr!("previous-tab"), Message::SelectTab(wid, prev_tab))
                    .shortcut("<Control>Page_Up")
                    .enabled(tabs > 1),
            ],
            vec![
                MenuItem::new(tr!("reopen-closed-tab"), Message::RestoreClosedTab(wid))
                    .shortcut("<Control><Shift>t")
                    .enabled(!win.closed_tabs.is_empty()),
            ],
        ],
    )
    .mnemonic('w')
}

#[cfg(test)]
mod tests;
