//! Pane banners, empty-state copy, selection pill, and search filter bar.

use super::in_pane;
use crate::entry::FileEntry;
use crate::location::Location;
use crate::search::SearchDate;
use crate::search::SearchKind;
use crate::search::SearchMatch;
use crate::tr;
use crate::ui::state::Message;
use crate::ui::state::PaneState;
use crate::ui::state::WindowId;
use meridian_toolkit::Align;
use meridian_toolkit::Font;
use meridian_toolkit::Insets;
use meridian_toolkit::Paint;
use meridian_toolkit::Role;
use meridian_toolkit::Selection;
use meridian_toolkit::Side;
use meridian_toolkit::Spring;
use meridian_toolkit::View;
use meridian_toolkit::Widget;
use meridian_toolkit::WidgetAccess;
use meridian_toolkit::WidgetInput;
use meridian_toolkit::WidgetLayout;
use meridian_toolkit::WidgetLook;
use meridian_toolkit::WidgetMotion;
use meridian_toolkit::button;
use meridian_toolkit::column;
use meridian_toolkit::empty;
use meridian_toolkit::floating_surface;
use meridian_toolkit::icon;
use meridian_toolkit::label;
use meridian_toolkit::memo;
use meridian_toolkit::overlay;
use meridian_toolkit::paint;
use meridian_toolkit::popover_card;
use meridian_toolkit::row;
use meridian_toolkit::wrap_box;
use std::rc::Rc;

pub(super) fn pane_network_banner(win_id: WindowId, pane_idx: usize, top: f32) -> View<Message> {
    let connect_btn = button(tr!("connect-to-server-ellipsis"))
        .on_press(in_pane(
            win_id,
            pane_idx,
            Message::OpenConnectServer(win_id),
        ))
        .key("connect-to-server");
    row![empty().expand_width(), connect_btn]
        .margin(Insets {
            top: top + 4.0,
            right: 16.0,
            bottom: 8.0,
            left: 16.0,
        })
        .key("network-banner")
        .into()
}

pub(super) fn pane_trash_banner(
    win_id: WindowId,
    pane_idx: usize,
    has_sel: bool,
    top: f32,
) -> View<Message> {
    let restore = has_sel.then(|| {
        button(tr!("restore"))
            .on_press(in_pane(win_id, pane_idx, Message::RestoreSelected(win_id)))
            .key("restore")
    });
    let empty_btn = button(tr!("empty-trash"))
        .destructive()
        .on_press(in_pane(win_id, pane_idx, Message::AskEmptyTrash(win_id)))
        .key("empty-trash");
    overlay![
        row![
            label(tr!("items-in-trash-can-be-restored"))
                .wrap()
                .align(Align::Start, Align::Center)
                .expand_width(),
            ..restore,
            empty_btn,
        ]
        .spacing(8.0)
        .margin(Insets {
            top: 8.0,
            right: 16.0,
            bottom: 8.0,
            left: 16.0,
        })
    ]
    .min_size(0.0, 48.0)
    .radius(14.0)
    .background(paint::ACCENT.opacity(0.14))
    .margin(Insets {
        top: top + 4.0,
        right: 16.0,
        bottom: 8.0,
        left: 16.0,
    })
    .clip()
    .animate(Spring::SWIFT)
    .collapse_transition()
    .key("trash-banner")
    .into()
}

pub(super) fn empty_pane_copy(pane: &PaneState) -> (&'static str, String, String) {
    if pane.search_open && !pane.search.is_empty() {
        return (
            "system-search-symbolic",
            tr!("no-results-found"),
            tr!("try-a-different-search-term-or"),
        );
    }
    match pane.location {
        Location::Trash => ("user-trash-symbolic", tr!("trash-is-empty"), String::new()),
        Location::Favorites => (
            "starred-symbolic",
            tr!("no-favorites"),
            tr!("star-files-and-folders-to-find"),
        ),
        Location::Recent => (
            "document-open-recent-symbolic",
            tr!("no-recent-files"),
            String::new(),
        ),
        Location::Tag(_) => ("tag-symbolic", tr!("no-tagged-files"), String::new()),
        Location::Network => (
            "network-workgroup-symbolic",
            tr!("no-servers-found"),
            tr!("no-servers-found-description"),
        ),
        Location::RemoteHost(_) => (
            "folder-remote-symbolic",
            tr!("no-shared-folders"),
            String::new(),
        ),
        _ => (
            "folder-open-symbolic",
            tr!("folder-is-empty"),
            String::new(),
        ),
    }
}

pub(super) fn pane_sel_pill(pane: &PaneState) -> Option<View<Message>> {
    (!pane.selection.is_empty() && !pane.selection_mode).then(|| {
        memo(
            SelPillKey {
                entries: pane.visible_entries_rc(),
                selection: Rc::clone(&pane.selection),
                density: meridian_toolkit::density(),
            },
            render_sel_pill,
        )
        .align(Align::End, Align::End)
        .margin(Insets::all(12.0))
        .inert()
        .key("selection-pill")
    })
}

pub(super) struct SelPillKey {
    pub(super) entries: Rc<Vec<FileEntry>>,
    pub(super) selection: Rc<Selection>,
    pub(super) density: meridian_toolkit::Density,
}

impl PartialEq for SelPillKey {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.entries, &other.entries)
            && Rc::ptr_eq(&self.selection, &other.selection)
            && self.density == other.density
    }
}

pub(super) fn render_sel_pill(key: &SelPillKey) -> View<Message> {
    let mut count = 0_u32;
    let mut files_bytes = 0_u64;
    let mut has_files = false;
    for idx in key.selection.chosen() {
        let Some(entry) = key.entries.get(idx) else {
            continue;
        };
        count += 1;
        if !entry.is_dir {
            has_files = true;
            files_bytes = files_bytes.saturating_add(entry.size);
        }
    }
    let summary = if has_files {
        format!(
            "{} · {}",
            tr!("count-item-selected", count = count),
            crate::prefs::size(files_bytes)
        )
    } else {
        tr!("count-item-selected", count = count)
    };
    let pill_h = key.density.metrics().small_button;
    floating_surface(
        label(summary)
            .font(Font::SMALL)
            .align(Align::Center, Align::Center),
        Insets::x(12.0),
    )
    .min_size(0.0, pill_h)
    .radius(meridian_style::control_radius(pill_h))
    .key("selection-pill-body")
}

pub(super) const FILTER_BAR_TOP: f32 = 4.0;

pub(super) const FILTER_BAR_BOTTOM: f32 = 8.0;

fn search_filters_shown(pane: &PaneState) -> bool {
    pane.search_open && !matches!(pane.location, Location::Network | Location::RemoteHost(_))
}

pub(super) fn search_filter_clearance(pane: &PaneState) -> f32 {
    if !search_filters_shown(pane) {
        return 0.0;
    }
    let bar_h = pane
        .search_filters_height
        .filter(|h| *h > 0.0)
        .unwrap_or_else(|| meridian_toolkit::density_metrics().small_button);
    FILTER_BAR_TOP + bar_h + FILTER_BAR_BOTTOM
}

pub(super) fn filter_clearance_transition_key(pane: &PaneState) -> u32 {
    search_filter_clearance(pane).to_bits()
}

fn filter_dropdown_menu(choices: Vec<(String, bool, Message)>, item_height: f32) -> View<Message> {
    column(choices.into_iter().map(|(text, chosen, msg)| {
        let item = overlay![
            row![
                label(text.clone())
                    .align(Align::Start, Align::Center)
                    .expand_width(),
                icon("object-select-symbolic", 16.0)
                    .align(Align::Center, Align::Center)
                    .opacity(if chosen { 1.0 } else { 0.0 }),
            ]
            .spacing(6.0)
            .align(Align::Fill, Align::Center)
            .margin(Insets::x(10.0))
        ]
        .min_size(0.0, item_height)
        .radius(8.0)
        .hover_background(paint::ROW_HOVER)
        .pressed_background(paint::LIST_ROW_PRESSED)
        .on_press(msg)
        .role(Role::MenuItemRadio)
        .accessible_name(text)
        .toggled(chosen);
        if chosen { item.autofocus() } else { item }
    }))
    .arrow_navigation()
    .role(Role::Menu)
    .into()
}

pub(super) fn filter_dropdown(
    current: String,
    active: bool,
    choices: Vec<(String, bool, Message)>,
    key: &'static str,
) -> View<Message> {
    let metrics = meridian_toolkit::density_metrics();
    let menu = filter_dropdown_menu(choices, metrics.menu_item);
    let pill_h = metrics.small_button;
    let pill_radius = meridian_style::control_radius(pill_h);
    let (hover_bg, pressed_bg) = if active {
        (
            paint::ACCENT_SOFT.opacity(1.4),
            paint::ACCENT_SOFT.opacity(1.8),
        )
    } else {
        (Paint::Foreground(0.10), Paint::Foreground(0.18))
    };
    let mut trigger = overlay![
        row![
            label(current.clone())
                .font(Font::SMALL.bold())
                .align(Align::Start, Align::Center),
            icon("pan-down-symbolic", 14.0).align(Align::Center, Align::Center),
        ]
        .spacing(4.0)
        .align(Align::Center, Align::Center)
        .margin(Insets::x(12.0))
    ]
    .min_size(0.0, pill_h)
    .radius(pill_radius)
    .hover_background(hover_bg)
    .pressed_background(pressed_bg)
    .color_transition(Spring::QUICK)
    .role(Role::ComboBox)
    .accessible_name(current)
    .popover_on_press(Side::Bottom, popover_card(menu).key((key, "menu")), None)
    .key((key, "trigger"));
    if active {
        trigger = trigger
            .background(paint::ACCENT_SOFT)
            .foreground(paint::ACCENT_TEXT);
    }
    floating_surface(trigger, Insets::all(0.0))
        .min_size(0.0, pill_h)
        .radius(pill_radius)
        .align(Align::Start, Align::Center)
        .key(key)
}

pub(super) fn filter_pill<T: Copy + PartialEq>(
    options: &[(T, String)],
    current: T,
    default: T,
    on_pick: impl Fn(T) -> Message,
    key: &'static str,
) -> View<Message> {
    let current_label = options
        .iter()
        .find(|(value, _)| *value == current)
        .map(|(_, text)| text.clone())
        .unwrap_or_default();
    let items = options
        .iter()
        .map(|(value, text)| (text.clone(), *value == current, on_pick(*value)))
        .collect();
    filter_dropdown(current_label, current != default, items, key)
}

pub(super) fn build_search_filters(
    win_id: WindowId,
    pane_idx: usize,
    pane: &PaneState,
    top_clearance: f32,
) -> Option<View<Message>> {
    if matches!(pane.location, Location::Network | Location::RemoteHost(_)) {
        return None;
    }

    let kinds = [
        (SearchKind::Any, tr!("anything")),
        (SearchKind::Folders, tr!("folders")),
        (SearchKind::Documents, tr!("documents")),
        (SearchKind::Images, tr!("images")),
        (SearchKind::Audio, tr!("audio")),
        (SearchKind::Videos, tr!("videos")),
        (SearchKind::Pdf, tr!("pdf")),
        (SearchKind::Text, tr!("text")),
        (SearchKind::Spreadsheets, tr!("spreadsheets")),
    ];
    let dates = [
        (SearchDate::Any, tr!("any-time")),
        (SearchDate::Today, tr!("today")),
        (SearchDate::Yesterday, tr!("yesterday")),
        (SearchDate::LastWeek, tr!("past-week")),
        (SearchDate::LastMonth, tr!("past-month")),
        (SearchDate::LastYear, tr!("past-year")),
    ];

    let mut pills = vec![
        filter_pill(
            &kinds,
            pane.search.kind,
            SearchKind::Any,
            |k| in_pane(win_id, pane_idx, Message::SearchKindChanged(win_id, k)),
            "filter-kind",
        ),
        filter_pill(
            &dates,
            pane.search.date,
            SearchDate::Any,
            |d| in_pane(win_id, pane_idx, Message::SearchDateChanged(win_id, d)),
            "filter-date",
        ),
    ];

    if pane.location.as_path().is_some() {
        let matches = [
            (SearchMatch::Name, tr!("name")),
            (SearchMatch::Both, tr!("both")),
            (SearchMatch::Content, tr!("content")),
        ];
        pills.push(filter_pill(
            &matches,
            pane.search.match_mode,
            SearchMatch::Name,
            |m| in_pane(win_id, pane_idx, Message::SearchMatchChanged(win_id, m)),
            "filter-match",
        ));
    }

    Some(
        wrap_box(pills)
            .spacing(8.0)
            .align(Align::Center, Align::Start)
            .margin(Insets {
                top: top_clearance + FILTER_BAR_TOP,
                right: 16.0,
                bottom: FILTER_BAR_BOTTOM,
                left: 16.0,
            })
            .slide_fade_transition(Spring::SWIFT, 0.0, -8.0)
            .key("search-filters")
            .into(),
    )
}
