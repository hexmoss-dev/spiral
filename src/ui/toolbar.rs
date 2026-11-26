//! Toolbar, path bar / location entry / search field, page menu, and tab bar.

use crate::tr;
use meridian_style::DIM;
use meridian_toolkit::{
    Align, AppWindowMessage, Crumb, Insets, MenuItem, Page, PillAction, Role, Side, View, Widget,
    WidgetAccess, WidgetInput, WidgetLayout, WidgetLook, button, capsule, entry, first_fitting,
    icon, icon_button, path_bar_with, pill, row, tab_bar,
};

use crate::enums::{SortKey, ViewMode};
use crate::location::Location;
use crate::ops::JobManager;
use crate::ui::state::{Message, WindowState, WindowSubmenu};

/// How wide a typed location's field is where the toolbar has room.
pub(crate) const LOCATION_WIDE: f32 = 240.0;

/// Attach toolbar controls, middle bar, page menu, and selection action pill to `page`.
pub fn decorate(
    mut page: Page<Message>,
    win: &WindowState,
    jobs: &JobManager,
    narrow: bool,
) -> Page<Message> {
    let win_id = win.id;
    let pane = win.pane();
    let pane_idx = win.tab().active_pane;

    if pane.selection_mode {
        let count = pane.selection.len() as u32;
        let title = tr!("count-selected", count = count);
        let has_sel = count > 0;
        let actions = [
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
        ];
        return page
            .title(title)
            .action(button(tr!("select-all")).on_press(Message::SelectAll(win_id)))
            .action(
                button(tr!("done"))
                    .suggested()
                    .on_press(Message::ExitSelectionMode(win_id)),
            )
            .action_pill(actions);
    }

    // History Back / Forward and Up beside the sidebar button (app-window.md).
    let back_btn = icon_button("go-previous-symbolic", tr!("back"))
        .enabled(pane.can_go_back())
        .on_press_maybe(pane.can_go_back().then_some(Message::GoBack(win_id)));
    let fwd_btn = icon_button("go-next-symbolic", tr!("forward"))
        .enabled(pane.can_go_forward())
        .on_press_maybe(pane.can_go_forward().then_some(Message::GoForward(win_id)));
    let has_parent = pane.location.parent().is_some();
    let up_btn = icon_button("go-up-symbolic", tr!("parent-folder"))
        .enabled(has_parent)
        .on_press_maybe(has_parent.then_some(Message::GoUp(win_id)));
    page = page.leading(back_btn).leading(fwd_btn).up(up_btn);

    let middle: View<Message> = if pane.search_open {
        let clear = (!pane.search.text.is_empty()).then(|| {
            icon_button("edit-clear-symbolic", tr!("cancel"))
                .flat()
                .small()
                .on_press(Message::SearchInput(win_id, String::new()))
                .key("clear")
        });
        let field = row![
            icon("system-search-symbolic", 16.0)
                .opacity(DIM)
                .align(Align::Center, Align::Center),
            entry(&pane.search.text)
                .placeholder(tr!("search-files"))
                .role(Role::SearchInput)
                .on_input(move |text| Message::SearchInput(win_id, text))
                .focus_on_show()
                .autofocus()
                .expand_width()
                .align(Align::Fill, Align::Center)
                .key("field"),
            ..clear,
        ]
        .spacing(6.0);
        pill(
            field,
            Insets {
                left: 12.0,
                right: if pane.search.text.is_empty() { 12.0 } else { 3.0 },
                top: 3.0,
                bottom: 3.0,
            },
        )
        .max_width(420.0)
        .min_size(200.0, 34.0)
        .focus_within()
        .shortcut("Escape", Message::ClearSearch(win_id))
        .key("search-bar")
    } else if pane.location_editing {
        // The location typed on a pill in place of the path's, the edit
        // button lit on its own pill beside it, putting the path back.
        // As wide as the path's most where there is room, narrower where not.
        let field = |least: f32| {
            let typed = entry(&pane.location_input)
                .placeholder(tr!("enter-location"))
                .completion(pane.location_completion.as_deref().unwrap_or_default())
                .on_input(move |t| Message::EditLocationInput(win_id, t))
                .on_submit(Message::SubmitLocation(win_id))
                .align(Align::Fill, Align::Center)
                .autofocus()
                .shortcut("Escape", Message::CancelEditLocation(win_id));
            pill(
                typed,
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
            .on_press(Message::CancelEditLocation(win_id));
        row![
            first_fitting([field(LOCATION_WIDE), field(0.0)]).key("location-bar"),
            capsule([done])
        ]
        .spacing(8.0)
        .max_width(460.0)
        .into()
    } else {
        let steps = pane.location.crumbs();
        let targets: Vec<Location> = steps.iter().map(|(_, _, target)| target.clone()).collect();
        let crumbs: Vec<Crumb<Message>> = steps
            .into_iter()
            .map(|(ic, name, target)| Crumb {
                icon: ic,
                name,
                open: Message::Navigate(win_id, pane_idx, target),
            })
            .collect();
        let edit_btn = icon_button("document-edit-symbolic", tr!("edit-location"))
            .flat()
            .small()
            .on_press(Message::StartEditLocation(win_id));
        let menu_targets = targets.clone();
        // A folder's step takes files dropped on it, and opens under a drag
        // resting on it, as a folder in the view does.
        let path = path_bar_with(
            crumbs,
            move |at, x, y| Message::OpenCrumbMenu(win_id, menu_targets[at].clone(), (x, y)),
            move |at, step| match &targets[at] {
                target @ Location::Path(_) => {
                    let opens = Message::Navigate(win_id, pane_idx, target.clone());
                    crate::ui::views::takes_files(step, win_id, target.clone(), Some(opens))
                }
                _ => step,
            },
        )
        .key("path-bar");
        // Short of room, the edit button leaves for the window menu after
        // the page's actions and before the details button.
        row![path, capsule([edit_btn]).overflow_priority(u32::MAX - 1)]
            .spacing(8.0)
            .max_width(460.0)
            .align(Align::Center, Align::Center)
            .on_overflow(move |left| Message::EditLeftOut(win_id, !left.is_empty()))
            .into()
    };
    page = page.middle(middle);

    if pane.location.is_local() {
        let search_btn = icon_button("system-search-symbolic", tr!("search"))
            .on_press(Message::ToggleSearch(win_id));
        page = page.action(search_btn);
    }

    let view_icon = if pane.location == Location::Computer {
        if pane.computer_list_mode {
            "view-grid-symbolic"
        } else {
            "view-list-symbolic"
        }
    } else {
        pane.view_mode.next().icon()
    };
    let view_label = if pane.location == Location::Computer {
        if pane.computer_list_mode {
            tr!("card-view")
        } else {
            tr!("list-view")
        }
    } else {
        pane.view_mode.next().label()
    };
    page = page.action(icon_button(view_icon, view_label).on_press(Message::CycleViewMode(win_id)));

    if narrow && win.tabs.len() > 1 {
        page = page.action(
            button(win.tabs.len().to_string())
                .flat()
                .on_press(Message::OpenTabOverview(win_id))
                .tooltip(tr!("show-all-tabs")),
        );
    }

    // The sidebar's foot lists them where the sidebar is docked.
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

    let mut page_menu = Vec::new();
    if win.edit_left_out && !pane.location_editing && !pane.search_open {
        page_menu.push(MenuItem::new(
            tr!("edit-location"),
            Message::StartEditLocation(win_id),
        ));
    }
    page_menu.extend([
        MenuItem::new(
            tr!("view"),
            Message::SetWindowSubmenu(win_id, Some(WindowSubmenu::View)),
        )
        .opens_submenu(),
        MenuItem::new(
            tr!("sort"),
            Message::SetWindowSubmenu(win_id, Some(WindowSubmenu::Sort)),
        )
        .opens_submenu(),
        MenuItem::new(tr!("show-hidden-files"), Message::ToggleHidden(win_id))
            .checked(pane.show_hidden),
    ]);
    if !narrow {
        page_menu.push(
            MenuItem::new(tr!("split-view"), Message::ToggleSplitPane(win_id))
                .checked(win.tab().panes.len() > 1),
        );
    }
    page = page.menu(page_menu);
    let back = Message::SetWindowSubmenu(win_id, None);
    match win.window_submenu {
        Some(WindowSubmenu::View) => {
            let modes = [
                (tr!("grid"), ViewMode::Grid),
                (tr!("list"), ViewMode::List),
                (tr!("columns"), ViewMode::Columns),
            ]
            .into_iter()
            .map(|(label, mode)| {
                MenuItem::new(label, Message::SetViewMode(win_id, mode))
                    .checked(pane.view_mode == mode)
            })
            .collect();
            let size = vec![
                MenuItem::new(tr!("larger-icons"), Message::ZoomIn(win_id)),
                MenuItem::new(tr!("smaller-icons"), Message::ZoomOut(win_id)),
                MenuItem::new(tr!("normal-size"), Message::ZoomReset(win_id)),
            ];
            let mut details = vec![
                MenuItem::new(
                    tr!("show-details"),
                    Message::Chrome(win_id, AppWindowMessage::Info),
                )
                .checked(!win.chrome.is_info_hidden()),
            ];
            // Each view has its own: captions under the grid's icons, the
            // list's columns. The Columns view shows names only.
            let files = pane.location != Location::Computer;
            match pane.view_mode {
                ViewMode::List if files => details.insert(
                    0,
                    MenuItem::new(
                        tr!("visible-columns-2"),
                        Message::OpenVisibleColumns(win_id),
                    ),
                ),
                ViewMode::Grid if files => details.insert(
                    0,
                    MenuItem::new(tr!("captions-2"), Message::OpenCaptions(win_id)),
                ),
                _ => {}
            }
            page.submenu(tr!("view"), back, vec![modes, size, details])
        }
        Some(WindowSubmenu::Sort) => {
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
                let on = pane.sort_key == key
                    && (pane.sort_reversed == reversed
                        || !matches!(key, SortKey::Name | SortKey::Modified));
                MenuItem::new(label, Message::SetSort(win_id, key, reversed)).checked(on)
            })
            .collect();
            page.submenu(tr!("sort"), back, vec![sorts])
        }
        None => page,
    }
}

/// Horizontal tab bar shown below the toolbar when a window has more than one tab, or
/// is `taking_tab` dragged from another window.
pub fn tabs_strip(win: &WindowState, taking_tab: bool) -> Option<View<Message>> {
    if win.tabs.len() <= 1 && !taking_tab {
        return None;
    }
    let win_id = win.id;
    let titles: Vec<String> = win
        .tabs
        .iter()
        .map(crate::ui::state::TabState::title)
        .collect();
    let bar = tab_bar(
        titles,
        win.active_tab,
        move |idx| Message::SelectTab(win_id, idx),
        move |idx| Message::CloseTab(win_id, idx),
    )
    .menu(move |idx, x, y| Message::OpenTabMenu(win_id, idx, (x, y)))
    .new_tab(Message::NewTab(win_id, None))
    .movable(
        move |idx, phase| Message::DragTab(win_id, idx, phase),
        move |idx| Message::TabOver(win_id, idx),
    )
    .detach(|_| Message::DetachTab);
    Some(View::from(bar.margin(Insets {
        top: 0.0,
        right: 4.0,
        bottom: 0.0,
        left: 4.0,
    })))
}
