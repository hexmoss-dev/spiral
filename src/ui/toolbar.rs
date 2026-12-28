//! Toolbar, path bar / location entry / search field, page menu, and tab bar.

use crate::tr;
use meridian_style::DIM;
use meridian_toolkit::{
    Align, Crumb, Insets, MenuItem, Page, PillAction, Role, Side, Spring, TabItem, View, Widget,
    WidgetAccess, WidgetInput, WidgetLayout, WidgetLook, WidgetMotion, button, capsule, empty,
    entry, first_fitting, icon, icon_button, overlay, path_bar_with, pill, row, tab_bar_items,
};

use crate::enums::{SortKey, ViewMode};
use crate::location::Location;
use crate::ops::JobManager;
use crate::ui::state::{Message, PaneState, WindowId, WindowState};

const SEARCH_MAX_WIDTH: f32 = 420.0;
const SEARCH_FIELD_WIDTH: f32 = 405.0;
const LOCATION_FIELD_WIDTH: f32 = 400.0;

fn field_width_sizer<M>(preferred: f32, height: f32) -> View<M> {
    first_fitting([
        empty().min_size(preferred, height),
        empty().min_size(0.0, height),
    ])
    .key("field-sizer")
}

/// Toolbar search input pill shared by the file manager and portal chooser.
pub(crate) fn search_pill<M: Clone + 'static>(
    text: &str,
    placeholder: String,
    on_input: impl Fn(String) -> M + 'static,
    clear_msg: M,
    escape_msg: M,
    key: impl std::hash::Hash,
) -> View<M> {
    let clear_size = meridian_toolkit::density_metrics().small_button;
    let has_text = !text.is_empty();
    let clear = has_text.then(|| {
        icon_button("edit-clear-symbolic", tr!("clear"))
            .on_toolbar()
            .focusable(false)
            .on_press(clear_msg)
            .fade_scaled(Spring::QUICK, 0.75)
            .align(Align::End, Align::Center)
            .key("clear")
    });
    let field_right = if has_text { clear_size + 6.0 } else { 9.0 };
    let input = entry(text)
        .placeholder(placeholder)
        .role(Role::SearchInput)
        .on_input(on_input)
        .autofocus()
        .expand_width()
        .align(Align::Fill, Align::Center)
        .margin(Insets {
            left: 22.0,
            right: field_right,
            ..Insets::default()
        })
        .key("field");
    let content = overlay![
        field_width_sizer(SEARCH_FIELD_WIDTH, clear_size),
        icon("system-search-symbolic", 16.0)
            .opacity(DIM)
            .align(Align::Start, Align::Center),
        input,
        ..clear,
    ];
    let bar = pill(
        content,
        Insets {
            left: 12.0,
            ..Insets::all(3.0)
        },
    )
    .max_width(SEARCH_MAX_WIDTH)
    .focus_within()
    .shortcut("Escape", escape_msg)
    .key(key);
    // Wrapping the pill leaves the middle lane's minimum width at zero so
    // centered_row keeps the search field mounted and focused during narrow resizes.
    overlay![bar]
        .max_width(SEARCH_MAX_WIDTH)
        .align(Align::Center, Align::Center)
        .key("search-bar-row")
        .into()
}

/// Toolbar location-edit pill and cancel toggle shared by the file manager and portal chooser.
pub(crate) fn location_edit_row<M: Clone + 'static>(
    text: &str,
    completion: Option<&str>,
    on_input: impl Fn(String) -> M + 'static,
    on_submit: M,
    on_cancel: M,
    key: impl std::hash::Hash,
) -> View<M> {
    let completion = completion.unwrap_or_default();
    let typed = entry(text)
        .placeholder(tr!("enter-location"))
        .completion(completion)
        .on_input(on_input)
        .on_submit(on_submit)
        .align(Align::Fill, Align::Center)
        .autofocus()
        .shortcut("Escape", on_cancel.clone());
    let field = pill(
        overlay![field_width_sizer(LOCATION_FIELD_WIDTH, 0.0), typed],
        Insets {
            left: 12.0,
            ..Insets::all(3.0)
        },
    )
    .expand_width()
    .focus_within()
    .key(key);
    let done = icon_button("document-edit-symbolic", tr!("edit-location"))
        .active(true)
        .on_press(on_cancel);
    row![field, capsule([done])]
        .spacing(8.0)
        .max_width(460.0)
        .align(Align::Center, Align::Center)
        .key("location-edit-row")
        .into()
}

/// The key of a window's search entry pill.
pub(crate) fn search_bar_key(win_id: WindowId) -> (&'static str, WindowId) {
    ("search-bar", win_id)
}

/// The key of a window's location entry pill.
pub(crate) fn location_bar_key(win_id: WindowId) -> (&'static str, WindowId) {
    ("location-bar", win_id)
}

/// Top gap below the toolbar before the floating tab strip begins.
pub(crate) const TABS_STRIP_TOP: f32 = 4.0;
/// Bottom gap below the tab strip before pane content begins.
pub(crate) const TABS_STRIP_BOTTOM: f32 = 8.0;

/// Vertical height reserved by the floating tab strip (top gap, capsule row, and bottom gap).
pub(crate) fn tabs_strip_clearance() -> f32 {
    TABS_STRIP_TOP + meridian_toolkit::density_metrics().capsule_height + TABS_STRIP_BOTTOM
}

/// Whether `pane` displays the floating bottom selection action pill.
pub(crate) fn has_selection_action_pill(pane: &PaneState) -> bool {
    pane.selection_mode
        && !matches!(
            pane.location,
            Location::Computer | Location::Network | Location::RemoteHost(_)
        )
}

fn selection_mode_actions(win_id: WindowId, pane: &PaneState) -> Vec<PillAction<Message>> {
    let has_sel = !pane.selection.is_empty();
    match pane.location {
        Location::Computer | Location::Network | Location::RemoteHost(_) => Vec::new(),
        Location::Trash => {
            let can_restore = has_sel
                && pane
                    .selected_entries()
                    .iter()
                    .all(|entry| entry.trash_original.is_some());
            vec![
                PillAction::new(
                    "edit-undo-symbolic",
                    tr!("restore"),
                    can_restore.then_some(Message::RestoreSelected(win_id)),
                ),
                PillAction::new(
                    "user-trash-symbolic",
                    tr!("delete-permanently"),
                    has_sel.then_some(Message::AskDeleteSelected(win_id)),
                )
                .destructive(),
            ]
        }
        _ => vec![
            PillAction::new(
                "edit-copy-symbolic",
                tr!("copy-2"),
                has_sel.then_some(Message::CopySelected(win_id)),
            ),
            PillAction::new(
                "edit-cut-symbolic",
                tr!("cut"),
                has_sel.then_some(Message::CutSelected(win_id)),
            ),
            PillAction::new(
                "user-trash-symbolic",
                tr!("trash"),
                has_sel.then_some(Message::TrashSelected(win_id)),
            )
            .destructive(),
        ],
    }
}

fn decorate_selection_mode(
    mut page: Page<Message>,
    win_id: WindowId,
    active_pane: &PaneState,
) -> Page<Message> {
    let count = active_pane.selection.len() as u32;
    let actions = selection_mode_actions(win_id, active_pane);
    page = page
        .title(tr!("count-selected", count = count))
        .action(button(tr!("select-all")).on_press(Message::SelectAll(win_id)))
        .action(
            button(tr!("done"))
                .suggested()
                .on_press(Message::ExitSelectionMode(win_id)),
        )
        .menu(vec![
            MenuItem::new(tr!("selection-mode"), Message::ToggleSelectionMode(win_id))
                .checked(true),
        ]);
    if !actions.is_empty() {
        page = page.action_pill(actions);
    }
    page
}

fn toolbar_leading(
    page: Page<Message>,
    win_id: WindowId,
    active_pane: &PaneState,
    narrow: bool,
    has_parent: bool,
) -> Page<Message> {
    let can_back = active_pane.can_go_back() || active_pane.search_open;
    let back_btn = icon_button("go-previous-symbolic", tr!("back"))
        .enabled(can_back)
        .on_press_maybe(can_back.then_some(Message::GoBack(win_id)));
    if narrow {
        return page.leading(back_btn);
    }
    let fwd_btn = icon_button("go-next-symbolic", tr!("forward"))
        .enabled(active_pane.can_go_forward())
        .on_press_maybe(
            active_pane
                .can_go_forward()
                .then_some(Message::GoForward(win_id)),
        );
    let up_btn = icon_button("go-up-symbolic", tr!("parent-folder"))
        .enabled(has_parent)
        .on_press_maybe(has_parent.then_some(Message::GoUp(win_id)));
    page.leading(back_btn).leading(fwd_btn).up(up_btn)
}

fn toolbar_path_bar(win_id: WindowId, pane_idx: usize, pane: &PaneState) -> View<Message> {
    let steps = pane.location.crumbs();
    let targets: Vec<Location> = steps.iter().map(|(_, _, target)| target.clone()).collect();
    let crumbs: Vec<Crumb<Message>> = steps
        .into_iter()
        .map(|(ic, name, target)| {
            let crumb = Crumb::new(name, Message::Navigate(win_id, pane_idx, target));
            match ic {
                Some(ic) => crumb.icon(ic),
                None => crumb,
            }
        })
        .collect();
    let edit_btn = icon_button("document-edit-symbolic", tr!("edit-location"))
        .active(false)
        .on_press(Message::StartEditLocation(win_id));
    let menu_targets = targets.clone();
    let path = path_bar_with(
        crumbs,
        move |at, x, y| Message::OpenCrumbMenu(win_id, menu_targets[at].clone(), (x, y)),
        move |at, step| match &targets[at] {
            target @ Location::Path(_) => {
                let opens = Message::Navigate(win_id, pane_idx, target.clone());
                crate::ui::views::drop_highlight(crate::ui::views::takes_files(
                    step,
                    win_id,
                    target.clone(),
                    Some(opens),
                ))
            }
            _ => step,
        },
    )
    .key("path-bar");
    row![path, capsule([edit_btn]).overflow_priority(u32::MAX - 1)]
        .spacing(8.0)
        .max_width(460.0)
        .align(Align::Center, Align::Center)
        .on_overflow(move |left| Message::EditLeftOut(win_id, !left.is_empty()))
        .key("path-bar-row")
        .into()
}

fn toolbar_middle(win_id: WindowId, pane_idx: usize, pane: &PaneState) -> View<Message> {
    if pane.search_open {
        let escape = if pane.searching {
            Message::Stop(win_id)
        } else {
            Message::ClearSearch(win_id)
        };
        return search_pill(
            &pane.search.text,
            tr!("search-files"),
            move |text| Message::SearchInput(win_id, text),
            Message::SearchInput(win_id, String::new()),
            escape,
            search_bar_key(win_id),
        )
        .shortcut("Down", Message::FocusSearchResults(win_id));
    }
    if pane.location_editing {
        return location_edit_row(
            &pane.location_input,
            pane.location_completion.as_deref(),
            move |t| Message::EditLocationInput(win_id, t),
            Message::SubmitLocation(win_id),
            Message::CancelEditLocation(win_id),
            location_bar_key(win_id),
        );
    }
    toolbar_path_bar(win_id, pane_idx, pane)
}

fn toolbar_actions(
    mut page: Page<Message>,
    win: &WindowState,
    jobs: &JobManager,
    narrow: bool,
) -> Page<Message> {
    let win_id = win.id;
    let active_pane = win.pane();
    if active_pane.location != Location::Computer {
        let search_btn = icon_button("system-search-symbolic", tr!("search"))
            .active(active_pane.search_open)
            .on_press(Message::ToggleSearch(win_id));
        page = page.action(search_btn);
    }
    if !narrow {
        let (view_icon, view_label) = if active_pane.location == Location::Computer {
            if active_pane.computer_list_mode {
                ("view-grid-symbolic", tr!("card-view"))
            } else {
                ("view-list-symbolic", tr!("list-view"))
            }
        } else {
            (
                active_pane.view_mode.next().icon(),
                active_pane.view_mode.next().label(),
            )
        };
        page = page
            .action(icon_button(view_icon, view_label).on_press(Message::CycleViewMode(win_id)));
    }
    if narrow && win.tabs.len() > 1 {
        page = page.action(
            button(win.tabs.len().to_string())
                .flat()
                .on_press(Message::OpenTabOverview(win_id))
                .tooltip(tr!("show-all-tabs"))
                .accessible_name(tr!("show-all-tabs")),
        );
    }
    if narrow && let Some(pct) = jobs.overall_progress() {
        let tip = tr!(
            "operations-percent",
            percent = format!("{}", (pct * 100.0).round() as u32)
        );
        page = page.action(
            icon_button("emblem-synchronizing-symbolic", tip).popover_on_press(
                Side::Bottom,
                crate::ui::jobs::jobs_list(jobs),
                None,
            ),
        );
    }
    page
}

fn toolbar_view_sections(
    win_id: WindowId,
    pane: &PaneState,
    files: bool,
) -> Vec<Vec<MenuItem<Message>>> {
    let modes: Vec<MenuItem<Message>> = [
        (tr!("grid"), ViewMode::Grid),
        (tr!("list"), ViewMode::List),
        (tr!("columns"), ViewMode::Columns),
    ]
    .into_iter()
    .filter(|(_, mode)| *mode != ViewMode::Columns || (files && crate::prefs::column_view()))
    .map(|(label, mode)| {
        let checked = if files {
            pane.view_mode == mode
        } else {
            match mode {
                ViewMode::Grid => !pane.computer_list_mode,
                ViewMode::List => pane.computer_list_mode,
                ViewMode::Columns => false,
            }
        };
        MenuItem::new(label, Message::SetViewMode(win_id, mode)).checked(checked)
    })
    .collect();
    let mut view_sections = vec![modes];
    if !files {
        return view_sections;
    }
    view_sections.push(vec![
        MenuItem::new(tr!("larger-icons"), Message::ZoomIn(win_id)),
        MenuItem::new(tr!("smaller-icons"), Message::ZoomOut(win_id)),
        MenuItem::new(tr!("normal-size"), Message::ZoomReset(win_id)),
    ]);
    match pane.view_mode {
        ViewMode::List => view_sections.push(vec![MenuItem::new(
            tr!("visible-columns-2"),
            Message::OpenVisibleColumns(win_id),
        )]),
        ViewMode::Grid => view_sections.push(vec![MenuItem::new(
            tr!("captions-2"),
            Message::OpenCaptions(win_id),
        )]),
        ViewMode::Columns => {}
    }
    view_sections
}

fn toolbar_sort_items(win_id: WindowId, pane: &PaneState) -> Vec<MenuItem<Message>> {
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
        let on = pane.sort_key == key
            && (pane.sort_reversed == reversed
                || !matches!(key, SortKey::Name | SortKey::Modified));
        MenuItem::new(label, Message::SetSort(win_id, key, reversed)).checked(on)
    })
    .collect()
}

fn toolbar_navigation_menu(
    win_id: WindowId,
    pane: &PaneState,
    narrow: bool,
    has_parent: bool,
    edit_in_menu: bool,
) -> Option<MenuItem<Message>> {
    if narrow {
        let mut nav = vec![
            MenuItem::new(tr!("parent-folder"), Message::GoUp(win_id)).enabled(has_parent),
            MenuItem::new(tr!("forward"), Message::GoForward(win_id))
                .enabled(pane.can_go_forward()),
        ];
        if edit_in_menu {
            nav.push(MenuItem::new(
                tr!("edit-location"),
                Message::StartEditLocation(win_id),
            ));
        }
        return Some(MenuItem::submenu(tr!("navigation"), vec![nav]));
    }
    edit_in_menu.then(|| MenuItem::new(tr!("edit-location"), Message::StartEditLocation(win_id)))
}

fn toolbar_page_menu(win: &WindowState, narrow: bool, has_parent: bool) -> Vec<MenuItem<Message>> {
    let win_id = win.id;
    let pane = win.pane();
    let files = pane.location != Location::Computer;
    let edit_in_menu = win.edit_left_out && !pane.location_editing && !pane.search_open;
    let mut page_menu: Vec<MenuItem<Message>> =
        toolbar_navigation_menu(win_id, pane, narrow, has_parent, edit_in_menu)
            .into_iter()
            .collect();
    page_menu.push(MenuItem::submenu(
        tr!("view"),
        toolbar_view_sections(win_id, pane, files),
    ));
    if files {
        page_menu.push(MenuItem::submenu(
            tr!("sort"),
            vec![toolbar_sort_items(win_id, pane)],
        ));
        page_menu.push(
            MenuItem::new(tr!("show-hidden-files"), Message::ToggleHidden(win_id))
                .checked(pane.show_hidden),
        );
        if pane.supports_selection_mode() {
            page_menu.push(
                MenuItem::new(tr!("selection-mode"), Message::ToggleSelectionMode(win_id))
                    .checked(pane.selection_mode),
            );
        }
    }
    if !narrow {
        page_menu.push(
            MenuItem::new(tr!("split-view"), Message::ToggleSplitPane(win_id))
                .checked(win.tab().panes.len() > 1),
        );
    }
    page_menu
}

/// Attach toolbar controls, middle bar, page menu, and selection action pill to `page`.
pub fn decorate(
    page: Page<Message>,
    win: &WindowState,
    jobs: &JobManager,
    narrow: bool,
) -> Page<Message> {
    let win_id = win.id;
    let active_pane = win.pane();
    if active_pane.selection_mode {
        return decorate_selection_mode(page, win_id, active_pane);
    }
    let has_parent = active_pane.location.parent().is_some();
    let page = toolbar_leading(page, win_id, active_pane, narrow, has_parent)
        .middle(toolbar_middle(win_id, win.tab().active_pane, active_pane));
    toolbar_actions(page, win, jobs, narrow).menu(toolbar_page_menu(win, narrow, has_parent))
}

/// Horizontal tab bar shown below the toolbar when a window has more than one tab, or
/// is `taking_tab` dragged from another window.
pub fn tabs_strip(
    win: &WindowState,
    taking_tab: bool,
    dragged: Option<usize>,
) -> Option<View<Message>> {
    if win.tabs.len() <= 1 && !taking_tab {
        return None;
    }
    let win_id = win.id;
    let count = win.tabs.len();
    let active = win.active_tab;
    let items: Vec<TabItem<Message>> = win
        .tabs
        .iter()
        .map(|tab| {
            let loc = &tab.pane().location;
            let tip = loc
                .as_path()
                .map_or_else(|| loc.display_name(), crate::format::folder_shown);
            TabItem::new(tab.title())
                .key(tab.id)
                .leading(icon(loc.symbolic_icon_name(), 14.0).align(Align::Center, Align::Center))
                .tooltip(tip)
        })
        .collect();
    let bar = tab_bar_items(
        items,
        active,
        move |idx| Message::SelectTab(win_id, idx),
        move |idx| Message::CloseTab(win_id, idx),
    )
    .on_context_menu(move |idx, x, y| Message::OpenTabMenu(win_id, idx, (x, y)))
    .on_new_tab(Message::NewTab(win_id, None))
    .on_wheel(move |dx, dy| {
        if count <= 1 {
            return Message::Noop;
        }
        let step = if dy == 0.0 { dx } else { dy };
        if step > 0.0 {
            Message::SelectTab(win_id, (active + 1) % count)
        } else if step < 0.0 {
            Message::SelectTab(win_id, (active + count - 1) % count)
        } else {
            Message::Noop
        }
    })
    .on_move(
        move |idx, phase| Message::DragTab(win_id, idx, phase),
        move |idx| Message::TabOver(win_id, idx),
    )
    .dragged(dragged)
    .on_detach(|_| Message::DetachTab);
    // TabBar already reserves 8 px on the left for tab shadow room; pad right to
    // align with the toolbar and bottom to keep clearance above pane chrome.
    Some(View::from(
        bar.input_region()
            .margin(Insets {
                top: 0.0,
                right: 8.0,
                bottom: TABS_STRIP_BOTTOM,
                left: 0.0,
            })
            .key("tabs-strip-bar"),
    ))
}

#[cfg(test)]
mod tests;
