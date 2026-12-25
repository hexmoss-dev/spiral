//! Toolbar, path bar / location entry / search field, page menu, and tab bar.

use crate::tr;
use meridian_style::DIM;
use meridian_toolkit::{
    Align, Crumb, Insets, MenuItem, Page, PillAction, Role, Side, Spring, TabItem, View, Widget,
    WidgetAccess, WidgetInput, WidgetLayout, WidgetLook, WidgetMotion, button, capsule, entry,
    first_fitting, icon, icon_button, overlay, path_bar_with, pill, row, tab_bar_items,
};

use crate::enums::{SortKey, ViewMode};
use crate::location::Location;
use crate::ops::JobManager;
use crate::ui::state::{Message, PaneState, WindowId, WindowState};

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
    let clear = (!text.is_empty()).then(|| {
        icon_button("edit-clear-symbolic", tr!("clear"))
            .on_toolbar()
            .focusable(false)
            .on_press(clear_msg)
            .fade_scaled(Spring::QUICK, 0.75)
            .key("clear")
    });
    let clear_slot = overlay![..clear]
        .min_size(clear_size, clear_size)
        .align(Align::Center, Align::Center)
        .key("clear-slot");
    let field = row![
        icon("system-search-symbolic", 16.0)
            .opacity(DIM)
            .align(Align::Center, Align::Center),
        entry(text)
            .placeholder(placeholder)
            .role(Role::SearchInput)
            .on_input(on_input)
            .autofocus()
            .expand_width()
            .align(Align::Fill, Align::Center)
            .key("field"),
        clear_slot,
    ]
    .spacing(6.0);
    pill(
        field,
        Insets {
            left: 12.0,
            right: 3.0,
            top: 3.0,
            bottom: 3.0,
        },
    )
    .max_width(420.0)
    .min_width(200.0)
    .focus_within()
    .shortcut("Escape", escape_msg)
    .key(key)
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
    let min_capsule = meridian_toolkit::density_metrics().capsule_height;
    let completion = completion.unwrap_or_default();
    let on_input = std::rc::Rc::new(on_input);
    let field = |least: f32| {
        let input_cb = std::rc::Rc::clone(&on_input);
        let typed = entry(text)
            .placeholder(tr!("enter-location"))
            .completion(completion)
            .on_input(move |t| input_cb(t))
            .on_submit(on_submit.clone())
            .align(Align::Fill, Align::Center)
            .autofocus()
            .shortcut("Escape", on_cancel.clone());
        pill(
            typed,
            Insets {
                left: 12.0,
                ..Insets::all(3.0)
            },
        )
        .min_width(least.max(min_capsule))
        .expand_width()
        .focus_within()
    };
    let done = icon_button("document-edit-symbolic", tr!("edit-location"))
        .active(true)
        .on_press(on_cancel.clone());
    row![
        first_fitting([field(LOCATION_ROOMY), field(LOCATION_WIDE), field(0.0)]).key(key),
        capsule([done])
    ]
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

/// How wide a typed location's field is on wide and medium toolbars.
pub(crate) const LOCATION_ROOMY: f32 = 400.0;
pub(crate) const LOCATION_WIDE: f32 = 240.0;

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
                .map_or_else(|| loc.display_name(), crate::file_utils::folder_shown);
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
mod tests {
    use super::*;
    use meridian_toolkit::surface::{Component, Surface, WindowOptions, window};
    use meridian_toolkit::testing::Driver;
    use meridian_toolkit::{Context, Placed};

    #[derive(Clone)]
    enum Probe {
        Capsule(Placed),
        Button(Placed),
        Field(Placed),
    }

    struct ProbeView {
        density: meridian_toolkit::Density,
        active: bool,
        capsule: Option<Placed>,
        button: Option<Placed>,
        field: Option<Placed>,
    }

    impl Component for ProbeView {
        type Message = Probe;

        fn choices(&self, session: meridian_style::Choices) -> meridian_style::Choices {
            meridian_style::Choices {
                density: self.density,
                ..session
            }
        }

        fn update(&mut self, message: Probe) {
            match message {
                Probe::Capsule(placed) => self.capsule = Some(placed),
                Probe::Button(placed) => self.button = Some(placed),
                Probe::Field(placed) => self.field = Some(placed),
            }
        }

        fn view(&self, _: &Context) -> Vec<Surface<Probe>> {
            let btn = icon_button("document-edit-symbolic", tr!("edit-location"))
                .active(self.active)
                .on_placed(Probe::Button)
                .key("edit-btn");
            let min_capsule = meridian_toolkit::density_metrics().capsule_height;
            let field = pill(
                entry("/tmp").align(Align::Fill, Align::Center),
                Insets {
                    left: 12.0,
                    ..Insets::all(3.0)
                },
            )
            .min_width(LOCATION_WIDE.max(min_capsule))
            .on_placed(Probe::Field);
            let content = row![
                field,
                capsule([btn]).on_placed(Probe::Capsule).key("edit-cap")
            ]
            .spacing(8.0)
            .align(Align::Center, Align::Center);
            vec![window(
                "probe",
                WindowOptions::new().size(480, 120),
                content,
            )]
        }
    }

    fn assert_capsule_alignment(
        density: meridian_toolkit::Density,
        active: bool,
        driver: &Driver<ProbeView>,
    ) {
        let metrics = density.metrics();
        driver.with(|state| {
            let cap = state.capsule.expect("capsule placed");
            let btn = state.button.expect("button placed");
            let field = state.field.expect("field placed");

            assert!(
                (cap.width - metrics.capsule_height).abs() < 0.01
                    && (cap.height - metrics.capsule_height).abs() < 0.01,
                "{density:?}: cap={cap:?}"
            );
            assert!(
                (btn.width - metrics.small_button).abs() < 0.01
                    && (btn.height - metrics.small_button).abs() < 0.01,
                "{density:?}: btn={btn:?}"
            );
            let dx = (btn.x + btn.width / 2.0) - (cap.x + cap.width / 2.0);
            let dy = (btn.y + btn.height / 2.0) - (cap.y + cap.height / 2.0);
            assert!(
                dx.abs() < 0.01 && dy.abs() < 0.01,
                "{density:?} active={active}: button not centered in capsule (dx={dx}, dy={dy})"
            );
            assert!(
                (field.height - metrics.capsule_height).abs() < 0.01
                    && ((field.y + field.height / 2.0) - (cap.y + cap.height / 2.0)).abs() < 0.01,
                "{density:?}: location pill must match capsule height and vertical center: {field:?}"
            );
        });
        if active {
            let cap_bg = driver
                .drawn_background_of_key("edit-cap")
                .expect("capsule drawn");
            let btn_bg = driver
                .drawn_background_of_key("edit-btn")
                .expect("active button drawn");
            assert!(
                btn_bg.radii[0] > 0.0 && btn_bg.radii[0] < cap_bg.radii[0],
                "{density:?}: inner button radius {} must stay concentric inside capsule radius {}",
                btn_bg.radii[0],
                cap_bg.radii[0]
            );
        }
    }

    #[test]
    fn capsule_edit_button_and_location_pill_center_symmetrically() {
        for density in meridian_toolkit::Density::ALL {
            for active in [false, true] {
                let driver = Driver::new(move |_| ProbeView {
                    density,
                    active,
                    capsule: None,
                    button: None,
                    field: None,
                });
                assert_capsule_alignment(density, active, &driver);
            }
        }
    }

    struct ToolbarApp {
        density: meridian_toolkit::Density,
        search_open: bool,
        location_editing: bool,
    }

    impl meridian_toolkit::App for ToolbarApp {
        type Message = Message;

        fn choices(&self, session: meridian_style::Choices) -> meridian_style::Choices {
            meridian_style::Choices {
                density: self.density,
                ..session
            }
        }

        fn update(&mut self, _message: Message) {}

        fn body(&self, _: &Context) -> meridian_toolkit::Body<Message> {
            use crate::ui::state::TabState;
            let mut tab = TabState::new(Location::Path(std::path::PathBuf::from("/tmp")));
            tab.pane_mut().search_open = self.search_open;
            tab.pane_mut().location_editing = self.location_editing;
            let win = WindowState::test_window(tab, (800.0, 200.0));
            let jobs = JobManager::new();
            let page = decorate(Page::new(meridian_toolkit::empty()), &win, &jobs, false);
            meridian_toolkit::Body::page(page)
        }
    }

    #[test]
    fn toolbar_search_pill_and_edit_capsule_follow_density_tiers() {
        for density in meridian_toolkit::Density::ALL {
            let metrics = density.metrics();
            let search_driver =
                meridian_toolkit::testing::AppDriver::with_size(800.0, 200.0, |_| ToolbarApp {
                    density,
                    search_open: true,
                    location_editing: false,
                });
            let search_rect = search_driver
                .drawn_background_of_key(search_bar_key(WindowId(1)))
                .expect("search pill background drawn");
            assert!(
                (search_rect.rect.height - metrics.capsule_height).abs() < 0.5,
                "{density:?}: search pill height {} != capsule_height {}",
                search_rect.rect.height,
                metrics.capsule_height
            );

            let edit_driver =
                meridian_toolkit::testing::AppDriver::with_size(800.0, 200.0, |_| ToolbarApp {
                    density,
                    search_open: false,
                    location_editing: true,
                });
            let cap_rect = edit_driver.drawn_backgrounds().into_iter().find(|r| {
                (r.rect.width - metrics.small_button).abs() < 0.5
                    && (r.rect.height - metrics.small_button).abs() < 0.5
            });
            assert!(
                cap_rect.is_some(),
                "{density:?}: expected active edit button sized to small_button ({})",
                metrics.small_button
            );
        }
    }

    #[test]
    fn toolbar_toggle_buttons_report_active_state() {
        use meridian_toolkit::{CheckState, Density, testing::AppDriver};

        let browse = AppDriver::with_size(800.0, 200.0, |_| ToolbarApp {
            density: Density::Default,
            search_open: false,
            location_editing: false,
        });
        assert_eq!(
            browse.check_state(&tr!("edit-location")),
            Some(CheckState::Unchecked)
        );
        assert_eq!(
            browse.check_state(&tr!("search")),
            Some(CheckState::Unchecked)
        );

        let editing = AppDriver::with_size(800.0, 200.0, |_| ToolbarApp {
            density: Density::Default,
            search_open: false,
            location_editing: true,
        });
        assert_eq!(
            editing.check_state(&tr!("edit-location")),
            Some(CheckState::Checked)
        );
        assert_eq!(
            editing.check_state(&tr!("search")),
            Some(CheckState::Unchecked)
        );

        let searching = AppDriver::with_size(800.0, 200.0, |_| ToolbarApp {
            density: Density::Default,
            search_open: true,
            location_editing: false,
        });
        assert_eq!(
            searching.check_state(&tr!("search")),
            Some(CheckState::Checked)
        );
    }

    #[test]
    fn search_pill_clear_button_uses_clear_accessible_name() {
        use meridian_toolkit::surface::{Component, Surface, WindowOptions, window};
        use meridian_toolkit::testing::Driver;

        struct SearchPillProbe;

        impl Component for SearchPillProbe {
            type Message = Message;

            fn update(&mut self, _: Message) {}

            fn view(&self, _: &meridian_toolkit::Context) -> Vec<Surface<Message>> {
                let pill_view = search_pill(
                    "report",
                    tr!("search-files"),
                    |_| Message::Noop,
                    Message::Noop,
                    Message::Noop,
                    "probe-search",
                );
                vec![window("probe", WindowOptions::new(), pill_view)]
            }
        }

        let driver = Driver::with_size(480.0, 120.0, |_| SearchPillProbe);
        assert!(
            driver.shows(&tr!("clear")),
            "search clear button must expose Clear accessible name"
        );
        assert!(
            !driver.shows(&tr!("cancel")),
            "search clear button must not expose Cancel"
        );
    }
}
