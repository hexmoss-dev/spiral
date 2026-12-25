//! Folder views (Grid, List, Column/Miller), Computer page, banners, and split panes.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::tr;
use meridian_style::{DIM, DISABLED, Tier};
use meridian_toolkit::surface::WidgetMaterial;
use meridian_toolkit::{
    Align, Axis, Cursor, DragData, DragPreview, DropAction, DropData, DropEvent, DropPhase, Font,
    Insets, IntoView, Keystroke, Keysym, Modifiers, Paint, Role, Selection, Side, Sorted, Spring,
    TableColumn, View, Widget, WidgetAccess, WidgetInput, WidgetLayout, WidgetLook, WidgetMotion,
    button, check, column, empty, empty_state, first_fitting, fitted_picture, floating_surface,
    icon, icon_button, label, lazy_grid, level_bar, memo, overlay, paint, popover_card, row,
    scroll, spinner, table, themed_icon, wrap_box,
};

use crate::disks::{DeviceGroup, DeviceOp, DiskDevice};
use crate::enums::{SortKey, ViewMode};
use crate::file_utils::FileEntry;
use crate::location::Location;
use crate::search::{SearchDate, SearchKind, SearchMatch};
use crate::tags;
use crate::ui::drag;
use crate::ui::state::{
    BandPick, Dropped, Message, PaneState, StripColumn, StripMenuTarget, WindowId, WindowState,
};

/// How much of a file cut to the clipboard shows: fainter than a hidden one.
const CUT: f32 = 0.35;
/// How much of a source item shows while a drag carrying it is in flight.
pub(crate) const DRAGGING: f32 = 0.4;
/// How a hidden file's item shows.
const HIDDEN: f32 = 0.55;

/// Vertical chrome clearance reserved around a pane under the floating toolbar.
#[derive(Clone, Copy, Default)]
pub struct PaneChrome {
    pub top: f32,
    pub bottom: f32,
}

/// Tab drag state forwarded into the floating tab strip overlay.
#[derive(Clone, Copy, Default)]
pub struct TabStripDrag {
    pub taking: bool,
    pub dragged: Option<usize>,
}

/// Bottom clearance reserved for the floating selection-mode action pill
/// (60 px pill plus 30 px bottom offset, matching `AppWindow`'s action pill).
pub(crate) const SELECTION_PILL_CLEARANCE: f32 = 90.0;

/// Active URI sets and shared side stores used while building file views.
#[derive(Clone, Copy)]
pub struct FileMarks<'a> {
    pub cut: &'a Rc<HashSet<String>>,
    pub dragging: &'a Rc<HashSet<String>>,
    pub thumbnails: &'a crate::thumbnails::ThumbnailStore,
    pub clock_24h: bool,
}

/// Opacity override for a file entry that is cut, currently dragged, or hidden.
pub(crate) fn item_opacity(
    cut: &HashSet<String>,
    dragging: &HashSet<String>,
    uri: &str,
    is_hidden: bool,
) -> Option<f32> {
    if cut.contains(uri) {
        Some(CUT)
    } else if dragging.contains(uri) {
        Some(DRAGGING)
    } else if is_hidden {
        Some(HIDDEN)
    } else {
        None
    }
}

pub(crate) fn entry_opacity(
    cut: &HashSet<String>,
    dragging: &HashSet<String>,
    entry: &FileEntry,
) -> Option<f32> {
    if cut.is_empty() && dragging.is_empty() {
        return entry.is_hidden.then_some(HIDDEN);
    }
    item_opacity(cut, dragging, &entry.uri(), entry.is_hidden)
}
/// Extra horizontal room around the list's star button.
const STAR_ROOM: f32 = 12.0;
/// A column of the Columns view.
const STRIP_COLUMN: f32 = 240.0;
/// How large the lock and the link mark beside an icon are.
const EMBLEM: f32 = 16.0;
/// Default inner padding of a grid or desktop icon tile.
pub(crate) const TILE_PADDING: f32 = 6.0;

/// Inner padding of a grid or desktop icon tile at `density`.
pub(crate) fn grid_tile_padding_for(density: meridian_toolkit::Density) -> f32 {
    match density {
        meridian_toolkit::Density::Compact => 4.0,
        meridian_toolkit::Density::Default => TILE_PADDING,
        meridian_toolkit::Density::Comfortable => 8.0,
    }
}

/// Inner padding of a grid or desktop icon tile at the active density tier.
pub(crate) fn grid_tile_padding() -> f32 {
    grid_tile_padding_for(meridian_toolkit::density())
}

/// Accent-washed hover and pressed fills shared by file tiles and chooser rows.
pub(crate) fn washed_tile<W: WidgetLook>(widget: W, chosen: bool) -> W {
    let pressed = if chosen {
        paint::ACCENT_SOFT.opacity(1.6)
    } else {
        paint::LIST_ROW_PRESSED
    };
    widget.washed_item(chosen).pressed_background(pressed)
}

/// Wallpaper-aware hover and pressed fills for desktop tiles.
pub(crate) fn wallpaper_tile<W: WidgetLook>(widget: W, chosen: bool, light: bool) -> W {
    if chosen {
        washed_tile(widget, true)
    } else {
        let (hover, pressed) = wallpaper_hover(light);
        widget
            .washed_item(false)
            .hover_background(hover)
            .pressed_background(pressed)
    }
}

/// Cell spacing and outer margin for folder grids at the active density tier.
pub(crate) fn grid_spacing() -> f32 {
    match meridian_toolkit::density() {
        meridian_toolkit::Density::Compact => 8.0,
        meridian_toolkit::Density::Default => 12.0,
        meridian_toolkit::Density::Comfortable => 16.0,
    }
}

/// Row height for list and Columns rows holding an icon `icon_size` large.
pub(crate) fn list_row_height(icon_size: f32) -> f32 {
    let metrics = meridian_toolkit::density_metrics();
    (icon_size + 2.0 * metrics.row_ends).max(metrics.table_row)
}

/// Vertical gap between list rows at the active density tier.
pub(crate) fn list_row_spacing() -> f32 {
    match meridian_toolkit::density() {
        meridian_toolkit::Density::Compact => 6.0,
        meridian_toolkit::Density::Default => 8.0,
        meridian_toolkit::Density::Comfortable => 10.0,
    }
}
/// How tall a line of a file's name is under its icon in the grid, which
/// keeps room for two.
const NAME_LINE: f32 = 20.0;
/// Text colour and soft drop shadow over the desktop wallpaper: white ink over
/// dark wallpapers, near-black ink over light wallpapers.
pub(crate) fn wallpaper_ink(light: bool) -> ([f32; 4], meridian_canvas::DropShadow) {
    if light {
        (
            [0.11, 0.11, 0.13, 0.96],
            meridian_canvas::DropShadow {
                offset: meridian_canvas::Point { x: 0.0, y: 1.0 },
                blur: 3.0,
                color: [1.0, 1.0, 1.0, 0.65],
            },
        )
    } else {
        (
            [1.0, 1.0, 1.0, 0.96],
            meridian_canvas::DropShadow {
                offset: meridian_canvas::Point { x: 0.0, y: 1.0 },
                blur: 3.0,
                color: [0.0, 0.0, 0.0, 0.6],
            },
        )
    }
}

/// Hover and pressed fills for a desktop tile over a light or dark wallpaper.
pub(crate) fn wallpaper_hover(light: bool) -> ([f32; 4], [f32; 4]) {
    if light {
        ([0.0, 0.0, 0.0, 0.08], [0.0, 0.0, 0.0, 0.14])
    } else {
        ([1.0, 1.0, 1.0, 0.14], [1.0, 1.0, 1.0, 0.22])
    }
}

/// Whether `name` is long enough to risk middle-truncation across two lines
/// inside `text_width` logical pixels.
pub(crate) fn may_truncate(name: &str, text_width: f32) -> bool {
    #[expect(clippy::cast_precision_loss, reason = "short filename character count")]
    let chars = name.chars().count() as f32;
    let per_line = (text_width / 6.8).max(4.0);
    chars > per_line * 1.55
}

/// Width of the draggable divider between split panes.
pub(crate) fn split_divider_width() -> f32 {
    7.0
}

fn split_divider(win_id: WindowId, divider_w: f32, top_inset: f32) -> View<Message> {
    let line = empty()
        .min_size(1.0, 0.0)
        .background(Paint::Foreground(meridian_style::LINE))
        .align(Align::Center, Align::Fill)
        .expand_height()
        .key("split-divider-line");
    overlay![line]
        .min_size(divider_w, 0.0)
        .expand_height()
        .margin(Insets {
            top: top_inset,
            ..Insets::default()
        })
        .cursor(Cursor::ColumnResize)
        .on_drag(move |drag| Message::DragSplit(win_id, drag.into()))
        .key("split-divider")
        .into()
}

fn split_panes(
    win: &WindowState,
    devices: &Rc<Vec<DiskDevice>>,
    busy_devices: &Rc<HashMap<String, DeviceOp>>,
    marks: FileMarks<'_>,
    chrome: PaneChrome,
) -> View<Message> {
    let tab = win.tab();
    let divider_w = split_divider_width();
    let available = (tab.split_width - divider_w).max(0.0);
    let widths = (available > 0.0).then(|| {
        let min_pane = (available * 0.5).min(160.0);
        let max_left = (available - min_pane).max(min_pane);
        let left = (available * tab.split_ratio)
            .round()
            .clamp(min_pane, max_left);
        let right = (available - left).max(0.0);
        (left, right)
    });
    let mut children: Vec<View<Message>> = Vec::new();
    for (idx, pane) in tab.panes.iter().enumerate() {
        if idx > 0 {
            children.push(split_divider(win.id, divider_w, chrome.top));
        }
        let active = idx == tab.active_pane;
        let pane_w = widths.map(|(left, right)| if idx == 0 { left } else { right });
        let mut pane_view = build_pane(
            win.id,
            idx,
            active,
            pane,
            pane_w,
            devices,
            busy_devices,
            marks,
            chrome,
        );
        if active {
            let accent_bar = empty()
                .min_size(0.0, 2.0)
                .background(paint::ACCENT.opacity(0.65))
                .radius(1.0)
                .align(Align::Fill, Align::End)
                .margin(Insets {
                    left: 16.0,
                    right: 16.0,
                    bottom: 2.0,
                    ..Insets::default()
                })
                .key("active-pane-indicator");
            pane_view = overlay![pane_view.expand(), accent_bar].expand().into();
        }
        let pane_view = match pane_w {
            Some(width) => pane_view.fixed_width(width).expand_height(),
            None => pane_view.expand(),
        };
        children.push(
            pane_view
                .clip()
                .on_press_maybe((!active).then_some(Message::FocusPane(win.id, idx)))
                .key(("pane", idx)),
        );
    }
    let win_id = win.id;
    row(children)
        .expand()
        .on_sized(move |w, _| Message::SplitSized(win_id, w))
        .into()
}

/// Build the main content area of a window (floating tab strip + single or split panes),
/// showing the tab strip when more than one tab is open or `tab_drag.taking` is true.
pub(crate) fn build_content(
    win: &WindowState,
    devices: &Rc<Vec<DiskDevice>>,
    busy_devices: &Rc<HashMap<String, DeviceOp>>,
    narrow: bool,
    marks: FileMarks<'_>,
    chrome: PaneChrome,
    tab_drag: TabStripDrag,
) -> View<Message> {
    let tab = win.tab();
    let tabs_strip = (!narrow || tab_drag.taking)
        .then(|| crate::ui::toolbar::tabs_strip(win, tab_drag.taking, tab_drag.dragged))
        .flatten();
    let tabs_clearance = if tabs_strip.is_some() {
        crate::ui::toolbar::tabs_strip_clearance()
    } else {
        0.0
    };
    let pane_chrome = PaneChrome {
        top: chrome.top + tabs_clearance,
        bottom: chrome.bottom,
    };
    let body = if tab.panes.len() > 1 && !narrow {
        split_panes(win, devices, busy_devices, marks, pane_chrome)
    } else {
        build_pane(
            win.id,
            tab.active_pane,
            true,
            tab.pane(),
            None,
            devices,
            busy_devices,
            marks,
            pane_chrome,
        )
        .key(("pane", tab.active_pane))
    };
    let tabs_overlay = tabs_strip.map(|strip| {
        overlay![strip]
            .align(Align::Fill, Align::Start)
            .margin(Insets {
                top: chrome.top + crate::ui::toolbar::TABS_STRIP_TOP,
                ..Insets::default()
            })
            .key("tabs-strip")
    });
    overlay![body.expand(), ..tabs_overlay].expand().into()
}

#[expect(
    clippy::too_many_arguments,
    reason = "pane renderer carries split geometry and shared file state"
)]
fn build_pane(
    win_id: WindowId,
    pane_idx: usize,
    is_active: bool,
    pane: &PaneState,
    pane_width: Option<f32>,
    devices: &Rc<Vec<DiskDevice>>,
    busy_devices: &Rc<HashMap<String, DeviceOp>>,
    marks: FileMarks<'_>,
    chrome: PaneChrome,
) -> View<Message> {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "notches of a wheel, a few at a time"
    )]
    let zoomed = move |notches: f32| Message::ZoomPane(win_id, pane_idx, notches as i32);
    pane_files(
        win_id,
        pane_idx,
        is_active,
        pane,
        pane_width,
        devices,
        busy_devices,
        marks,
        chrome,
    )
    .on_zoom(zoomed)
}

fn in_pane(win_id: WindowId, pane_idx: usize, msg: Message) -> Message {
    Message::InPane(win_id, pane_idx, Box::new(msg))
}

fn key_pane_placeholder(
    view: View<Message>,
    win_id: WindowId,
    pane_idx: usize,
    search_open: bool,
) -> View<Message> {
    let view = if search_open {
        view
    } else {
        view.focusable(true)
            .on_key(move |keystroke| files_key(win_id, keystroke))
    };
    view.key(pane_focus_key(win_id, pane_idx))
}

struct ComputerKey {
    win_id: WindowId,
    pane_idx: usize,
    list_mode: bool,
    show_hidden: bool,
    compact_pane: bool,
    top_clearance: f32,
    bottom_clearance: f32,
    devices: Rc<Vec<DiskDevice>>,
    busy_devices: Rc<HashMap<String, DeviceOp>>,
    prefs_gen: u64,
    density: meridian_toolkit::Density,
}

impl PartialEq for ComputerKey {
    fn eq(&self, other: &Self) -> bool {
        self.win_id == other.win_id
            && self.pane_idx == other.pane_idx
            && self.list_mode == other.list_mode
            && self.show_hidden == other.show_hidden
            && self.compact_pane == other.compact_pane
            && self.top_clearance.to_bits() == other.top_clearance.to_bits()
            && self.bottom_clearance.to_bits() == other.bottom_clearance.to_bits()
            && Rc::ptr_eq(&self.devices, &other.devices)
            && Rc::ptr_eq(&self.busy_devices, &other.busy_devices)
            && self.prefs_gen == other.prefs_gen
            && self.density == other.density
    }
}

fn render_computer_pane(key: &ComputerKey) -> View<Message> {
    let (win_id, pane_idx) = (key.win_id, key.pane_idx);
    let actions = ComputerActions {
        activate: Rc::new(move |dev: &DiskDevice| {
            in_pane(
                win_id,
                pane_idx,
                Message::ActivateDevice(win_id, Box::new(dev.clone())),
            )
        }),
        open_new_tab: Some(Rc::new(move |dev: &DiskDevice| {
            dev.mount_point
                .as_ref()
                .map(|mp| Message::NewTab(win_id, Some(Location::Path(mp.clone()))))
        })),
        eject: Some(Rc::new(move |dev: &DiskDevice| {
            Message::EjectDevice(win_id, Box::new(dev.clone()))
        })),
        menu: Some(Rc::new(move |dev: &DiskDevice, hidden, at| {
            in_pane(
                win_id,
                pane_idx,
                Message::OpenComputerTileMenu(win_id, Box::new(dev.clone()), hidden, at),
            )
        })),
        show_hidden: Some((
            key.show_hidden,
            in_pane(win_id, pane_idx, Message::ToggleComputerShowHidden(win_id)),
        )),
        on_drop: Some(Rc::new(move |dev: &DiskDevice, ev: DropEvent| {
            let mp = dev.mount_point.as_ref()?;
            dropped_files(win_id, &Location::Path(mp.clone()), ev)
        })),
        ask_drop: crate::prefs::ask_on_drop(),
        connect_server: Some(in_pane(
            win_id,
            pane_idx,
            Message::OpenConnectServer(win_id),
        )),
        busy_devices: Rc::clone(&key.busy_devices),
    };
    let pane_width = key.compact_pane.then_some(COMPUTER_GRID_MIN_WIDTH - 1.0);
    computer_page(
        key.devices.as_slice(),
        key.list_mode,
        pane_width,
        PaneChrome {
            top: key.top_clearance,
            bottom: key.bottom_clearance,
        },
        &actions,
    )
    .focusable(true)
    .focus_within()
    .key(pane_focus_key(win_id, pane_idx))
}

fn pane_computer_view(
    win_id: WindowId,
    pane_idx: usize,
    pane: &PaneState,
    pane_width: Option<f32>,
    devices: &Rc<Vec<DiskDevice>>,
    busy_devices: &Rc<HashMap<String, DeviceOp>>,
    chrome: PaneChrome,
) -> View<Message> {
    let key = ComputerKey {
        win_id,
        pane_idx,
        list_mode: pane.computer_list_mode,
        show_hidden: pane.computer_show_hidden,
        compact_pane: pane_width.is_some_and(|w| w < COMPUTER_GRID_MIN_WIDTH),
        top_clearance: chrome.top,
        bottom_clearance: chrome.bottom,
        devices: Rc::clone(devices),
        busy_devices: Rc::clone(busy_devices),
        prefs_gen: crate::prefs::generation(),
        density: meridian_toolkit::density(),
    };
    memo(key, render_computer_pane).expand()
}

fn pane_network_banner(win_id: WindowId, pane_idx: usize, top: f32) -> View<Message> {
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

fn pane_trash_banner(win_id: WindowId, pane_idx: usize, has_sel: bool, top: f32) -> View<Message> {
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

fn empty_pane_copy(pane: &PaneState) -> (&'static str, String, String) {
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

fn pane_main_area(
    win_id: WindowId,
    pane_idx: usize,
    is_active: bool,
    pane: &PaneState,
    marks: FileMarks<'_>,
    body_chrome: PaneChrome,
) -> View<Message> {
    let placeholder_insets = Insets {
        top: body_chrome.top + search_filter_clearance(pane),
        bottom: body_chrome.bottom,
        ..Insets::default()
    };
    if let Some(err) = &pane.error {
        let state = empty_state("dialog-error-symbolic", tr!("could-not-open-folder"))
            .description(err.clone())
            .margin(placeholder_insets);
        return key_pane_placeholder(
            overlay![state].expand().into(),
            win_id,
            pane_idx,
            pane.search_open,
        );
    }
    if (pane.loading && pane.entries.is_empty())
        || (pane.searching && pane.visible_entries().is_empty())
    {
        let loading = overlay![
            spinner()
                .align(Align::Center, Align::Center)
                .margin(placeholder_insets)
        ]
        .expand()
        .into();
        return key_pane_placeholder(loading, win_id, pane_idx, pane.search_open);
    }
    if pane.visible_entries().is_empty() {
        let (ic, title, desc) = empty_pane_copy(pane);
        let state = empty_state(ic, title)
            .description(desc)
            .margin(placeholder_insets);
        let empty_view = overlay![state]
            .expand()
            .on_secondary_press(move |x, y| Message::OpenBgMenu(win_id, pane_idx, (x, y)))
            .into();
        return key_pane_placeholder(empty_view, win_id, pane_idx, pane.search_open);
    }
    match pane.view_mode {
        ViewMode::Grid => build_grid(win_id, pane_idx, is_active, pane, marks, body_chrome),
        ViewMode::List => build_list(win_id, pane_idx, is_active, pane, marks, body_chrome),
        ViewMode::Columns => build_strip(win_id, pane_idx, is_active, pane, marks, body_chrome),
    }
}

fn pane_sel_pill(pane: &PaneState) -> Option<View<Message>> {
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

#[expect(
    clippy::too_many_arguments,
    reason = "pane content builder carries split geometry and shared file state"
)]
fn pane_files(
    win_id: WindowId,
    pane_idx: usize,
    is_active: bool,
    pane: &PaneState,
    pane_width: Option<f32>,
    devices: &Rc<Vec<DiskDevice>>,
    busy_devices: &Rc<HashMap<String, DeviceOp>>,
    marks: FileMarks<'_>,
    chrome: PaneChrome,
) -> View<Message> {
    if pane.location == Location::Computer {
        return pane_computer_view(
            win_id,
            pane_idx,
            pane,
            pane_width,
            devices,
            busy_devices,
            chrome,
        );
    }

    let network_banner = (pane.location == Location::Network)
        .then(|| pane_network_banner(win_id, pane_idx, chrome.top));
    let trash_banner = (pane.location == Location::Trash && !pane.entries.is_empty())
        .then(|| pane_trash_banner(win_id, pane_idx, !pane.selection.is_empty(), chrome.top));
    let has_banner = network_banner.is_some() || trash_banner.is_some();
    let body_chrome = PaneChrome {
        top: if has_banner { 0.0 } else { chrome.top },
        bottom: chrome.bottom,
    };
    let search_filters = pane
        .search_open
        .then(|| build_search_filters(win_id, pane_idx, pane, body_chrome.top))
        .flatten()
        .map(|filters| {
            filters.on_sized(move |_, h| Message::SearchFiltersSized(win_id, pane_idx, h))
        });
    let main_area = pane_main_area(win_id, pane_idx, is_active, pane, marks, body_chrome);
    let sel_pill = pane_sel_pill(pane);
    let body_area: View<Message> = overlay![
        overlay![main_area.expand()]
            .expand()
            .transition_on_resize(Spring::SWIFT, filter_clearance_transition_key(pane))
            .key(("pane-body", pane.id)),
        ..search_filters,
        ..sel_pill
    ]
    .expand()
    .into();
    let mut content: View<Message> = column![..trash_banner, ..network_banner, body_area]
        .expand()
        .into();
    if let Some(dir) = pane.location.as_path().map(std::path::Path::to_path_buf) {
        content = takes_files(content, win_id, Location::Path(dir), None);
    }
    content
}

struct SelPillKey {
    entries: Rc<Vec<FileEntry>>,
    selection: Rc<Selection>,
    density: meridian_toolkit::Density,
}

impl PartialEq for SelPillKey {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.entries, &other.entries)
            && Rc::ptr_eq(&self.selection, &other.selection)
            && self.density == other.density
    }
}

fn render_sel_pill(key: &SelPillKey) -> View<Message> {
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

const FILTER_BAR_TOP: f32 = 4.0;
const FILTER_BAR_BOTTOM: f32 = 8.0;

fn search_filters_shown(pane: &PaneState) -> bool {
    pane.search_open && !matches!(pane.location, Location::Network | Location::RemoteHost(_))
}

fn search_filter_clearance(pane: &PaneState) -> f32 {
    if !search_filters_shown(pane) {
        return 0.0;
    }
    let bar_h = pane
        .search_filters_height
        .filter(|h| *h > 0.0)
        .unwrap_or_else(|| meridian_toolkit::density_metrics().small_button);
    FILTER_BAR_TOP + bar_h + FILTER_BAR_BOTTOM
}

fn filter_clearance_transition_key(pane: &PaneState) -> u32 {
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

fn filter_dropdown(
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

fn filter_pill<T: Copy + PartialEq>(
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

fn build_search_filters(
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

/// A key struck with the keyboard's focus on the files: Space previews
/// the chosen file, before the file the focus is on takes it as a press,
/// and text goes on to search.
pub(crate) fn files_key(win_id: WindowId, keystroke: &Keystroke) -> Option<Message> {
    files_key_parts(
        win_id,
        keystroke.keysym,
        &keystroke.text,
        keystroke.modifiers,
        keystroke.pressed,
        keystroke.repeat,
    )
}

pub(crate) fn files_key_parts(
    win_id: WindowId,
    keysym: Keysym,
    text: &str,
    keys: Modifiers,
    pressed: bool,
    repeat: bool,
) -> Option<Message> {
    if keysym == Keysym::space && pressed && !keys.control && !keys.alt && !keys.logo && !keys.shift
    {
        return (!repeat).then_some(Message::OpenPreview(win_id));
    }
    let typed = pressed
        && !keys.control
        && !keys.alt
        && !keys.logo
        && !text.trim().is_empty()
        && !text.chars().any(char::is_control);
    typed.then(|| Message::TypeToSearch(win_id, text.to_owned()))
}

fn view_thumbnail(
    entry: &FileEntry,
    at: usize,
    enabled: bool,
    store: &crate::thumbnails::ThumbnailStore,
) -> Option<PathBuf> {
    if !enabled {
        return None;
    }
    let thumb = store.thumbnail_for(entry);
    if thumb.is_none() {
        crate::thumbnails::want(entry, at);
    }
    thumb
}

/// A file's icon `size` large: its thumbnail or the picture set as its
/// icon, its corners rounded by `radius`, or else its type's icon.
pub(crate) fn file_icon<M: 'static>(
    entry: &FileEntry,
    thumbnail: Option<&Path>,
    size: f32,
    radius: f32,
) -> View<M> {
    let resolved = if entry.is_dir {
        entry.thumbnail.as_deref()
    } else {
        thumbnail.or(entry.thumbnail.as_deref())
    };
    match resolved {
        Some(picture) if entry.is_dir => match crate::custom_icon::resolve(picture, size) {
            crate::custom_icon::Resolved::Themed(name) => themed_icon([name], size).into(),
            crate::custom_icon::Resolved::Picture(path) => fitted_picture(path)
                .min_size(size, size)
                .max_width(size)
                .max_height(size)
                .radius(radius),
            crate::custom_icon::Resolved::Pending => themed_icon(entry.icon_names(), size).into(),
        },
        Some(picture) => fitted_picture(picture.to_path_buf())
            .min_size(size, size)
            .max_width(size)
            .max_height(size)
            .radius(radius),
        None => themed_icon(entry.icon_names(), size).into(),
    }
}

/// How narrow the list's Name column gets before the columns after it
/// leave from the end.
const NAME_LEAST: f32 = 220.0;

/// Untranslated rounded sticker identifying a server or share protocol (`SMB`, `NFS`, etc.).
pub(crate) fn protocol_sticker<M: 'static>(tag: &str) -> View<M> {
    overlay![
        label(tag.to_owned())
            .font(Font::SMALL.bold())
            .margin(Insets {
                top: 1.0,
                right: 5.0,
                bottom: 1.0,
                left: 5.0,
            })
    ]
    .radius(4.0)
    .background(paint::WINDOW)
    .border(1.0, Paint::Foreground(meridian_style::LINE))
    .align(Align::Center, Align::Center)
    .inert()
    .into()
}

/// How large a grid's cell is for icons `zoom` large over a name of two
/// lines and `captions` lines under it at `density`.
pub(crate) fn grid_cell_for(
    density: meridian_toolkit::Density,
    zoom: f32,
    captions: f32,
) -> (f32, f32) {
    let pad_delta = grid_tile_padding_for(density) - TILE_PADDING;
    (
        (zoom + 44.0 + 2.0 * pad_delta).max(108.0 + 2.0 * pad_delta),
        zoom + 52.0 + 2.0 * pad_delta + NAME_LINE + captions * 16.0,
    )
}

/// How large a grid's cell is for icons `zoom` large over a name of two
/// lines and `captions` lines under it.
pub(crate) fn grid_cell(zoom: f32, captions: f32) -> (f32, f32) {
    grid_cell_for(meridian_toolkit::density(), zoom, captions)
}

/// Minimum width of a shrink-wrapped grid or desktop icon tile, keeping a
/// comfortable hit target while leaving empty canvas inside [`grid_cell`].
pub(crate) fn grid_tile_min_width(zoom: f32) -> f32 {
    (zoom + 20.0).max(76.0)
}

fn tile_icon_row(icon_box: View<Message>, entry: &FileEntry, show_tags: bool) -> View<Message> {
    let tag_dots: Vec<View<Message>> = if show_tags {
        entry
            .tags
            .iter()
            .take(4)
            .filter_map(|name| tags::color_of_tag(name))
            .map(|rgba| {
                meridian_toolkit::swatch(rgba)
                    .min_size(8.0, 8.0)
                    .max_width(8.0)
                    .max_height(8.0)
                    .radius(meridian_style::control_radius(8.0))
                    .align(Align::Center, Align::Start)
            })
            .collect()
    } else {
        Vec::new()
    };
    let emblem_views = emblems(entry);
    if tag_dots.is_empty() && emblem_views.is_empty() {
        return icon_box.align(Align::Center, Align::Start);
    }
    let start_col: View<Message> = if tag_dots.is_empty() {
        empty().min_size(EMBLEM, 0.0)
    } else {
        column(tag_dots)
            .spacing(3.0)
            .min_size(EMBLEM, 0.0)
            .margin(Insets {
                top: 2.0,
                ..Insets::default()
            })
            .into()
    };
    let end_col: View<Message> = if emblem_views.is_empty() {
        empty().min_size(EMBLEM, 0.0)
    } else {
        column(emblem_views).min_size(EMBLEM, 0.0).into()
    };
    // Symmetric emblem margins keep the icon centered when tags or emblems appear.
    row![start_col, icon_box, end_col]
        .align(Align::Center, Align::Start)
        .into()
}

/// How the grid draws the tiles of a pane's files: which are chosen, at
/// what size, under which captions.
pub(crate) struct GridTiles {
    pub(crate) win_id: WindowId,
    pub(crate) pane_idx: usize,
    pub(crate) entries: Rc<Vec<FileEntry>>,
    pub(crate) selection: Rc<Selection>,
    pub(crate) sel_mode: bool,
    pub(crate) show_tags: bool,
    pub(crate) zoom: f32,
    pub(crate) captions: Rc<[String]>,
    pub(crate) cell: (f32, f32),
    pub(crate) cut: Rc<HashSet<String>>,
    pub(crate) dragging: Rc<HashSet<String>>,
    /// Names over the wallpaper, as the desktop shows them.
    pub(crate) on_wallpaper: bool,
    /// Whether the wallpaper behind the desktop is light (uses dark ink).
    pub(crate) wallpaper_light: bool,
    pub(crate) clock_24h: bool,
    /// The tile chosen alone, which shows its whole name, drawn over the
    /// tiles under it.
    pub(crate) alone: Option<usize>,
    /// Whether the tiles' files are shown by their thumbnails where they
    /// have them.
    pub(crate) thumbnails: bool,
    pub(crate) thumbnail_store: crate::thumbnails::ThumbnailStore,
    /// Protocol stickers overlap the icon's bottom-right corner strictly on `network:///`.
    pub(crate) is_network_page: bool,
}

pub(crate) type DragPreviewFn = Rc<dyn Fn(&DragPreview) -> View<Message>>;

impl GridTiles {
    /// The tile of the file at `idx`.
    pub(crate) fn tile(&self, idx: usize) -> View<Message> {
        self.tile_with_drag_preview(idx, None)
    }

    fn tile_badges(&self, entry: &FileEntry, chosen: bool) -> Vec<View<Message>> {
        let mut badges: Vec<View<Message>> = Vec::new();
        if entry.is_starred {
            badges.push(
                icon("starred-symbolic", 14.0)
                    .foreground(paint::ACCENT_TEXT)
                    .align(Align::End, Align::Start)
                    .into(),
            );
        }
        if self.sel_mode {
            badges.push(
                check(chosen)
                    .align(Align::Start, Align::Start)
                    .margin(Insets::all(4.0)),
            );
        }
        if self.is_network_page
            && let Some(tag) = entry.protocol_tag.as_deref()
        {
            badges.push(
                protocol_sticker(tag)
                    .align(Align::End, Align::End)
                    .margin(Insets::all(2.0)),
            );
        }
        badges
    }

    fn tile_captions(
        &self,
        entry: &FileEntry,
        text_width: f32,
        overflowing: bool,
        wp_ink: [f32; 4],
        wp_shadow: meridian_canvas::DropShadow,
    ) -> Vec<View<Message>> {
        self.captions
            .iter()
            .filter_map(|cap| entry.caption(cap, self.clock_24h))
            .map(|text| {
                let caption = label(text)
                    .font(Font::SMALL)
                    .opacity(DIM)
                    .ellipsize()
                    .max_text_width(text_width);
                let caption = if self.on_wallpaper && !overflowing {
                    caption.color(wp_ink).drop_shadow(wp_shadow)
                } else {
                    caption
                };
                caption.align(Align::Center, Align::Start).into()
            })
            .collect()
    }

    fn tile_name_label(
        &self,
        entry: &FileEntry,
        alone: bool,
        text_width: f32,
        overflowing: bool,
        wp_ink: [f32; 4],
        wp_shadow: meridian_canvas::DropShadow,
    ) -> View<Message> {
        let name_lbl = label(entry.display_name.clone());
        let name_lbl = if alone {
            name_lbl.wrap()
        } else {
            name_lbl.ellipsize_in_middle().max_lines(2)
        }
        .centered()
        .max_text_width(text_width);
        let name_lbl = if self.on_wallpaper && !overflowing {
            name_lbl.color(wp_ink).drop_shadow(wp_shadow)
        } else {
            name_lbl
        };
        name_lbl.align(Align::Center, Align::Start).into()
    }

    fn tile_drag_preview(
        &self,
        idx: usize,
        chosen: bool,
        custom_pile: Option<DragPreviewFn>,
    ) -> impl Fn(&DragPreview) -> View<Message> + 'static {
        let gathered = if chosen && !self.selection.is_empty() {
            self.selection.len()
        } else {
            1
        };
        let drag_entries = Rc::clone(&self.entries);
        let drag_selection = Rc::clone(&self.selection);
        let drag_thumbs = self.thumbnail_store.clone();
        move |preview: &DragPreview| -> View<Message> {
            if chosen && let Some(custom) = &custom_pile {
                custom(preview)
            } else {
                drag::grid_drag_preview(
                    &drag_entries,
                    idx,
                    &drag_selection,
                    &drag_thumbs,
                    preview,
                    gathered,
                )
            }
        }
    }

    /// The tile of the file at `idx`, using `custom_pile` for its multi-item
    /// drag preview when chosen.
    pub(crate) fn tile_with_drag_preview(
        &self,
        idx: usize,
        custom_pile: Option<DragPreviewFn>,
    ) -> View<Message> {
        let Some(entry) = self.entries.get(idx) else {
            return empty();
        };
        let (win_id, pane_idx, zoom) = (self.win_id, self.pane_idx, self.zoom);
        let (cell_w, cell_h) = self.cell;
        let chosen = self.selection.is_chosen(idx);
        let thumb = view_thumbnail(entry, idx, self.thumbnails, &self.thumbnail_store);
        let icon_area =
            file_icon(entry, thumb.as_deref(), zoom, 8.0).align(Align::Center, Align::Center);
        let badges = self.tile_badges(entry, chosen);

        let icon_box = overlay![icon_area, ..badges]
            .min_size(zoom, zoom)
            .max_width(zoom)
            .max_height(zoom);
        let icon_box = tile_icon_row(icon_box.into(), entry, self.show_tags);

        let tile_pad = grid_tile_padding();
        let text_width = cell_w - 2.0 * tile_pad;
        let alone = self.alone == Some(idx);
        let truncates = may_truncate(&entry.display_name, text_width);
        let overflowing = self.on_wallpaper && alone && truncates;
        let (wp_ink, wp_shadow) = wallpaper_ink(self.wallpaper_light);
        let name_lbl =
            self.tile_name_label(entry, alone, text_width, overflowing, wp_ink, wp_shadow);
        let cap_views = self.tile_captions(entry, text_width, overflowing, wp_ink, wp_shadow);

        let inner = column![icon_box, name_lbl, ..cap_views]
            .spacing(4.0)
            .margin(Insets::all(tile_pad));

        let event_entries = Rc::clone(&self.entries);
        let event_selection = Rc::clone(&self.selection);
        let carry_entries = Rc::clone(&self.entries);
        let carry_selection = Rc::clone(&self.selection);
        let drag_icon = self.tile_drag_preview(idx, chosen, custom_pile);
        let base = overlay![inner]
            .min_size(grid_tile_min_width(zoom), 0.0)
            .radius(12.0)
            .selected(chosen);
        let mut tile = if self.on_wallpaper {
            wallpaper_tile(base, chosen, self.wallpaper_light)
        } else {
            washed_tile(base, chosen)
        };
        if truncates {
            tile = tile.tooltip(entry.display_name.clone());
        }
        let tile = tile
            .on_press_with(move |mods| Message::ItemClick(win_id, pane_idx, idx, mods))
            .on_secondary_press(move |x, y| {
                Message::OpenItemMenu(win_id, pane_idx, idx, (x, y), false)
            })
            .on_finger_menu(move |x, y| Message::OpenItemMenu(win_id, pane_idx, idx, (x, y), true))
            .on_drag(move |drag| {
                file_drag_event_lazy(win_id, &drag, || {
                    drag_uris_for(&event_entries, &event_selection, idx).into()
                })
            });
        let mut tile = attach_draggable_files(
            tile,
            move || drag_uris_for(&carry_entries, &carry_selection, idx),
            drag_icon,
        )
        .accessible_name(entry.display_name.clone());

        if let Some(target) = entry.target_location() {
            if !self.on_wallpaper {
                tile = tile.on_middle_press(Message::NewTab(win_id, Some(target.clone())));
            }
            if entry.target_uri.is_none() {
                let opens = Message::Navigate(win_id, pane_idx, target.clone());
                tile = drop_highlight(takes_files(tile, win_id, target, Some(opens)));
            }
        }
        if let Some(opacity) = entry_opacity(&self.cut, &self.dragging, entry) {
            tile = tile.opacity(opacity);
        }
        let tile = if alone || (chosen && self.on_wallpaper) {
            chosen_tile(
                tile.into(),
                alone.then_some(cell_h),
                self.on_wallpaper,
                self.wallpaper_light,
                overflowing,
            )
        } else {
            tile.into()
        };
        tile.align(Align::Center, Align::Start)
            .key(entry.path.clone())
    }
}

/// A chosen tile's backing under its soft accent wash: opaque `paint::WINDOW`
/// in a file manager window so an expanded name covers tiles below; over the
/// wallpaper, a frosted floating card (`Tier::Menu`) when an expanded name
/// overflows onto lower tiles, or a soft translucent lift otherwise.
pub(crate) fn chosen_tile(
    tile: View<Message>,
    cell_height: Option<f32>,
    on_wallpaper: bool,
    wallpaper_light: bool,
    overflowing: bool,
) -> View<Message> {
    let backing = if on_wallpaper && overflowing {
        empty().radius(12.0).part(Tier::Menu)
    } else if on_wallpaper {
        let lift = if wallpaper_light {
            [0.0, 0.0, 0.0, 0.06]
        } else {
            [1.0, 1.0, 1.0, 0.12]
        };
        empty().background(lift).radius(12.0)
    } else {
        empty().background(paint::WINDOW).radius(12.0)
    };
    let tile = overlay![backing, tile.align(Align::Fill, Align::Start)];
    match cell_height {
        Some(height) => tile.visible_height(height).input_overflow().into(),
        None => tile.into(),
    }
}

pub(crate) fn drag_uris_for(
    entries: &[FileEntry],
    selection: &Selection,
    idx: usize,
) -> Vec<String> {
    if selection.is_chosen(idx) && !selection.is_empty() {
        selection
            .chosen()
            .filter_map(|i| entries.get(i))
            .map(FileEntry::uri)
            .collect()
    } else {
        entries.get(idx).map(FileEntry::uri).into_iter().collect()
    }
}

fn attach_draggable_files<V: WidgetInput<Message = Message>>(
    view: V,
    uris: impl Fn() -> Vec<String> + 'static,
    icon: impl Fn(&DragPreview) -> View<Message> + 'static,
) -> V {
    view.draggable_files_lazy(uris, icon)
}

struct GridKey {
    win_id: WindowId,
    pane_idx: usize,
    pane_id: u64,
    is_active: bool,
    location: Location,
    listed_at: Option<Location>,
    has_search_results: bool,
    search_open: bool,
    filter_clearance: f32,
    top_clearance: f32,
    bottom_clearance: f32,
    entries: Rc<Vec<FileEntry>>,
    selection: Rc<Selection>,
    sel_mode: bool,
    grid_zoom: u32,
    cursor: Option<PathBuf>,
    stepped: u64,
    cut: Rc<HashSet<String>>,
    dragging: Rc<HashSet<String>>,
    prefs_gen: u64,
    icon_gen: u64,
    thumb_gen: u64,
    thumbnails: crate::thumbnails::ThumbnailStore,
    density: meridian_toolkit::Density,
    clock_24h: bool,
}

impl PartialEq for GridKey {
    fn eq(&self, other: &Self) -> bool {
        self.win_id == other.win_id
            && self.pane_idx == other.pane_idx
            && self.pane_id == other.pane_id
            && self.is_active == other.is_active
            && self.location == other.location
            && self.listed_at == other.listed_at
            && self.has_search_results == other.has_search_results
            && self.search_open == other.search_open
            && self.filter_clearance.to_bits() == other.filter_clearance.to_bits()
            && self.top_clearance.to_bits() == other.top_clearance.to_bits()
            && self.bottom_clearance.to_bits() == other.bottom_clearance.to_bits()
            && Rc::ptr_eq(&self.entries, &other.entries)
            && Rc::ptr_eq(&self.selection, &other.selection)
            && self.sel_mode == other.sel_mode
            && self.grid_zoom == other.grid_zoom
            && self.cursor == other.cursor
            && self.stepped == other.stepped
            && Rc::ptr_eq(&self.cut, &other.cut)
            && Rc::ptr_eq(&self.dragging, &other.dragging)
            && self.prefs_gen == other.prefs_gen
            && self.icon_gen == other.icon_gen
            && self.thumb_gen == other.thumb_gen
            && self.density == other.density
            && self.clock_24h == other.clock_24h
    }
}

fn build_grid(
    win_id: WindowId,
    pane_idx: usize,
    is_active: bool,
    pane: &PaneState,
    marks: FileMarks<'_>,
    chrome: PaneChrome,
) -> View<Message> {
    let key = GridKey {
        win_id,
        pane_idx,
        pane_id: pane.id,
        is_active,
        location: pane.location.clone(),
        listed_at: pane.listed_at.clone(),
        has_search_results: pane.search_results.is_some(),
        search_open: pane.search_open,
        filter_clearance: search_filter_clearance(pane),
        top_clearance: chrome.top,
        bottom_clearance: chrome.bottom,
        entries: pane.visible_entries_rc(),
        selection: Rc::clone(&pane.selection),
        sel_mode: pane.selection_mode,
        grid_zoom: pane.grid_zoom,
        cursor: pane.cursor.clone(),
        stepped: pane.stepped,
        cut: Rc::clone(marks.cut),
        dragging: Rc::clone(marks.dragging),
        prefs_gen: crate::prefs::generation(),
        icon_gen: crate::custom_icon::generation(),
        thumb_gen: pane.thumb_gen,
        thumbnails: marks.thumbnails.clone(),
        density: meridian_toolkit::density(),
        clock_24h: marks.clock_24h,
    };
    memo(key, render_grid).expand()
}

fn render_grid(key: &GridKey) -> View<Message> {
    let win_id = key.win_id;
    let pane_idx = key.pane_idx;
    let entries = Rc::clone(&key.entries);
    let count = entries.len();
    let zoom = key.grid_zoom.clamp(48, 256) as f32;
    let (captions, show_tags): (Rc<[String]>, bool) = crate::prefs::with_views(|v| {
        let caps = v
            .captions
            .iter()
            .filter(|c| c.as_str() != "none" && !c.is_empty())
            .take(3)
            .cloned()
            .collect();
        (caps, v.use_tags)
    });
    let (cell_w, cell_h) = grid_cell(zoom, captions.len() as f32);
    let cursor = key
        .cursor
        .as_ref()
        .and_then(|cursor| entries.iter().position(|entry| &entry.path == cursor));

    let tiles = GridTiles {
        win_id,
        pane_idx,
        entries,
        selection: Rc::clone(&key.selection),
        sel_mode: key.sel_mode,
        show_tags,
        zoom,
        captions,
        cell: (cell_w, cell_h),
        cut: Rc::clone(&key.cut),
        dragging: Rc::clone(&key.dragging),
        on_wallpaper: false,
        wallpaper_light: false,
        clock_24h: key.clock_24h,
        alone: (key.selection.chosen().next()).filter(|_| key.selection.len() == 1),
        thumbnails: crate::prefs::thumbnails_for(&key.location),
        thumbnail_store: key.thumbnails.clone(),
        is_network_page: key.location == Location::Network,
    };
    let alone = tiles.alone;
    let spacing = grid_spacing();
    let grid_view = lazy_grid(4, count, (cell_w, cell_h), move |idx| tiles.tile(idx))
        .raise(alone)
        .spacing(spacing)
        .fit_columns(1, 16)
        .on_band(move |band| Message::BandSelect(win_id, pane_idx, band.into()))
        .on_step(cursor, move |to, keys| {
            Message::Step(win_id, pane_idx, to, keys)
        })
        .on_key(move |keystroke| files_key(win_id, keystroke));
    let grid_view = if key.is_active && !key.search_open {
        grid_view.autofocus()
    } else {
        grid_view
    };
    let grid_view = match cursor {
        Some(at) => grid_view.scroll_into_view(at, at, key.stepped),
        None => grid_view,
    };

    scroll(
        Axis::Down,
        grid_view
            .key(pane_focus_key(win_id, pane_idx))
            .margin(Insets {
                top: spacing + key.filter_clearance,
                right: spacing,
                bottom: spacing,
                left: spacing,
            }),
    )
    .scroll_insets(key.top_clearance, key.bottom_clearance)
    .expand()
    .on_secondary_press(move |x, y| Message::OpenBgMenu(win_id, pane_idx, (x, y)))
    .key((
        "grid-scroll",
        key.pane_id,
        key.listed_at.clone(),
        key.has_search_results,
    ))
    .into()
}

struct ListKey {
    win_id: WindowId,
    pane_idx: usize,
    pane_id: u64,
    is_active: bool,
    location: Location,
    listed_at: Option<Location>,
    entries: Rc<Vec<FileEntry>>,
    depths: Option<Rc<Vec<usize>>>,
    has_search_results: bool,
    search_open: bool,
    filter_clearance: f32,
    top_clearance: f32,
    bottom_clearance: f32,
    unfolds: bool,
    selection: Rc<Selection>,
    sel_mode: bool,
    sort_key: SortKey,
    sort_reversed: bool,
    list_zoom: u32,
    expanded_dirs: Rc<HashSet<PathBuf>>,
    column_widths: Rc<HashMap<&'static str, f32>>,
    cursor: Option<PathBuf>,
    stepped: u64,
    cut: Rc<HashSet<String>>,
    dragging: Rc<HashSet<String>>,
    prefs_gen: u64,
    icon_gen: u64,
    thumb_gen: u64,
    thumbnails: crate::thumbnails::ThumbnailStore,
    density: meridian_toolkit::Density,
    clock_24h: bool,
}

impl PartialEq for ListKey {
    fn eq(&self, other: &Self) -> bool {
        self.win_id == other.win_id
            && self.pane_idx == other.pane_idx
            && self.pane_id == other.pane_id
            && self.is_active == other.is_active
            && self.location == other.location
            && self.listed_at == other.listed_at
            && Rc::ptr_eq(&self.entries, &other.entries)
            && match (&self.depths, &other.depths) {
                (None, None) => true,
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                _ => false,
            }
            && self.has_search_results == other.has_search_results
            && self.search_open == other.search_open
            && self.filter_clearance.to_bits() == other.filter_clearance.to_bits()
            && self.top_clearance.to_bits() == other.top_clearance.to_bits()
            && self.bottom_clearance.to_bits() == other.bottom_clearance.to_bits()
            && self.unfolds == other.unfolds
            && Rc::ptr_eq(&self.selection, &other.selection)
            && self.sel_mode == other.sel_mode
            && self.sort_key == other.sort_key
            && self.sort_reversed == other.sort_reversed
            && self.list_zoom == other.list_zoom
            && Rc::ptr_eq(&self.expanded_dirs, &other.expanded_dirs)
            && Rc::ptr_eq(&self.column_widths, &other.column_widths)
            && self.cursor == other.cursor
            && self.stepped == other.stepped
            && Rc::ptr_eq(&self.cut, &other.cut)
            && Rc::ptr_eq(&self.dragging, &other.dragging)
            && self.prefs_gen == other.prefs_gen
            && self.icon_gen == other.icon_gen
            && self.thumb_gen == other.thumb_gen
            && self.density == other.density
            && self.clock_24h == other.clock_24h
    }
}

fn build_list(
    win_id: WindowId,
    pane_idx: usize,
    is_active: bool,
    pane: &PaneState,
    marks: FileMarks<'_>,
    chrome: PaneChrome,
) -> View<Message> {
    let key = ListKey {
        win_id,
        pane_idx,
        pane_id: pane.id,
        is_active,
        location: pane.location.clone(),
        listed_at: pane.listed_at.clone(),
        entries: pane.visible_entries_rc(),
        depths: if pane.search_results.is_some() {
            None
        } else {
            Some(Rc::clone(&pane.tree_depths))
        },
        has_search_results: pane.search_results.is_some(),
        search_open: pane.search_open,
        filter_clearance: search_filter_clearance(pane),
        top_clearance: chrome.top,
        bottom_clearance: chrome.bottom,
        unfolds: pane.unfolds(),
        selection: Rc::clone(&pane.selection),
        sel_mode: pane.selection_mode,
        sort_key: pane.sort_key,
        sort_reversed: pane.sort_reversed,
        list_zoom: pane.list_zoom,
        expanded_dirs: Rc::clone(&pane.expanded_dirs),
        column_widths: Rc::clone(&pane.column_widths),
        cursor: pane.cursor.clone(),
        stepped: pane.stepped,
        cut: Rc::clone(marks.cut),
        dragging: Rc::clone(marks.dragging),
        prefs_gen: crate::prefs::generation(),
        icon_gen: crate::custom_icon::generation(),
        thumb_gen: pane.thumb_gen,
        thumbnails: marks.thumbnails.clone(),
        density: meridian_toolkit::density(),
        clock_24h: marks.clock_24h,
    };
    memo(key, render_list).expand()
}

struct ListColumns {
    columns: Vec<TableColumn<Message>>,
    widths: Rc<[f32]>,
    sort_keys: Vec<Option<SortKey>>,
    ids: Rc<[&'static str]>,
}

fn optional_column_spec(id: &str) -> (f32, Option<SortKey>) {
    match id {
        "size" => (88.0, Some(SortKey::Size)),
        "type" => (92.0, Some(SortKey::Type)),
        "modified" => (148.0, Some(SortKey::Modified)),
        "owner" | "group" => (104.0, None),
        "permissions" => (112.0, None),
        _ => (148.0, None),
    }
}

fn build_table_column(
    id: &str,
    title: String,
    width: Option<f32>,
    saved_widths: &HashMap<&'static str, f32>,
) -> (TableColumn<Message>, f32) {
    let width = width.map(|w| saved_widths.get(id).copied().unwrap_or(w));
    let align = if id == "size" {
        Align::End
    } else {
        Align::Start
    };
    let mut col = TableColumn::new(title).align(align);
    if matches!(
        id,
        "size" | "modified" | "accessed" | "created" | "trashed-on"
    ) {
        col = col.sort_desc_first();
    }
    col = match width {
        Some(w) => col.width(w),
        None => col.fill(),
    };
    if id != "star" {
        col = col.resizable();
    }
    (col, width.unwrap_or_default())
}

struct ListColumnSpec {
    id: &'static str,
    title: String,
    width: Option<f32>,
    sort: Option<SortKey>,
    shows: bool,
}

fn fixed_list_columns(has_search_results: bool, is_trash: bool) -> [ListColumnSpec; 3] {
    [
        ListColumnSpec {
            id: "location",
            title: tr!("location"),
            width: None,
            sort: None,
            shows: has_search_results,
        },
        ListColumnSpec {
            id: "trashed-from",
            title: tr!("original-location"),
            width: Some(200.0),
            sort: None,
            shows: is_trash,
        },
        ListColumnSpec {
            id: "trashed-on",
            title: tr!("trashed-on"),
            width: Some(148.0),
            sort: Some(SortKey::Trashed),
            shows: is_trash,
        },
    ]
}

fn list_columns(key: &ListKey, visible_cols: &[String]) -> ListColumns {
    let shown = |id: &str| visible_cols.iter().any(|c| c == id);
    let fixed = fixed_list_columns(key.has_search_results, key.location == Location::Trash);
    let optional = crate::file_utils::optional_columns()
        .into_iter()
        .map(|(id, title)| {
            let (width, sort) = optional_column_spec(id);
            ListColumnSpec {
                id,
                title,
                width: Some(width),
                sort,
                shows: shown(id),
            }
        });
    let star = ListColumnSpec {
        id: "star",
        title: String::new(),
        width: Some(key.density.metrics().small_button + STAR_ROOM),
        sort: None,
        shows: shown("star"),
    };
    let mut columns = vec![TableColumn::new(tr!("name")).fill()];
    let mut widths_vec = vec![0.0f32];
    let mut sort_keys: Vec<Option<SortKey>> = vec![Some(SortKey::Name)];
    let mut col_ids: Vec<&'static str> = vec!["name"];
    for spec in fixed.into_iter().chain(optional).chain([star]) {
        if spec.shows {
            let (col, resolved_w) =
                build_table_column(spec.id, spec.title, spec.width, &key.column_widths);
            columns.push(col);
            widths_vec.push(resolved_w);
            sort_keys.push(spec.sort);
            col_ids.push(spec.id);
        }
    }
    ListColumns {
        columns,
        widths: widths_vec.into(),
        sort_keys,
        ids: col_ids.into(),
    }
}

struct ListCellCtx {
    win_id: WindowId,
    pane_idx: usize,
    entries: Rc<Vec<FileEntry>>,
    depths: Option<Rc<Vec<usize>>>,
    unfolds: bool,
    expanded: Rc<HashSet<PathBuf>>,
    selection: Rc<Selection>,
    sel_mode: bool,
    thumbnails: bool,
    thumbnail_store: crate::thumbnails::ThumbnailStore,
    show_tags: bool,
    icon_size: f32,
    expander_w: f32,
    col_ids: Rc<[&'static str]>,
    is_network_page: bool,
    clock_24h: bool,
}

impl ListCellCtx {
    fn tree_expander(&self, entry: &FileEntry) -> View<Message> {
        if !entry.is_dir {
            return empty().min_size(self.expander_w, 1.0);
        }
        let open = self.expanded.contains(&entry.path);
        let tip = if open { tr!("collapse") } else { tr!("expand") };
        overlay![
            icon("go-next-symbolic", 12.0)
                .align(Align::Center, Align::Center)
                .turn(if open { 90.0 } else { 0.0 })
                .animate(Spring::QUICK)
                .key("chevron")
        ]
        .min_size(self.expander_w, self.expander_w)
        .radius(meridian_style::control_radius(self.expander_w))
        .hover_background(paint::LIST_ROW_HOVER)
        .pressed_background(paint::LIST_ROW_PRESSED)
        .color_transition(Spring::QUICK)
        .press_scale()
        .align(Align::Center, Align::Center)
        .tooltip(tip.clone())
        .accessible_name(tip)
        .role(Role::Button)
        .on_press(Message::ToggleTreeDir(
            self.win_id,
            self.pane_idx,
            entry.path.clone(),
        ))
        .into()
    }

    fn name_cell(&self, entry: &FileEntry, at: usize) -> View<Message> {
        let depth = self
            .depths
            .as_deref()
            .and_then(|d| d.get(at).copied())
            .unwrap_or(0);
        let indent = (depth > 0).then(|| empty().min_size(depth as f32 * self.expander_w, 1.0));
        let expander = self.unfolds.then(|| self.tree_expander(entry));
        let check_box = self.sel_mode.then(|| check(self.selection.is_chosen(at)));
        let thumb = view_thumbnail(entry, at, self.thumbnails, &self.thumbnail_store);
        let thumb_or_icon = file_icon(entry, thumb.as_deref(), self.icon_size, 4.0)
            .align(Align::Center, Align::Center);
        let tag_dots = self.show_tags.then(|| tag_dot_row(entry, 3)).flatten();
        let proto_tag = self
            .is_network_page
            .then_some(entry.protocol_tag.as_deref())
            .flatten()
            .map(protocol_sticker);
        row![
            ..indent,
            ..expander,
            ..check_box,
            thumb_or_icon,
            label(entry.display_name.clone())
                .ellipsize_in_middle()
                .align(Align::Start, Align::Center),
            ..proto_tag,
            ..emblems(entry)
                .into_iter()
                .map(|emblem| emblem.align(Align::Center, Align::Center)),
            empty().expand_width(),
            ..tag_dots,
        ]
        .spacing(8.0)
        .align(Align::Fill, Align::Center)
        .into()
    }

    fn star_cell(&self, entry: &FileEntry) -> View<Message> {
        let name = if entry.is_starred {
            "starred-symbolic"
        } else {
            "non-starred-symbolic"
        };
        icon_button(name, tr!("favorite"))
            .flat()
            .small()
            .opacity(if entry.is_starred { 1.0 } else { 0.35 })
            .on_press(Message::ToggleStar(self.win_id, entry.path.clone()))
            .into()
    }

    fn cell(&self, at: usize, col_idx: usize) -> View<Message> {
        let entry = &self.entries[at];
        let col_id = self.col_ids.get(col_idx).copied().unwrap_or("name");
        match col_id {
            "name" => self.name_cell(entry, at),
            "location" => dim(entry
                .path
                .parent()
                .map(crate::file_utils::folder_shown)
                .unwrap_or_default())
            .ellipsize_in_middle()
            .into(),
            "trashed-from" => dim(entry
                .trash_original
                .as_deref()
                .and_then(std::path::Path::parent)
                .map(crate::file_utils::folder_shown)
                .unwrap_or_default())
            .ellipsize_in_middle()
            .into(),
            "trashed-on" => dim(date(entry.trash_deleted.as_ref(), self.clock_24h)).into(),
            "size" if entry.is_dir => match entry.item_count {
                Some(n) => dim(crate::file_utils::format_item_count(n)).into(),
                None => dim("—".into()).into(),
            },
            "size" => dim(crate::prefs::size(entry.size)).into(),
            "type" => dim(entry.short_type())
                .tooltip(entry.type_description())
                .into(),
            "modified" => dim(date(entry.modified.as_ref(), self.clock_24h)).into(),
            "accessed" => dim(date(entry.accessed.as_ref(), self.clock_24h)).into(),
            "created" => dim(date(entry.created.as_ref(), self.clock_24h)).into(),
            "owner" => dim(entry.owner_name()).into(),
            "group" => dim(entry.group_name()).into(),
            "permissions" => dim(entry.permissions_string()).into(),
            "star" => self.star_cell(entry),
            _ => empty(),
        }
    }
}

struct RowInteractionCtx {
    win_id: WindowId,
    pane_idx: usize,
    entries: Rc<Vec<FileEntry>>,
    selection: Rc<Selection>,
    cut: Rc<HashSet<String>>,
    dragging: Rc<HashSet<String>>,
    thumbnails: crate::thumbnails::ThumbnailStore,
}

fn decorate_file_row(
    row: View<Message>,
    ctx: &RowInteractionCtx,
    at: usize,
    entry: &FileEntry,
) -> View<Message> {
    let win_id = ctx.win_id;
    let pane_idx = ctx.pane_idx;
    let gathered = if ctx.selection.is_chosen(at) && !ctx.selection.is_empty() {
        ctx.selection.len()
    } else {
        1
    };
    let event_entries = Rc::clone(&ctx.entries);
    let event_selection = Rc::clone(&ctx.selection);
    let carry_entries = Rc::clone(&ctx.entries);
    let carry_selection = Rc::clone(&ctx.selection);
    let drag_entries = Rc::clone(&ctx.entries);
    let drag_selection = Rc::clone(&ctx.selection);
    let drag_thumbs = ctx.thumbnails.clone();
    let row = row
        .on_key(move |keystroke| row_open_key(win_id, keystroke))
        .on_secondary_press(move |x, y| Message::OpenItemMenu(win_id, pane_idx, at, (x, y), false))
        .on_finger_menu(move |x, y| Message::OpenItemMenu(win_id, pane_idx, at, (x, y), true))
        .on_drag(move |drag| {
            file_drag_event_lazy(win_id, &drag, || {
                drag_uris_for(&event_entries, &event_selection, at).into()
            })
        });
    let mut row = attach_draggable_files(
        row,
        move || drag_uris_for(&carry_entries, &carry_selection, at),
        move |preview| {
            drag::row_drag_preview(
                &drag_entries,
                at,
                &drag_selection,
                &drag_thumbs,
                preview,
                gathered,
            )
        },
    )
    .accessible_name(entry.display_name.clone());
    if let Some(target) = entry.target_location() {
        row = row.on_middle_press(Message::NewTab(win_id, Some(target.clone())));
        if entry.target_uri.is_none() {
            let opens = Message::Navigate(win_id, pane_idx, target.clone());
            row = drop_highlight(takes_files(row, win_id, target, Some(opens)));
        }
    }
    if let Some(opacity) = entry_opacity(&ctx.cut, &ctx.dragging, entry) {
        row = row.opacity(opacity);
    }
    row.key(list_row_key(win_id, pane_idx, &entry.path))
}

fn row_open_key(win_id: WindowId, keystroke: &Keystroke) -> Option<Message> {
    let keys = keystroke.modifiers;
    let plain = keystroke.pressed
        && !keystroke.repeat
        && !keys.control
        && !keys.alt
        && !keys.logo
        && !keys.shift;
    (plain
        && matches!(
            keystroke.keysym,
            Keysym::Return | Keysym::KP_Enter | Keysym::ISO_Enter
        ))
    .then_some(Message::OpenSelected(win_id))
}

fn list_key_message(
    win_id: WindowId,
    pane_idx: usize,
    unfolds: bool,
    keystroke: &Keystroke,
) -> Option<Message> {
    let keys = keystroke.modifiers;
    let bare = keystroke.pressed && !keys.control && !keys.alt && !keys.logo;
    match keystroke.keysym {
        Keysym::Right | Keysym::plus | Keysym::KP_Add if bare && unfolds => {
            Some(Message::UnfoldAtCursor(win_id, pane_idx, true))
        }
        Keysym::Left | Keysym::minus | Keysym::KP_Subtract if bare && unfolds => {
            Some(Message::UnfoldAtCursor(win_id, pane_idx, false))
        }
        _ => files_key(win_id, keystroke),
    }
}

fn active_sort(sort_keys: &[Option<SortKey>], key: &ListKey) -> Option<Sorted> {
    sort_keys
        .iter()
        .position(|k| *k == Some(key.sort_key))
        .map(|column| Sorted {
            column,
            ascending: !key.sort_reversed,
        })
}

fn build_list_table(
    key: &ListKey,
    cols: ListColumns,
    cell_ctx: ListCellCtx,
    row_ctx: RowInteractionCtx,
    cursor: Option<usize>,
) -> View<Message> {
    let (win_id, pane_idx) = (key.win_id, key.pane_idx);
    let sorted = active_sort(&cols.sort_keys, key);
    let (sort_keys, resized_ids, widths) = (cols.sort_keys, cols.ids, cols.widths);
    let icon_size = key.list_zoom.clamp(16, 64) as f32;
    let chosen = Rc::clone(&key.selection);
    let tbl = table(cols.columns, key.entries.len(), move |at, col_idx| {
        cell_ctx.cell(at, col_idx)
    })
    .sorted(sorted, move |s| {
        sort_keys
            .get(s.column)
            .and_then(|k| *k)
            .map_or(Message::Noop, |sort| {
                in_pane(
                    win_id,
                    pane_idx,
                    Message::SetSort(win_id, sort, !s.ascending),
                )
            })
    })
    .on_press(move |at, keys| Message::ItemClick(win_id, pane_idx, at, keys))
    .row_selected(move |at| chosen.is_chosen(at))
    .each_row(move |at, row| match row_ctx.entries.get(at) {
        Some(entry) => decorate_file_row(row, &row_ctx, at, entry),
        None => row,
    })
    .row_height(list_row_height(icon_size))
    .row_spacing(list_row_spacing())
    .washed()
    .fill_min_width(NAME_LEAST)
    .top_clearance(key.top_clearance + key.filter_clearance)
    .scroll_insets(0.0, 8.0 + key.bottom_clearance)
    .on_resize(move |resize| {
        let at = resize.column;
        Message::ColumnResize(
            win_id,
            pane_idx,
            resized_ids[at],
            widths[at],
            resize.wider,
            resize.ended,
        )
    })
    .on_band(move |band| Message::BandSelect(win_id, pane_idx, band.into()))
    .on_scrolled_bounds(move |bounds| Message::ListScrolled(win_id, pane_idx, bounds.offset))
    .on_step(cursor, move |to, keys| {
        Message::Step(win_id, pane_idx, to, keys)
    });
    let tbl = if key.is_active && !key.search_open {
        tbl.autofocus()
    } else {
        tbl
    };
    let tbl: View<Message> = match cursor {
        Some(at) => tbl.scroll_into_view(at, at, key.stepped).into(),
        None => tbl.into(),
    };
    tbl.key(list_table_key(
        key.pane_id,
        key.listed_at.clone(),
        key.has_search_results,
    ))
}

fn render_list(key: &ListKey) -> View<Message> {
    let win_id = key.win_id;
    let pane_idx = key.pane_idx;
    let entries = Rc::clone(&key.entries);
    let (visible_cols, show_tags) =
        crate::prefs::with_views(|v| (v.visible_columns.clone(), v.use_tags));
    let cols = list_columns(key, &visible_cols);
    let cursor = key
        .cursor
        .as_ref()
        .and_then(|cursor| entries.iter().position(|entry| &entry.path == cursor));
    let cell_ctx = ListCellCtx {
        win_id,
        pane_idx,
        entries: Rc::clone(&entries),
        depths: key.depths.as_ref().map(Rc::clone),
        unfolds: key.unfolds && !key.search_open,
        expanded: Rc::clone(&key.expanded_dirs),
        selection: Rc::clone(&key.selection),
        sel_mode: key.sel_mode,
        thumbnails: crate::prefs::thumbnails_for(&key.location),
        thumbnail_store: key.thumbnails.clone(),
        show_tags,
        icon_size: key.list_zoom.clamp(16, 64) as f32,
        expander_w: key.density.metrics().small_button,
        col_ids: Rc::clone(&cols.ids),
        is_network_page: key.location == Location::Network,
        clock_24h: key.clock_24h,
    };
    let row_ctx = RowInteractionCtx {
        win_id,
        pane_idx,
        entries: Rc::clone(&entries),
        selection: Rc::clone(&key.selection),
        cut: Rc::clone(&key.cut),
        dragging: Rc::clone(&key.dragging),
        thumbnails: key.thumbnails.clone(),
    };
    let unfolds = key.unfolds;
    let tbl = build_list_table(key, cols, cell_ctx, row_ctx, cursor)
        .on_key(move |keystroke| list_key_message(win_id, pane_idx, unfolds, keystroke));
    overlay![tbl]
        .expand()
        .on_secondary_press(move |x, y| Message::OpenBgMenu(win_id, pane_idx, (x, y)))
        .into()
}

/// Text in a list's column beside the name, dimmed.
fn dim(text: String) -> meridian_toolkit::Label<Message> {
    label(text).opacity(DIM).ellipsize()
}

fn date(at: Option<&jiff::Timestamp>, clock_24h: bool) -> String {
    at.map(|ts| crate::prefs::date(ts, clock_24h))
        .unwrap_or_default()
}

/// The key of a pane's file list or grid, focused when search closes or results take focus.
pub(crate) fn pane_focus_key(win_id: WindowId, pane_idx: usize) -> (&'static str, WindowId, usize) {
    ("pane-files", win_id, pane_idx)
}

pub(crate) fn list_table_key(
    pane_id: u64,
    listed_at: Option<Location>,
    has_search_results: bool,
) -> (&'static str, u64, Option<Location>, bool) {
    ("list-table", pane_id, listed_at, has_search_results)
}

/// The key of a list view row, scoped to its window and pane so focus requests hit the right pane.
pub(crate) fn list_row_key(
    win_id: WindowId,
    pane_idx: usize,
    path: &Path,
) -> (&'static str, WindowId, usize, PathBuf) {
    ("list-row", win_id, pane_idx, path.to_path_buf())
}

/// The key of the empty view at the end of a pane's Columns view, brought
/// into sight to keep the strip at its end.
pub(crate) fn strip_end(win_id: WindowId, pane_idx: usize) -> (&'static str, WindowId, usize) {
    ("strip-end", win_id, pane_idx)
}

fn strip_column_eq(a: &StripColumn, b: &StripColumn) -> bool {
    a.dir == b.dir
        && match (&a.entries, &b.entries) {
            (None, None) => true,
            (Some(ea), Some(eb)) => Rc::ptr_eq(ea, eb),
            _ => false,
        }
}

struct StripKey {
    win_id: WindowId,
    pane_idx: usize,
    pane_id: u64,
    is_active: bool,
    location: Location,
    listed_at: Option<Location>,
    has_search_results: bool,
    search_open: bool,
    filter_clearance: f32,
    top_clearance: f32,
    bottom_clearance: f32,
    entries: Rc<Vec<FileEntry>>,
    selection: Rc<Selection>,
    sel_mode: bool,
    list_zoom: u32,
    cursor: Option<PathBuf>,
    stepped: u64,
    strip: Vec<StripColumn>,
    strip_next: Option<StripColumn>,
    cut: Rc<HashSet<String>>,
    dragging: Rc<HashSet<String>>,
    prefs_gen: u64,
    icon_gen: u64,
    thumb_gen: u64,
    thumbnails: crate::thumbnails::ThumbnailStore,
    density: meridian_toolkit::Density,
}

impl PartialEq for StripKey {
    fn eq(&self, other: &Self) -> bool {
        self.win_id == other.win_id
            && self.pane_idx == other.pane_idx
            && self.pane_id == other.pane_id
            && self.is_active == other.is_active
            && self.location == other.location
            && self.listed_at == other.listed_at
            && self.has_search_results == other.has_search_results
            && self.search_open == other.search_open
            && self.filter_clearance.to_bits() == other.filter_clearance.to_bits()
            && self.top_clearance.to_bits() == other.top_clearance.to_bits()
            && self.bottom_clearance.to_bits() == other.bottom_clearance.to_bits()
            && Rc::ptr_eq(&self.entries, &other.entries)
            && Rc::ptr_eq(&self.selection, &other.selection)
            && self.sel_mode == other.sel_mode
            && self.list_zoom == other.list_zoom
            && self.cursor == other.cursor
            && self.stepped == other.stepped
            && self.strip.len() == other.strip.len()
            && self
                .strip
                .iter()
                .zip(&other.strip)
                .all(|(a, b)| strip_column_eq(a, b))
            && match (&self.strip_next, &other.strip_next) {
                (None, None) => true,
                (Some(a), Some(b)) => strip_column_eq(a, b),
                _ => false,
            }
            && Rc::ptr_eq(&self.cut, &other.cut)
            && Rc::ptr_eq(&self.dragging, &other.dragging)
            && self.prefs_gen == other.prefs_gen
            && self.icon_gen == other.icon_gen
            && self.thumb_gen == other.thumb_gen
            && self.density == other.density
    }
}

/// The folders on the path to the one being viewed, each a column with
/// the next folder on the path marked, that folder's own column, and what
/// the one folder chosen there holds.
fn build_strip(
    win_id: WindowId,
    pane_idx: usize,
    is_active: bool,
    pane: &PaneState,
    marks: FileMarks<'_>,
    chrome: PaneChrome,
) -> View<Message> {
    let key = StripKey {
        win_id,
        pane_idx,
        pane_id: pane.id,
        is_active,
        location: pane.location.clone(),
        listed_at: pane.listed_at.clone(),
        has_search_results: pane.search_results.is_some(),
        search_open: pane.search_open,
        filter_clearance: search_filter_clearance(pane),
        top_clearance: chrome.top,
        bottom_clearance: chrome.bottom,
        entries: pane.visible_entries_rc(),
        selection: Rc::clone(&pane.selection),
        sel_mode: pane.selection_mode,
        list_zoom: pane.list_zoom,
        cursor: pane.cursor.clone(),
        stepped: pane.stepped,
        strip: pane.strip.clone(),
        strip_next: pane.strip_next.clone(),
        cut: Rc::clone(marks.cut),
        dragging: Rc::clone(marks.dragging),
        prefs_gen: crate::prefs::generation(),
        icon_gen: crate::custom_icon::generation(),
        thumb_gen: pane.thumb_gen,
        thumbnails: marks.thumbnails.clone(),
        density: meridian_toolkit::density(),
    };
    memo(key, render_strip).expand()
}

fn render_strip(key: &StripKey) -> View<Message> {
    let (win_id, pane_idx) = (key.win_id, key.pane_idx);
    let icon_size = key.list_zoom.clamp(16, 64) as f32;
    let chrome = PaneChrome {
        top: key.top_clearance,
        bottom: key.bottom_clearance,
    };
    let marks = FileMarks {
        cut: &key.cut,
        dragging: &key.dragging,
        thumbnails: &key.thumbnails,
        clock_24h: true,
    };
    let here = key.location.as_path().map(PathBuf::from);
    let marks_path = key
        .strip
        .iter()
        .skip(1)
        .map(|column| Some(column.dir.clone()))
        .chain([here]);
    let mut columns: Vec<View<Message>> = key
        .strip
        .iter()
        .zip(marks_path)
        .map(|(column, mark)| {
            strip_column(
                win_id,
                pane_idx,
                column,
                mark.as_deref(),
                icon_size,
                chrome,
                key.filter_clearance,
                marks,
            )
        })
        .collect();
    columns.push(here_column_from_key(key, chrome));
    columns.extend(key.strip_next.iter().map(|column| {
        strip_column(
            win_id,
            pane_idx,
            column,
            None,
            icon_size,
            chrome,
            key.filter_clearance,
            marks,
        )
    }));
    let mut strip: Vec<View<Message>> = Vec::new();
    for column in columns {
        if !strip.is_empty() {
            strip.push(
                empty()
                    .min_size(1.0, 0.0)
                    .background(Paint::Foreground(meridian_style::LINE))
                    .expand_height(),
            );
        }
        strip.push(column);
    }
    strip.push(empty().key(strip_end(win_id, pane_idx)));
    // A press beside the columns is on empty room, as beside a grid's or a
    // list's files: it lets go of what was chosen, and dragged it moves no
    // window.
    scroll(Axis::Across, row(strip).expand_height())
        .expand()
        .on_press_with(move |keys| {
            Message::BandSelect(
                win_id,
                pane_idx,
                BandPick {
                    cells: Vec::new(),
                    keys,
                    ended: true,
                },
            )
        })
        .on_secondary_press(move |x, y| Message::OpenBgMenu(win_id, pane_idx, (x, y)))
        .key(("strip-scroll", key.pane_id))
        .into()
}

/// How tall a row of the Columns view holding an icon `icon_size` large is.
fn strip_row_height(icon_size: f32) -> f32 {
    list_row_height(icon_size)
}

/// Horizontal row of up to `limit` tag colour dots for list and Columns rows.
fn tag_dot_row(entry: &FileEntry, limit: usize) -> Option<View<Message>> {
    if entry.tags.is_empty() {
        return None;
    }
    let dots: Vec<View<Message>> = entry
        .tags
        .iter()
        .take(limit)
        .filter_map(|name| tags::color_of_tag(name))
        .map(|rgba| {
            meridian_toolkit::swatch(rgba)
                .min_size(7.0, 7.0)
                .max_width(7.0)
                .max_height(7.0)
                .radius(meridian_style::control_radius(7.0))
        })
        .collect();
    if dots.is_empty() {
        return None;
    }
    Some(
        row(dots)
            .spacing(3.0)
            .align(Align::Center, Align::Center)
            .into(),
    )
}

/// The lock and the link mark of `entry`, those it has.
fn emblems(entry: &FileEntry) -> Vec<View<Message>> {
    [
        entry.is_locked.then_some("changes-prevent-symbolic"),
        entry.is_symlink.then_some("go-jump-symbolic"),
    ]
    .into_iter()
    .flatten()
    .map(|name| icon(name, 16.0).opacity(DIM).into())
    .collect()
}

/// A row of the Columns view: the icon at `icon_size`, or the thumbnail
/// asked for as row `at` where `thumbnails`, the name, the lock, the
/// link mark, and any tag dots.
#[derive(Clone, Copy)]
struct StripRowStyle {
    icon_size: f32,
    thumbnails: bool,
    show_tags: bool,
    sel_mode: bool,
    is_network_page: bool,
}

fn strip_row(
    entry: &FileEntry,
    at: usize,
    chosen: bool,
    style: StripRowStyle,
    thumbnail_store: &crate::thumbnails::ThumbnailStore,
) -> View<Message> {
    let thumb = view_thumbnail(entry, at, style.thumbnails, thumbnail_store);
    let check_box = style.sel_mode.then(|| check(chosen));
    let shown: View<Message> = file_icon(entry, thumb.as_deref(), style.icon_size, 4.0);
    let tag_dots = style.show_tags.then(|| tag_dot_row(entry, 3)).flatten();
    let proto_tag = style
        .is_network_page
        .then_some(entry.protocol_tag.as_deref())
        .flatten()
        .map(protocol_sticker);
    overlay![
        row![
            ..check_box,
            shown.align(Align::Center, Align::Center),
            label(entry.display_name.clone())
                .ellipsize_in_middle()
                .align(Align::Start, Align::Center),
            ..proto_tag,
            empty().expand_width(),
            ..emblems(entry)
                .into_iter()
                .map(|emblem| emblem.align(Align::Center, Align::Center)),
            ..tag_dots,
        ]
        .spacing(6.0)
        .margin(Insets::x(10.0))
    ]
    .radius(8.0)
    .into()
}

/// A column of the Columns view as wide as each, scrolling its rows.
fn strip_scroll(
    rows: impl IntoView<Message>,
    chrome: PaneChrome,
    filter_clearance: f32,
) -> View<Message> {
    scroll(
        Axis::Down,
        rows.into().margin(Insets {
            top: 6.0 + filter_clearance,
            right: 6.0,
            bottom: 6.0,
            left: 6.0,
        }),
    )
    .scroll_insets(chrome.top, chrome.bottom)
    .min_size(STRIP_COLUMN, 0.0)
    .max_width(STRIP_COLUMN)
    .expand_height()
    .into()
}

/// A folder beside the one being viewed: a press on a folder in it goes
/// there, and on a file goes to the folder it is in and chooses it.
struct StripColumnRowCtx {
    win_id: WindowId,
    pane_idx: usize,
    dir: PathBuf,
    entries: Rc<Vec<FileEntry>>,
    marked: Option<usize>,
    style: StripRowStyle,
    cut: Rc<HashSet<String>>,
    dragging: Rc<HashSet<String>>,
    thumbnail_store: crate::thumbnails::ThumbnailStore,
}

impl StripColumnRowCtx {
    fn drag_preview(&self, at: usize) -> impl Fn(&DragPreview) -> View<Message> + 'static {
        let drag_entries = Rc::clone(&self.entries);
        let drag_thumbs = self.thumbnail_store.clone();
        let show_thumbnails = self.style.thumbnails;
        move |preview| {
            drag_entries.get(at).map_or_else(empty, |e| {
                let thumb = show_thumbnails
                    .then(|| drag_thumbs.thumbnail_for(e))
                    .flatten();
                drag::single_card(
                    file_icon(
                        e,
                        thumb.as_deref(),
                        drag::CARD_ICON_SIDE,
                        drag::CARD_ICON_RADIUS,
                    ),
                    preview,
                )
            })
        }
    }

    fn row(&self, at: usize) -> View<Message> {
        let Some(entry) = self.entries.get(at) else {
            return empty();
        };
        let win_id = self.win_id;
        let pane_idx = self.pane_idx;
        let chosen = self.marked == Some(at);
        let pressed = if entry.is_dir {
            Message::Navigate(win_id, pane_idx, Location::Path(entry.path.clone()))
        } else {
            Message::NavigateChoosing(
                win_id,
                pane_idx,
                Location::Path(self.dir.clone()),
                entry.path.clone(),
            )
        };
        let event_entries = Rc::clone(&self.entries);
        let carry_entries = Rc::clone(&self.entries);
        let menu_dir = self.dir.clone();
        let menu_path = entry.path.clone();
        let finger_dir = self.dir.clone();
        let finger_path = entry.path.clone();
        let row = washed_tile(
            strip_row(entry, at, chosen, self.style, &self.thumbnail_store).selected(chosen),
            chosen,
        )
        .on_press(pressed)
        .on_secondary_press(move |x, y| {
            Message::OpenStripMenu(Box::new(StripMenuTarget {
                win: win_id,
                pane: pane_idx,
                dir: menu_dir.clone(),
                item: Some(menu_path.clone()),
                at: (x, y),
                by_finger: false,
            }))
        })
        .on_finger_menu(move |x, y| {
            Message::OpenStripMenu(Box::new(StripMenuTarget {
                win: win_id,
                pane: pane_idx,
                dir: finger_dir.clone(),
                item: Some(finger_path.clone()),
                at: (x, y),
                by_finger: true,
            }))
        })
        .on_drag(move |drag| {
            file_drag_event_lazy(win_id, &drag, || {
                event_entries
                    .get(at)
                    .map(FileEntry::uri)
                    .into_iter()
                    .collect()
            })
        });
        let mut row = attach_draggable_files(
            row,
            move || {
                carry_entries
                    .get(at)
                    .map(FileEntry::uri)
                    .into_iter()
                    .collect()
            },
            self.drag_preview(at),
        )
        .accessible_name(entry.display_name.clone());
        if entry.is_dir {
            let opens = Message::Navigate(win_id, pane_idx, Location::Path(entry.path.clone()));
            row = row.on_middle_press(Message::NewTab(
                win_id,
                Some(Location::Path(entry.path.clone())),
            ));
            row = drop_highlight(takes_files(
                row,
                win_id,
                Location::Path(entry.path.clone()),
                Some(opens),
            ));
        }
        if let Some(opacity) = entry_opacity(&self.cut, &self.dragging, entry) {
            row = row.opacity(opacity);
        }
        row.key(entry.path.clone())
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "column builder forwards window, pane, icon, chrome, and file marks"
)]
fn strip_column(
    win_id: WindowId,
    pane_idx: usize,
    column: &StripColumn,
    mark: Option<&Path>,
    icon_size: f32,
    chrome: PaneChrome,
    filter_clearance: f32,
    marks: FileMarks<'_>,
) -> View<Message> {
    let entries: Rc<Vec<FileEntry>> = column
        .entries
        .as_ref()
        .map_or_else(|| Rc::new(Vec::new()), Rc::clone);
    let marked = mark.and_then(|mark| entries.iter().position(|entry| entry.path == mark));
    let dir = column.dir.clone();
    let count = entries.len();
    let row_ctx = StripColumnRowCtx {
        win_id,
        pane_idx,
        dir: dir.clone(),
        entries,
        marked,
        style: StripRowStyle {
            icon_size,
            thumbnails: crate::prefs::thumbnails_for(&Location::Path(dir)),
            show_tags: crate::prefs::use_tags(),
            sel_mode: false,
            is_network_page: false,
        },
        cut: Rc::clone(marks.cut),
        dragging: Rc::clone(marks.dragging),
        thumbnail_store: marks.thumbnails.clone(),
    };
    let rows = lazy_grid(1, count, (0.0, strip_row_height(icon_size)), move |at| {
        row_ctx.row(at)
    })
    .spacing(2.0)
    .fit_columns(1, 1);
    let rows = match marked {
        Some(at) => rows.scroll_into_view(at, at, mark.map(Path::to_path_buf)),
        None => rows,
    };
    let bg_dir = column.dir.clone();
    takes_files(
        strip_scroll(rows, chrome, filter_clearance).on_secondary_press(move |x, y| {
            Message::OpenStripMenu(Box::new(StripMenuTarget {
                win: win_id,
                pane: pane_idx,
                dir: bg_dir.clone(),
                item: None,
                at: (x, y),
                by_finger: false,
            }))
        }),
        win_id,
        Location::Path(column.dir.clone()),
        None,
    )
    .key(("strip", column.dir.clone()))
}

fn here_column_key(
    win_id: WindowId,
    pane_idx: usize,
    out: Option<&(Location, PathBuf)>,
    into: Option<&PathBuf>,
    keystroke: &Keystroke,
) -> Option<Message> {
    let plain = keystroke.pressed && keystroke.modifiers == Modifiers::default();
    match keystroke.keysym {
        Keysym::Left if plain => out.map(|(parent, here)| {
            Message::NavigateChoosing(win_id, pane_idx, parent.clone(), here.clone())
        }),
        Keysym::Right if plain => {
            into.map(|dir| Message::Navigate(win_id, pane_idx, Location::Path(dir.clone())))
        }
        _ => files_key(win_id, keystroke),
    }
}

fn here_column_rows(
    row_ctx: RowInteractionCtx,
    style: StripRowStyle,
) -> meridian_toolkit::LazyGrid<Message> {
    let win_id = row_ctx.win_id;
    let pane_idx = row_ctx.pane_idx;
    let count = row_ctx.entries.len();
    lazy_grid(
        1,
        count,
        (0.0, strip_row_height(style.icon_size)),
        move |at| {
            let Some(entry) = row_ctx.entries.get(at) else {
                return empty();
            };
            let chosen = row_ctx.selection.is_chosen(at);
            let row: View<Message> = washed_tile(
                strip_row(entry, at, chosen, style, &row_ctx.thumbnails).selected(chosen),
                chosen,
            )
            .on_press_with(move |keys| Message::ItemClick(win_id, pane_idx, at, keys));
            decorate_file_row(row, &row_ctx, at, entry)
        },
    )
    .spacing(2.0)
    .fit_columns(1, 1)
}

fn here_column_from_key(key: &StripKey, chrome: PaneChrome) -> View<Message> {
    let (win_id, pane_idx) = (key.win_id, key.pane_idx);
    let entries = Rc::clone(&key.entries);
    let cursor = key
        .cursor
        .as_ref()
        .and_then(|cursor| entries.iter().position(|entry| &entry.path == cursor));
    let out = key.location.as_path().and_then(|here| {
        let parent = here.parent()?;
        Some((Location::Path(parent.to_path_buf()), here.to_path_buf()))
    });
    let into = key.strip_next.as_ref().map(|column| column.dir.clone());
    let row_ctx = RowInteractionCtx {
        win_id,
        pane_idx,
        entries: Rc::clone(&entries),
        selection: Rc::clone(&key.selection),
        cut: Rc::clone(&key.cut),
        dragging: Rc::clone(&key.dragging),
        thumbnails: key.thumbnails.clone(),
    };
    let rows = here_column_rows(
        row_ctx,
        StripRowStyle {
            icon_size: key.list_zoom.clamp(16, 64) as f32,
            thumbnails: crate::prefs::thumbnails_for(&key.location),
            show_tags: crate::prefs::use_tags(),
            sel_mode: key.sel_mode,
            is_network_page: key.location == Location::Network,
        },
    )
    .on_band(move |band| Message::BandSelect(win_id, pane_idx, band.into()))
    .on_step(cursor, move |to, keys| {
        Message::Step(win_id, pane_idx, to, keys)
    })
    .on_key(move |keystroke| {
        here_column_key(win_id, pane_idx, out.as_ref(), into.as_ref(), keystroke)
    });
    let rows = if key.is_active && !key.search_open {
        rows.autofocus()
    } else {
        rows
    };
    let rows = match cursor {
        Some(at) => rows.scroll_into_view(at, at, key.stepped),
        None => rows,
    };
    strip_scroll(
        rows.key(pane_focus_key(win_id, pane_idx)),
        chrome,
        key.filter_clearance,
    )
    .on_secondary_press(move |x, y| Message::OpenBgMenu(win_id, pane_idx, (x, y)))
    .key((
        "strip-here",
        key.pane_id,
        key.listed_at.clone(),
        key.has_search_results,
    ))
}

/// What a press on a drive tells.
pub(crate) type DevicePress<M> = Rc<dyn Fn(&DiskDevice) -> M>;
/// What a middle-click on a drive tells when it can open in a tab.
pub(crate) type DeviceTab<M> = Rc<dyn Fn(&DiskDevice) -> Option<M>>;
/// What asking for a drive's menu tells, given whether the drive is hidden
/// and where it was asked for.
pub(crate) type DeviceMenu<M> = Rc<dyn Fn(&DiskDevice, bool, (f32, f32)) -> M>;

/// What a drop on a mounted drive tells.
pub(crate) type DeviceDrop<M> = Rc<dyn Fn(&DiskDevice, DropEvent) -> Option<M>>;

/// What the controls of a Computer page tell.
pub(crate) struct ComputerActions<M> {
    pub activate: DevicePress<M>,
    pub open_new_tab: Option<DeviceTab<M>>,
    pub eject: Option<DevicePress<M>>,
    pub menu: Option<DeviceMenu<M>>,
    /// Whether drives hidden from the page show, and what turns that over;
    /// without it they never do.
    pub show_hidden: Option<(bool, M)>,
    pub on_drop: Option<DeviceDrop<M>>,
    pub ask_drop: bool,
    pub connect_server: Option<M>,
    pub busy_devices: Rc<HashMap<String, DeviceOp>>,
}

impl<M> Clone for ComputerActions<M>
where
    M: Clone,
{
    fn clone(&self) -> Self {
        Self {
            activate: Rc::clone(&self.activate),
            open_new_tab: self.open_new_tab.clone(),
            eject: self.eject.clone(),
            menu: self.menu.clone(),
            show_hidden: self.show_hidden.clone(),
            on_drop: self.on_drop.clone(),
            ask_drop: self.ask_drop,
            connect_server: self.connect_server.clone(),
            busy_devices: Rc::clone(&self.busy_devices),
        }
    }
}

fn computer_identity_row<M: 'static>(
    info: &crate::disks::OsSummary,
    min_text_w: f32,
) -> meridian_toolkit::Row<M> {
    row![
        themed_icon([info.logo.clone()], 40.0).align(Align::Center, Align::Center),
        column![
            label(info.hostname.clone())
                .font(Font::TITLE)
                .ellipsize()
                .align(Align::Start, Align::Center),
            label(info.pretty_os.clone())
                .font(Font::SMALL)
                .opacity(DIM)
                .ellipsize()
                .align(Align::Start, Align::Center),
        ]
        .spacing(2.0)
        .min_size(min_text_w, 0.0)
        .expand_width(),
    ]
    .spacing(14.0)
}

fn computer_storage_meter<M: 'static>(used_frac: f32, text: String, wide: bool) -> View<M> {
    let bar = level_bar(used_frac, 1.0)
        .danger_at(0.9)
        .key("computer-storage-bar");
    let (bar, align) = if wide {
        (bar.min_width(140.0).max_width(220.0), Align::End)
    } else {
        (bar, Align::Start)
    };
    column![
        bar,
        label(text)
            .font(Font::SMALL)
            .opacity(DIM)
            .ellipsize()
            .align(align, Align::Center),
    ]
    .spacing(4.0)
    .align(align, Align::Center)
    .into()
}

fn computer_summary_card<M: Clone + 'static>(devices: &[DiskDevice]) -> View<M> {
    let info = crate::disks::os_summary();
    let (total_free, total_size) = total_local_storage(devices);
    let header: View<M> = if total_size > 0 {
        #[expect(clippy::cast_precision_loss, reason = "share of storage")]
        let used_frac = (total_size.saturating_sub(total_free)) as f32 / total_size.max(1) as f32;
        let text = tr!(
            "free-free-of-total",
            free = crate::prefs::size(total_free),
            total = crate::prefs::size(total_size)
        );
        let wide = row![
            computer_identity_row(&info, 120.0).expand_width(),
            computer_storage_meter(used_frac, text.clone(), true),
        ]
        .spacing(14.0)
        .margin(Insets::all(16.0));
        let compact = column![
            computer_identity_row(&info, 0.0),
            computer_storage_meter(used_frac, text, false),
        ]
        .spacing(10.0)
        .margin(Insets::all(16.0));
        first_fitting([View::from(wide), View::from(compact)]).expand_width()
    } else {
        computer_identity_row(&info, 0.0)
            .margin(Insets::all(16.0))
            .into()
    };
    overlay![header]
        .radius(14.0)
        .background(paint::CARD)
        .border(1.0, Paint::Foreground(meridian_style::LINE))
        .key("computer-summary")
        .into()
}

/// Minimum pane width where `lazy_grid` with `DEVICE_TILE` and page margins fits cleanly.
pub(crate) const COMPUTER_GRID_MIN_WIDTH: f32 = DEVICE_TILE.0 + 40.0;

fn computer_group_heading<M: Clone + 'static>(
    heading: String,
    connect_btn: Option<View<M>>,
    compact_pane: bool,
) -> View<M> {
    let title = label(heading)
        .font(Font::HEADING)
        .ellipsize()
        .align(Align::Start, Align::Center);
    let Some(btn) = connect_btn else {
        return title.into();
    };
    if compact_pane {
        column![title, btn.align(Align::Start, Align::Center)]
            .spacing(6.0)
            .into()
    } else {
        row![title.expand_width(), btn].spacing(8.0).into()
    }
}

fn computer_group_body<M: Clone + 'static>(
    tiles: Vec<(DiskDevice, bool, String)>,
    list_mode: bool,
    compact_pane: bool,
    actions: &ComputerActions<M>,
) -> View<M> {
    if list_mode || compact_pane {
        return column(
            tiles
                .iter()
                .map(|(dev, is_h, key)| device_tile(actions, dev, *is_h, list_mode, true, key)),
        )
        .spacing(if list_mode { 6.0 } else { 12.0 })
        .into();
    }
    let count = tiles.len();
    let actions = actions.clone();
    lazy_grid(1, count, DEVICE_TILE, move |at| {
        let (dev, is_h, key) = &tiles[at];
        device_tile(&actions, dev, *is_h, false, false, key)
    })
    .spacing(12.0)
    .fit_columns(1, 4)
    .keep_cell_width()
    .into()
}

fn computer_group_section<M: Clone + 'static>(
    group: &DeviceGroup,
    heading: String,
    devices: &[DiskDevice],
    hidden: &[String],
    list_mode: bool,
    compact_pane: bool,
    actions: &ComputerActions<M>,
) -> Option<View<M>> {
    let show_hidden = actions
        .show_hidden
        .as_ref()
        .is_some_and(|(shown, _)| *shown);
    let is_hidden = |id: &str| hidden.iter().any(|h| h == id);
    let group_devs: Vec<&DiskDevice> = devices
        .iter()
        .filter(|d| d.group == *group && (!is_hidden(&d.id) || show_hidden))
        .collect();
    let connect_btn = (*group == DeviceGroup::Network)
        .then(|| actions.connect_server.clone())
        .flatten()
        .map(|msg| {
            button(tr!("connect-to-server-ellipsis"))
                .flat()
                .on_press(msg)
                .key("computer-connect-to-server")
                .into()
        });
    if group_devs.is_empty() && connect_btn.is_none() {
        return None;
    }
    let heading_view = computer_group_heading(heading, connect_btn, compact_pane);
    if group_devs.is_empty() {
        return Some(column![heading_view].spacing(10.0).into());
    }
    let mut seen_keys = HashMap::new();
    let tiles: Vec<(DiskDevice, bool, String)> = group_devs
        .into_iter()
        .map(|dev| {
            let key = crate::disks::unique_device_key(&dev.id, &mut seen_keys);
            (dev.clone(), is_hidden(&dev.id), key)
        })
        .collect();
    let body = computer_group_body(tiles, list_mode, compact_pane, actions);
    Some(column![heading_view, body].spacing(10.0).into())
}

fn computer_hidden_toggle<M: Clone + 'static>(
    actions: &ComputerActions<M>,
    hidden_count: usize,
) -> Option<View<M>> {
    let (show_hidden, toggle) = actions.show_hidden.clone()?;
    if hidden_count == 0 {
        return None;
    }
    let toggle_lbl = if show_hidden {
        tr!("hide-hidden-drives")
    } else {
        tr!("show-count-hidden-drive", count = hidden_count as u32)
    };
    Some(
        button(toggle_lbl)
            .flat()
            .on_press(toggle)
            .align(Align::Start, Align::Center)
            .into(),
    )
}

/// The drives of the computer by kind, as cards or a list.
pub(crate) fn computer_page<M: Clone + 'static>(
    devices: &[DiskDevice],
    list_mode: bool,
    pane_width: Option<f32>,
    chrome: PaneChrome,
    actions: &ComputerActions<M>,
) -> View<M> {
    let hidden = crate::prefs::hidden_on_computer();
    let compact_pane = pane_width.is_some_and(|w| w < COMPUTER_GRID_MIN_WIDTH);
    let page_margin = if compact_pane { 14.0 } else { 20.0 };
    let mut sections_views: Vec<View<M>> = Vec::new();
    if crate::prefs::with_views(|v| v.show_computer_summary) {
        sections_views.push(computer_summary_card(devices));
    }
    let use_network = crate::prefs::use_network();
    for (group, heading) in [
        (DeviceGroup::Local, tr!("this-computer")),
        (DeviceGroup::Removable, tr!("removable-drives")),
        (DeviceGroup::Network, tr!("network")),
    ] {
        if group == DeviceGroup::Network && !use_network {
            continue;
        }
        if let Some(section) = computer_group_section(
            &group,
            heading,
            devices,
            &hidden,
            list_mode,
            compact_pane,
            actions,
        ) {
            sections_views.push(section);
        }
    }
    if let Some(toggle) = computer_hidden_toggle(actions, hidden.len()) {
        sections_views.push(toggle);
    }
    if sections_views.is_empty() {
        return overlay![
            empty_state("drive-harddisk-symbolic", tr!("no-drives-found")).margin(Insets {
                top: chrome.top,
                bottom: chrome.bottom,
                ..Insets::default()
            })
        ]
        .expand()
        .into();
    }
    scroll(
        Axis::Down,
        column(sections_views)
            .spacing(20.0)
            .margin(Insets::all(page_margin)),
    )
    .scroll_insets(chrome.top, chrome.bottom)
    .expand()
    .into()
}

/// How large a drive's tile is on the Computer page's grid, whatever its
/// name: up to four in a row, and a lone one in a row as wide as the page.
const DEVICE_TILE: (f32, f32) = (304.0, 76.0);

fn device_usage(dev: &DiskDevice, busy_op: Option<DeviceOp>) -> Option<(Option<f32>, String)> {
    if let Some(status) = busy_op.and_then(DeviceOp::status_label) {
        Some((None, status))
    } else if let (true, Some(frac), Some(free), Some(total)) = (
        dev.is_mounted,
        dev.used_fraction(),
        dev.free_bytes,
        dev.total_bytes,
    ) {
        let subtitle = tr!(
            "free-free-of-total",
            free = crate::prefs::size(free),
            total = crate::prefs::size(total)
        );
        Some((Some(frac), subtitle))
    } else if dev.is_encrypted && !dev.is_mounted {
        Some((None, tr!("locked-click-to-unlock")))
    } else if dev.is_saved_server && !dev.is_mounted {
        Some((None, tr!("not-connected")))
    } else if !dev.is_mounted {
        Some((None, tr!("not-mounted-click-to-mount")))
    } else {
        dev.subtitle.as_ref().map(|sub| (None, sub.clone()))
    }
}

fn device_tile<M: Clone + 'static>(
    actions: &ComputerActions<M>,
    dev: &DiskDevice,
    is_hidden: bool,
    list_mode: bool,
    fill_width: bool,
    tile_key: &str,
) -> View<M> {
    let icon_name = if dev.is_encrypted && !dev.is_mounted {
        "changes-prevent-symbolic"
    } else {
        &dev.icon_name
    };
    let busy_op = dev.busy_op(&actions.busy_devices);
    let usage = device_usage(dev, busy_op);

    let spinning = busy_op.is_some_and(DeviceOp::shows_spinner);
    let eject_label = if dev.group == DeviceGroup::Network {
        tr!("disconnect")
    } else {
        tr!("eject")
    };
    let trailing: Option<View<M>> = if spinning {
        Some(
            spinner()
                .min_size(16.0, 16.0)
                .align(Align::Center, Align::Center)
                .key(("computer-spinner", tile_key.to_owned())),
        )
    } else {
        (actions.eject.as_ref())
            .filter(|_| dev.is_mounted && dev.can_eject)
            .map(|eject| {
                icon_button("media-eject-symbolic", eject_label.clone())
                    .flat()
                    .small()
                    .on_press(eject(dev))
                    .into()
            })
    };

    let bar = usage
        .as_ref()
        .and_then(|(frac, _)| frac.map(|frac| level_bar(frac, 1.0).danger_at(0.9)));
    let sub = usage
        .as_ref()
        .map(|(_, s)| label(s.clone()).font(Font::SMALL).opacity(DIM).ellipsize());

    let content = row![
        themed_icon(
            [icon_name.to_owned(), "drive-harddisk".to_owned()],
            if list_mode { 28.0 } else { 36.0 }
        )
        .align(Align::Center, Align::Center),
        column![
            row![
                label(dev.name.clone())
                    .font(Font::HEADING)
                    .ellipsize()
                    .align(Align::Start, Align::Center),
                ..dev.protocol_tag.as_deref().map(protocol_sticker),
            ]
            .spacing(6.0)
            .align(Align::Start, Align::Center),
            ..bar,
            ..sub.map(|sub| sub.align(Align::Start, Align::Center)),
        ]
        .spacing(4.0)
        .expand_width(),
        ..trailing,
    ]
    .spacing(12.0)
    .margin(Insets::all(if list_mode { 10.0 } else { 14.0 }));

    let mut card = overlay![content]
        .radius(12.0)
        .background(paint::CARD)
        .border(1.0, Paint::Foreground(meridian_style::LINE))
        .hover_background(paint::LIST_ROW_HOVER)
        .pressed_background(paint::LIST_ROW_PRESSED)
        .tooltip(dev.tooltip())
        .accessible_name(dev.name.clone())
        .on_press((actions.activate)(dev));
    if let Some(msg) = actions.open_new_tab.as_ref().and_then(|f| f(dev)) {
        card = card.on_middle_press(msg);
    }
    if let Some(menu) = actions.menu.clone() {
        let dev = dev.clone();
        card = card.on_secondary_press(move |x, y| menu(&dev, is_hidden, (x, y)));
    }
    if dev.is_mounted
        && let Some(on_drop) = actions.on_drop.clone()
    {
        if actions.ask_drop {
            card = card.drop_action(DropAction::Ask);
        }
        let opens = (actions.activate)(dev);
        let dev_drop = dev.clone();
        card = drop_highlight(
            card.spring_loaded(move |carried| (*carried == DragData::Files).then(|| opens.clone()))
                .on_drop(move |ev| on_drop(&dev_drop, ev)),
        );
    }

    if fill_width {
        card = card.expand_width();
    }
    if is_hidden || !dev.is_mounted {
        card = card.opacity(DISABLED);
    }
    card.key(("disk", tile_key.to_owned())).into()
}

/// Combined `(free, total)` bytes across mounted local filesystems, deduplicated by backing device.
fn total_local_storage(devices: &[DiskDevice]) -> (u64, u64) {
    let mut seen: HashSet<(&str, u64)> = HashSet::new();
    let mut free = 0u64;
    let mut total = 0u64;
    for dev in devices {
        if dev.group != DeviceGroup::Local || !dev.is_mounted {
            continue;
        }
        let key = dev.device_path.as_deref().unwrap_or(&dev.id);
        if let (Some(f), Some(t)) = (dev.free_bytes, dev.total_bytes)
            && seen.insert((key, t))
        {
            free = free.saturating_add(f);
            total = total.saturating_add(t);
        }
    }
    (free, total)
}

pub(crate) fn file_drag_phase_lazy(
    win_id: WindowId,
    phase: meridian_toolkit::DragPhase,
    origin: (f32, f32),
    uris: impl FnOnce() -> Rc<[String]>,
) -> Message {
    match phase {
        meridian_toolkit::DragPhase::Began => Message::DragBegan(win_id, origin, uris()),
        meridian_toolkit::DragPhase::Ended => Message::DragEnded(win_id, false),
        meridian_toolkit::DragPhase::Refused => Message::DragEnded(win_id, true),
        meridian_toolkit::DragPhase::Moved => Message::Noop,
    }
}

/// Maps drag lifecycle phases on file items to messages that dismiss menus,
/// track dragged source URIs for dimming, and clear them when the drag finishes.
pub(crate) fn file_drag_event_lazy(
    win_id: WindowId,
    drag: &meridian_toolkit::Drag,
    uris: impl FnOnce() -> Rc<[String]>,
) -> Message {
    file_drag_phase_lazy(
        win_id,
        drag.phase,
        (drag.x - drag.dx, drag.y - drag.dy),
        uris,
    )
}

pub(crate) fn drop_highlight<V: WidgetLook>(view: V) -> V {
    view.drop_background(paint::ACCENT_SOFT)
        .drop_border(2.0, paint::ACCENT)
}

/// Has `view` take files dropped on it into `dest`, asking what becomes of
/// them where the preferences say to, and tell `opens` once a drag of files
/// rests on it.
pub(crate) fn takes_files<V: WidgetInput<Message = Message>>(
    view: V,
    win_id: WindowId,
    dest: Location,
    opens: Option<Message>,
) -> V {
    let view = if crate::prefs::ask_on_drop() {
        view.drop_action(DropAction::Ask)
    } else {
        view
    };
    let view = match opens {
        Some(opens) => {
            view.spring_loaded(move |carried| (*carried == DragData::Files).then(|| opens.clone()))
        }
        None => view,
    };
    view.on_drop(move |ev| dropped_files(win_id, &dest, ev))
}

/// What files carried over a view taking them into `dest` make of it.
pub(crate) fn dropped_files(win_id: WindowId, dest: &Location, ev: DropEvent) -> Option<Message> {
    // A view takes a drag only while it answers its moves over it.
    match ev.phase {
        DropPhase::Over if ev.carried == DragData::Files => Some(Message::Noop),
        DropPhase::Dropped(DropData::Files(uris)) => Some(Message::DropFiles(Box::new(Dropped {
            win: win_id,
            dest: dest.clone(),
            uris,
            action: ev.action,
            at: (ev.x, ev.y),
        }))),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn test_device(
        id: &str,
        group: DeviceGroup,
        device_path: Option<&str>,
        mounted: bool,
        free: Option<u64>,
        total: Option<u64>,
    ) -> DiskDevice {
        DiskDevice {
            id: id.to_owned(),
            object_path: None,
            drive_path: None,
            encrypted_path: None,
            name: id.to_owned(),
            mount_point: mounted.then(|| PathBuf::from(format!("/{id}"))),
            device_path: device_path.map(str::to_owned),
            fs_type: String::new(),
            icon_name: "drive-harddisk-symbolic".to_owned(),
            group,
            is_system: false,
            is_mounted: mounted,
            is_encrypted: false,
            can_eject: false,
            ejectable: false,
            can_power_off: false,
            has_active_siblings: false,
            protocol_tag: None,
            free_bytes: free,
            total_bytes: total,
            vfs_mount_id: None,
            remote_uri: None,
            is_saved_server: false,
            subtitle: None,
        }
    }

    #[test]
    fn total_local_storage_deduplicates_backing_device_and_skips_removable() {
        let devices = vec![
            test_device(
                "root",
                DeviceGroup::Local,
                Some("/dev/nvme0n1p2"),
                true,
                Some(100),
                Some(500),
            ),
            test_device(
                "home",
                DeviceGroup::Local,
                Some("/dev/nvme0n1p2"),
                true,
                Some(100),
                Some(500),
            ),
            test_device(
                "data",
                DeviceGroup::Local,
                Some("/dev/nvme0n1p3"),
                true,
                Some(200),
                Some(1000),
            ),
            test_device("anon-a", DeviceGroup::Local, None, true, Some(10), Some(50)),
            test_device("anon-b", DeviceGroup::Local, None, true, Some(20), Some(50)),
            test_device(
                "usb",
                DeviceGroup::Removable,
                Some("/dev/sda1"),
                true,
                Some(999),
                Some(999),
            ),
            test_device(
                "unmounted",
                DeviceGroup::Local,
                Some("/dev/nvme0n1p4"),
                false,
                Some(50),
                Some(50),
            ),
        ];
        assert_eq!(total_local_storage(&devices), (330, 1600));
    }

    #[test]
    fn item_opacity_prioritizes_cut_then_dragging_then_hidden() {
        let uri = "file:///tmp/demo.txt";
        let empty_set = HashSet::new();
        let with_uri = HashSet::from([uri.to_owned()]);

        assert_eq!(item_opacity(&empty_set, &empty_set, uri, false), None);
        assert_eq!(
            item_opacity(&empty_set, &empty_set, uri, true),
            Some(HIDDEN)
        );
        assert_eq!(
            item_opacity(&empty_set, &with_uri, uri, true),
            Some(DRAGGING)
        );
        assert_eq!(item_opacity(&with_uri, &with_uri, uri, true), Some(CUT));

        let mut hidden = FileEntry {
            path: PathBuf::from("/tmp/demo.txt"),
            is_hidden: true,
            ..FileEntry::default()
        };
        assert_eq!(entry_opacity(&empty_set, &empty_set, &hidden), Some(HIDDEN));
        hidden.is_hidden = false;
        assert_eq!(entry_opacity(&empty_set, &empty_set, &hidden), None);
        assert_eq!(
            entry_opacity(&empty_set, &with_uri, &hidden),
            Some(DRAGGING)
        );
    }

    #[test]
    fn file_drag_phase_maps_drag_phases_to_begin_end_and_refused() {
        let uris: Rc<[String]> = Rc::from(["file:///tmp/a.txt".to_owned()]);
        let origin = (110.0, 75.0);
        let mut built = 0_usize;
        assert!(matches!(
            file_drag_phase_lazy(WindowId(1), meridian_toolkit::DragPhase::Began, origin, || {
                built += 1;
                Rc::clone(&uris)
            }),
            Message::DragBegan(WindowId(1), (110.0, 75.0), carried) if *carried == *uris
        ));
        assert_eq!(built, 1);
        assert!(matches!(
            file_drag_phase_lazy(
                WindowId(1),
                meridian_toolkit::DragPhase::Moved,
                origin,
                || {
                    built += 1;
                    Rc::clone(&uris)
                }
            ),
            Message::Noop
        ));
        assert!(matches!(
            file_drag_phase_lazy(
                WindowId(1),
                meridian_toolkit::DragPhase::Ended,
                origin,
                || {
                    built += 1;
                    Rc::clone(&uris)
                }
            ),
            Message::DragEnded(WindowId(1), false)
        ));
        assert!(matches!(
            file_drag_phase_lazy(
                WindowId(1),
                meridian_toolkit::DragPhase::Refused,
                origin,
                || {
                    built += 1;
                    Rc::clone(&uris)
                }
            ),
            Message::DragEnded(WindowId(1), true)
        ));
        assert_eq!(built, 1, "non-Began phases must not build drag URIs");
    }

    #[test]
    fn ctrl_a_shares_selection_and_defers_drag_uris_until_drag() {
        let entries: Rc<Vec<FileEntry>> = Rc::new(
            (0..1_000)
                .map(|i| FileEntry {
                    path: PathBuf::from(format!("/tmp/bulk/file_{i:04}.txt")),
                    name: format!("file_{i:04}.txt"),
                    display_name: format!("file_{i:04}.txt"),
                    size: 128,
                    mime_type: "text/plain".to_owned(),
                    icon_name: "text-x-generic".to_owned(),
                    ..FileEntry::default()
                })
                .collect(),
        );
        let mut selection = Selection::default();
        selection.all(entries.len());
        let selection = Rc::new(selection);

        let tiles = GridTiles {
            win_id: WindowId(1),
            pane_idx: 0,
            entries: Rc::clone(&entries),
            selection: Rc::clone(&selection),
            sel_mode: false,
            show_tags: false,
            zoom: 96.0,
            captions: Rc::from([]),
            cell: grid_cell(96.0, 0.0),
            cut: Rc::new(HashSet::new()),
            dragging: Rc::new(HashSet::new()),
            on_wallpaper: false,
            wallpaper_light: false,
            clock_24h: true,
            alone: None,
            thumbnails: false,
            thumbnail_store: crate::thumbnails::ThumbnailStore::default(),
            is_network_page: false,
        };

        // Building 40 visible tiles under Ctrl+A keeps a single shared Selection allocation
        // and builds the 1,000-element URI list lazily on demand.
        let built_tiles: Vec<View<Message>> = (0..40).map(|idx| tiles.tile(idx)).collect();
        assert_eq!(built_tiles.len(), 40);
        assert_eq!(
            drag_uris_for(&entries, &selection, 0).len(),
            1_000,
            "lazy drag provider must yield all selected URIs when a chosen item drags"
        );

        let mut single = Selection::default();
        single.press(5, meridian_toolkit::Modifiers::default());
        assert_eq!(
            drag_uris_for(&entries, &single, 0),
            vec!["file:///tmp/bulk/file_0000.txt".to_owned()],
            "dragging an unselected item must carry only that item's URI"
        );

        let pill_a = SelPillKey {
            entries: Rc::clone(&entries),
            selection: Rc::clone(&selection),
            density: meridian_toolkit::Density::Default,
        };
        let pill_b = SelPillKey {
            entries: Rc::clone(&entries),
            selection: Rc::clone(&selection),
            density: meridian_toolkit::Density::Default,
        };
        assert!(pill_a == pill_b, "SelPillKey must compare by Rc::ptr_eq");
    }

    struct LayoutProbe<F> {
        build: F,
        sizes: [Option<(f32, f32)>; 2],
    }

    impl<F> meridian_toolkit::surface::Component for LayoutProbe<F>
    where
        F: Fn() -> View<Message>,
    {
        type Message = Message;

        fn update(&mut self, message: Self::Message) {
            if let Message::WindowChanged {
                win, width, height, ..
            } = message
            {
                self.sizes[win.0 as usize] = Some((width, height));
            }
        }

        fn view(
            &self,
            _: &meridian_toolkit::Context,
        ) -> Vec<meridian_toolkit::surface::Surface<Self::Message>> {
            vec![meridian_toolkit::surface::window(
                "layout-probe",
                meridian_toolkit::surface::WindowOptions::new(),
                (self.build)(),
            )]
        }
    }

    fn size_msg(slot: u64, width: f32, height: f32) -> Message {
        Message::WindowChanged {
            win: WindowId(slot),
            width,
            height,
            maximized: false,
            active: false,
        }
    }

    fn probe_sizes(
        width: f32,
        height: f32,
        build: impl Fn() -> View<Message> + 'static,
    ) -> [Option<(f32, f32)>; 2] {
        let driver = meridian_toolkit::testing::Driver::with_size(width, height, |_| LayoutProbe {
            build,
            sizes: [None, None],
        });
        driver.with(|p| p.sizes)
    }

    fn two_tab_window() -> WindowState {
        use crate::ui::state::{TabState, WindowKind};
        WindowState {
            id: WindowId(1),
            kind: WindowKind::Window,
            details_visible: false,
            window_size: Some((700.0, 200.0)),
            narrow: false,
            tabs: vec![
                TabState::new(Location::Path(PathBuf::from("/tmp"))),
                TabState::new(Location::Path(PathBuf::from("/usr"))),
            ],
            active_tab: 0,
            closed_tabs: Vec::new(),
            sidebar_show_hidden: false,
            context_menu: None,
            dialog: None,
            details_path: None,
            details_facts: None,
            toast: None,
            edit_left_out: false,
            maximized: false,
            last_size: None,
        }
    }

    #[test]
    fn tabs_strip_leaves_vertical_clearance_above_pane_content() {
        let win = two_tab_window();
        let sizes = probe_sizes(700.0, 200.0, move || {
            let strip = crate::ui::toolbar::tabs_strip(&win, false, None)
                .expect("two tabs render a tab strip")
                .on_sized(|w, h| size_msg(0, w, h));
            let body = empty().expand().on_sized(|w, h| size_msg(1, w, h));
            meridian_toolkit::column![strip, body].expand().into()
        });
        let (strip_w, strip_h) = sizes[0].expect("tab strip measured");
        let (_, body_h) = sizes[1].expect("body measured");
        let vertical_gap = 200.0 - strip_h - body_h;
        assert!(
            vertical_gap >= 8.0,
            "tab strip must leave >= 8 px below it (got {vertical_gap} px; strip_h={strip_h}, body_h={body_h})"
        );
        assert!(
            (700.0 - strip_w - 8.0).abs() < 0.5,
            "tab strip horizontal margin must reserve 8 px total (got strip_w={strip_w})"
        );
    }

    #[test]
    fn search_filters_wrap_instead_of_clipping_at_narrow_width() {
        let build_pane = || {
            let mut pane = PaneState::new(Location::Path(PathBuf::from("/tmp")));
            pane.search_open = true;
            pane
        };
        let wide = probe_sizes(600.0, 200.0, move || {
            let pane = build_pane();
            let filters = build_search_filters(WindowId(1), 0, &pane, 0.0)
                .expect("path folder renders search filters")
                .on_sized(|w, h| size_msg(0, w, h));
            meridian_toolkit::column![filters, empty().expand()]
                .expand()
                .into()
        });
        let narrow = probe_sizes(220.0, 200.0, move || {
            let pane = build_pane();
            let filters = build_search_filters(WindowId(1), 0, &pane, 0.0)
                .expect("path folder renders search filters")
                .on_sized(|w, h| size_msg(0, w, h));
            meridian_toolkit::column![filters, empty().expand()]
                .expand()
                .into()
        });
        let (_, wide_h) = wide[0].expect("wide filter strip measured");
        let (_, narrow_h) = narrow[0].expect("narrow filter strip measured");
        assert!(
            narrow_h > wide_h + 20.0,
            "narrow filter strip must wrap onto another row instead of clipping (wide_h={wide_h}, narrow_h={narrow_h})"
        );

        let overlay_narrow = probe_sizes(220.0, 200.0, move || {
            let pane = build_pane();
            let filters = build_search_filters(WindowId(1), 0, &pane, 0.0)
                .expect("path folder renders search filters")
                .on_sized(|w, h| size_msg(0, w, h));
            overlay![empty().expand(), filters].expand().into()
        });
        let (_, overlay_narrow_h) =
            overlay_narrow[0].expect("narrow overlay filter strip measured");
        assert!(
            overlay_narrow_h > wide_h + 20.0,
            "narrow floating filter strip must wrap inside overlay (wide_h={wide_h}, overlay_narrow_h={overlay_narrow_h})"
        );
    }

    fn test_file_entry(name: &str) -> FileEntry {
        FileEntry {
            path: PathBuf::from(format!("/tmp/{name}")),
            name: name.to_owned(),
            display_name: name.to_owned(),
            size: 1024,
            mime_type: "application/octet-stream".to_owned(),
            icon_name: "text-x-generic".to_owned(),
            ..FileEntry::default()
        }
    }

    fn test_grid_tiles(
        entries: Vec<FileEntry>,
        zoom: f32,
        selection: Selection,
        alone: Option<usize>,
        on_wallpaper: bool,
    ) -> GridTiles {
        let cell = grid_cell(zoom, 0.0);
        GridTiles {
            win_id: WindowId(1),
            pane_idx: 0,
            entries: Rc::new(entries),
            selection: Rc::new(selection),
            sel_mode: false,
            show_tags: false,
            zoom,
            captions: Rc::from([]),
            cell,
            cut: Rc::new(HashSet::new()),
            dragging: Rc::new(HashSet::new()),
            on_wallpaper,
            wallpaper_light: false,
            clock_24h: true,
            alone,
            thumbnails: false,
            thumbnail_store: crate::thumbnails::ThumbnailStore::default(),
            is_network_page: false,
        }
    }

    struct InteractionProbe<F> {
        build: F,
        messages: Vec<Message>,
    }

    impl<F> meridian_toolkit::surface::Component for InteractionProbe<F>
    where
        F: Fn() -> View<Message>,
    {
        type Message = Message;

        fn update(&mut self, message: Self::Message) {
            self.messages.push(message);
        }

        fn view(
            &self,
            _: &meridian_toolkit::Context,
        ) -> Vec<meridian_toolkit::surface::Surface<Self::Message>> {
            vec![meridian_toolkit::surface::window(
                "interaction-probe",
                meridian_toolkit::surface::WindowOptions::new(),
                (self.build)(),
            )]
        }
    }

    #[test]
    fn grid_tile_shrink_wraps_short_name_and_keeps_touch_target_at_min_zoom() {
        for zoom in [48.0_f32, 96.0_f32] {
            let (cell_w, cell_h) = grid_cell(zoom, 0.0);
            let sizes = probe_sizes(cell_w, cell_h, move || {
                let tiles = test_grid_tiles(
                    vec![test_file_entry("big.bin")],
                    zoom,
                    Selection::default(),
                    None,
                    false,
                );
                lazy_grid(1, 1, (cell_w, cell_h), move |idx| {
                    tiles.tile(idx).on_sized(|w, h| size_msg(0, w, h))
                })
                .into()
            });
            let (tile_w, tile_h) = sizes[0].expect("grid tile measured");
            assert!(
                tile_w < cell_w,
                "zoom {zoom}: short-name tile width ({tile_w}) must shrink inside cell_w ({cell_w})"
            );
            assert!(
                tile_h < cell_h,
                "zoom {zoom}: 1-line tile height ({tile_h}) must shrink inside cell_h ({cell_h})"
            );
            assert!(
                tile_w >= 48.0 && tile_h >= 48.0,
                "zoom {zoom}: touch target ({tile_w}x{tile_h}) must stay >= 48x48"
            );
        }
    }

    #[test]
    fn grid_empty_canvas_inside_cell_passes_clicks_and_band_drag_to_background() {
        let zoom = 96.0_f32;
        let (cell_w, cell_h) = grid_cell(zoom, 0.0);
        let mut driver =
            meridian_toolkit::testing::Driver::with_size(cell_w, cell_h, |_| InteractionProbe {
                build: move || {
                    let tiles = test_grid_tiles(
                        vec![test_file_entry("big.bin")],
                        zoom,
                        Selection::default(),
                        None,
                        false,
                    );
                    scroll(
                        Axis::Down,
                        lazy_grid(1, 1, (cell_w, cell_h), move |idx| tiles.tile(idx))
                            .on_band(|band| Message::BandSelect(WindowId(1), 0, band.into())),
                    )
                    .expand()
                    .into()
                },
                messages: Vec::new(),
            });

        // Clicking the side flank or the empty space below a 1-line filename must not hit the item.
        driver.click_at(2.0, 24.0);
        driver.click_at(cell_w / 2.0, cell_h - 4.0);
        let flank_or_bottom_hits = driver.with(|p| {
            p.messages
                .iter()
                .any(|m| matches!(m, Message::ItemClick(..)))
        });
        assert!(
            !flank_or_bottom_hits,
            "clicks on open canvas beside or below a 1-line tile must not hit ItemClick"
        );

        // Clicking the icon center hits the item.
        driver.click_at(cell_w / 2.0, 48.0);
        assert!(
            driver.with(|p| {
                p.messages
                    .iter()
                    .any(|m| matches!(m, Message::ItemClick(_, _, 0, _)))
            }),
            "click on the icon must hit ItemClick(0)"
        );

        // Starting a rubber-band drag in the empty space below the 1-line tile selects cell 0.
        driver.drag_pointer((cell_w / 2.0, cell_h - 4.0), (cell_w / 2.0, 24.0));
        assert!(
            driver.with(|p| {
                p.messages.iter().any(
                    |m| matches!(m, Message::BandSelect(_, _, band) if band.cells.contains(&0)),
                )
            }),
            "band drag started in empty space below a 1-line tile must select the cell"
        );
    }

    #[test]
    fn single_selected_alone_tile_shrink_wraps_short_name_and_overflows_long_name() {
        let zoom = 96.0_f32;
        let (cell_w, cell_h) = grid_cell(zoom, 0.0);

        let mut short_sel = Selection::default();
        short_sel.press(0, Modifiers::default());
        let short_sizes = probe_sizes(cell_w, cell_h, move || {
            let tiles = test_grid_tiles(
                vec![test_file_entry("big.bin")],
                zoom,
                short_sel.clone(),
                Some(0),
                false,
            );
            lazy_grid(1, 1, (cell_w, cell_h), move |idx| {
                tiles.tile(idx).on_sized(|w, h| size_msg(0, w, h))
            })
            .into()
        });
        let (short_w, short_h) = short_sizes[0].expect("short alone tile measured");
        assert!(
            short_w < cell_w && short_h < cell_h,
            "short alone tile ({short_w}x{short_h}) must wrap only the compact tile inside ({cell_w}x{cell_h})"
        );

        let long_name = "very_long_archive_filename_that_wraps_across_multiple_lines_when_expanded_in_grid.tar.gz";
        let mut long_sel = Selection::default();
        long_sel.press(0, Modifiers::default());
        let mut driver = meridian_toolkit::testing::Driver::with_size(cell_w, cell_h * 2.0, |_| {
            InteractionProbe {
                build: move || {
                    let tiles = test_grid_tiles(
                        vec![test_file_entry(long_name)],
                        zoom,
                        long_sel.clone(),
                        Some(0),
                        false,
                    );
                    lazy_grid(1, 1, (cell_w, cell_h), move |idx| tiles.tile(idx))
                        .raise(Some(0))
                        .into()
                },
                messages: Vec::new(),
            }
        });
        driver.click_at(cell_w / 2.0, cell_h + 6.0);
        assert!(
            driver.with(|p| {
                p.messages
                    .iter()
                    .any(|m| matches!(m, Message::ItemClick(_, _, 0, _)))
            }),
            "expanded alone filename must remain clickable past cell_h"
        );
    }

    #[test]
    fn tagged_and_emblemed_tiles_fit_within_grid_cell_width_across_zooms() {
        let mut entry = test_file_entry("doc");
        entry.is_locked = true;
        entry.is_symlink = true;
        entry.tags = vec!["Red".to_owned(), "Blue".to_owned()];

        for zoom in [48.0_f32, 64.0, 96.0, 168.0, 256.0] {
            let (cell_w, cell_h) = grid_cell(zoom, 0.0);
            let entry = entry.clone();
            let sizes = probe_sizes(cell_w + 64.0, cell_h, move || {
                let mut tiles =
                    test_grid_tiles(vec![entry.clone()], zoom, Selection::default(), None, false);
                tiles.show_tags = true;
                overlay![tiles.tile(0).on_sized(|w, h| size_msg(0, w, h))]
                    .align(Align::Start, Align::Start)
                    .into()
            });
            let (tile_w, _) = sizes[0].expect("tagged and emblemed tile measured");
            assert!(
                tile_w <= cell_w + 0.01,
                "zoom {zoom}: tagged+emblemed tile width ({tile_w}) must fit inside cell_w ({cell_w})"
            );
        }
    }

    pub(crate) use self::style_probes::{StyleMsg, StyleProbe, assert_squircle_radius};

    pub(crate) mod style_probes {
        use super::{Message, View, Widget};

        #[derive(Clone)]
        pub(crate) enum StyleMsg {
            SetChoices(meridian_style::Choices),
            Noop,
        }

        pub(crate) struct StyleProbe<F> {
            pub(crate) choices: meridian_style::Choices,
            pub(crate) build: F,
        }

        impl<F: Fn() -> View<Message>> StyleProbe<F> {
            pub(crate) fn new(choices: meridian_style::Choices, build: F) -> Self {
                Self { choices, build }
            }
        }

        impl<F> meridian_toolkit::surface::Component for StyleProbe<F>
        where
            F: Fn() -> View<Message>,
        {
            type Message = StyleMsg;

            fn choices(&self, session: meridian_style::Choices) -> meridian_style::Choices {
                meridian_style::Choices {
                    density: self.choices.density,
                    corner_scale: self.choices.corner_scale,
                    simple_corners: self.choices.simple_corners,
                    glass: self.choices.glass,
                    ..session
                }
            }

            fn update(&mut self, message: Self::Message) {
                if let StyleMsg::SetChoices(choices) = message {
                    self.choices = choices;
                }
            }

            fn view(
                &self,
                _: &meridian_toolkit::Context,
            ) -> Vec<meridian_toolkit::surface::Surface<Self::Message>> {
                vec![meridian_toolkit::surface::window(
                    "style-probe",
                    meridian_toolkit::surface::WindowOptions::new(),
                    (self.build)().map(|_| StyleMsg::Noop),
                )]
            }
        }

        pub(crate) fn assert_squircle_radius(
            name: &str,
            corner_scale: f32,
            rect: &meridian_canvas::Rectangle,
        ) -> f32 {
            let half = rect.rect.width.min(rect.rect.height) / 2.0;
            let r = rect.radii[0];
            assert!(
                r > 0.0 && r < half - 0.01,
                "{name} at corner_scale={corner_scale}: radius {r} must stay below half={half} (rect={:?})",
                rect.rect
            );
            r
        }
    }

    fn approx_color(a: [f32; 4], b: [f32; 4]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3)
    }

    fn two_tile_grid_driver(
        alpha: FileEntry,
        beta: FileEntry,
        choices: meridian_style::Choices,
    ) -> meridian_toolkit::testing::Driver<StyleProbe<impl Fn() -> View<Message>>> {
        let zoom = 64.0_f32;
        let (cell_w, cell_h) = grid_cell(zoom, 0.0);
        let entries = vec![alpha, beta];
        let mut selection = Selection::default();
        selection.press(0, Modifiers::default());
        meridian_toolkit::testing::Driver::with_size(cell_w * 2.0 + 32.0, cell_h + 32.0, |_| {
            StyleProbe {
                choices,
                build: move || {
                    let tiles =
                        test_grid_tiles(entries.clone(), zoom, selection.clone(), None, false);
                    row![tiles.tile(0), tiles.tile(1)]
                        .spacing(12.0)
                        .margin(Insets::all(8.0))
                        .into()
                },
            }
        })
    }

    #[test]
    fn grid_tile_hover_distinguishes_selected_from_unselected_and_matches_washed_item() {
        let alpha = test_file_entry("alpha.txt");
        let beta = test_file_entry("beta.txt");
        let (alpha_path, beta_path) = (alpha.path.clone(), beta.path.clone());
        let choices = meridian_style::Choices::default();
        let style = meridian_style::Style::new(choices);
        let mut driver = two_tile_grid_driver(alpha, beta, choices);

        let selected_rest = driver
            .drawn_background_of_key(&alpha_path)
            .expect("selected grid tile has background fill");
        assert!(approx_color(selected_rest.color, style.accent.soft));
        assert!(driver.drawn_background_of_key(&beta_path).is_none());

        let selected_x = selected_rest.rect.x + selected_rest.rect.width / 2.0;
        let selected_y = selected_rest.rect.y + selected_rest.rect.height / 2.0;
        let unselected_x = selected_rest.rect.x + selected_rest.rect.width + 52.0;

        driver.pointer_move(unselected_x, selected_y);
        let unsel_hover = driver
            .drawn_background_of_key(&beta_path)
            .expect("hovered unselected grid tile has background fill");
        assert!(approx_color(
            unsel_hover.color,
            meridian_style::alpha(style.accent.soft, 0.5)
        ));

        driver.pointer_move(selected_x, selected_y);
        let sel_hover = driver
            .drawn_background_of_key(&alpha_path)
            .expect("hovered selected grid tile has background fill");
        let expected_sel_hover = meridian_style::alpha(style.accent.soft, 1.4);
        assert!(approx_color(sel_hover.color, expected_sel_hover));
        assert!(!approx_color(sel_hover.color, unsel_hover.color));

        driver.pointer_down(selected_x, selected_y);
        let sel_pressed = driver
            .drawn_background_of_key(&alpha_path)
            .expect("pressed selected grid tile has background fill");
        assert!(
            sel_pressed.color[3] > sel_hover.color[3]
                && (sel_pressed.color[0] - style.accent.soft[0]).abs() < 1e-3
                && (sel_pressed.color[1] - style.accent.soft[1]).abs() < 1e-3
                && (sel_pressed.color[2] - style.accent.soft[2]).abs() < 1e-3,
            "pressed selected fill {:?} must deepen accent wash beyond hover {:?}",
            sel_pressed.color,
            sel_hover.color
        );
        driver.pointer_up();
        let sel_after = driver
            .drawn_background_of_key(&alpha_path)
            .expect("selected hover restored after release");
        assert!(approx_color(sel_after.color, expected_sel_hover));
    }

    #[test]
    fn selection_pill_and_filter_pills_use_squircle_radii_across_corner_tiers() {
        let entries = Rc::new(vec![test_file_entry("report.pdf")]);
        let mut sel = Selection::default();
        sel.press(0, Modifiers::default());
        let selection = Rc::new(sel);
        let (mut sel_radii, mut filter_radii) = (Vec::new(), Vec::new());

        for corner_scale in [1.0_f32, 1.5_f32] {
            let entries = Rc::clone(&entries);
            let selection = Rc::clone(&selection);
            let choices = meridian_style::Choices {
                corner_scale,
                simple_corners: false,
                ..meridian_style::Choices::default()
            };
            let driver =
                meridian_toolkit::testing::Driver::with_size(400.0, 200.0, |_| StyleProbe {
                    choices,
                    build: move || {
                        let sel_pill = render_sel_pill(&SelPillKey {
                            entries: Rc::clone(&entries),
                            selection: Rc::clone(&selection),
                            density: meridian_toolkit::density(),
                        });
                        let filter = filter_dropdown(
                            "Anything".into(),
                            false,
                            vec![("Anything".into(), true, Message::Noop)],
                            "filter-kind",
                        );
                        meridian_toolkit::column![sel_pill, filter]
                            .spacing(8.0)
                            .align(Align::Start, Align::Start)
                            .into()
                    },
                });

            let style = meridian_style::Style::new(choices);
            let expected_fill = if style.glass {
                style.glass(Tier::Bar).fill
            } else {
                style.sidebar.background
            };
            let sel_rect = driver
                .drawn_background_of_key("selection-pill-body")
                .expect("sel_pill background drawn");
            let filter_rect = driver
                .drawn_background_of_key("filter-kind")
                .expect("filter_pill background drawn");
            assert!(approx_color(sel_rect.color, expected_fill));
            assert!(approx_color(filter_rect.color, expected_fill));
            sel_radii.push(assert_squircle_radius("sel_pill", corner_scale, &sel_rect));
            filter_radii.push(assert_squircle_radius(
                "filter_pill",
                corner_scale,
                &filter_rect,
            ));
        }

        assert!(sel_radii[1] > sel_radii[0]);
        assert!(filter_radii[1] > filter_radii[0]);
    }

    #[test]
    fn floating_pills_use_floating_surface_and_active_accent_state() {
        let entries = Rc::new(vec![test_file_entry("report.pdf")]);
        let mut sel = Selection::default();
        sel.press(0, Modifiers::default());
        let selection = Rc::new(sel);

        for glass in [false, true] {
            let entries = Rc::clone(&entries);
            let selection = Rc::clone(&selection);
            let choices = meridian_style::Choices {
                glass,
                ..meridian_style::Choices::default()
            };
            let style = meridian_style::Style::new(choices);
            let expected_surface = if glass {
                style.glass(Tier::Bar).fill
            } else {
                style.sidebar.background
            };
            let mut driver =
                meridian_toolkit::testing::Driver::with_size(400.0, 200.0, |_| StyleProbe {
                    choices,
                    build: move || {
                        let sel_pill = render_sel_pill(&SelPillKey {
                            entries: Rc::clone(&entries),
                            selection: Rc::clone(&selection),
                            density: meridian_toolkit::density(),
                        });
                        let inactive = filter_dropdown(
                            "Anything".into(),
                            false,
                            vec![("Anything".into(), true, Message::Noop)],
                            "filter-kind",
                        );
                        let active = filter_dropdown(
                            "Today".into(),
                            true,
                            vec![("Today".into(), true, Message::Noop)],
                            "filter-date",
                        );
                        meridian_toolkit::column![sel_pill, inactive, active]
                            .spacing(8.0)
                            .align(Align::Start, Align::Start)
                            .into()
                    },
                });

            for key in ["selection-pill-body", "filter-kind", "filter-date"] {
                let rect = driver
                    .drawn_background_of_key(key)
                    .expect("floating surface pill drawn");
                assert!(approx_color(rect.color, expected_surface));
            }
            assert!(
                driver
                    .drawn_background_of_key(("filter-kind", "trigger"))
                    .is_none()
            );
            let active_rest = driver
                .drawn_background_of_key(("filter-date", "trigger"))
                .expect("active filter trigger draws accent wash");
            assert!(approx_color(active_rest.color, style.accent.soft));

            let inactive_rect = driver.drawn_background_of_key("filter-kind").unwrap();
            driver.pointer_move(
                inactive_rect.rect.x + inactive_rect.rect.width / 2.0,
                inactive_rect.rect.y + inactive_rect.rect.height / 2.0,
            );
            assert!(
                driver
                    .drawn_background_of_key(("filter-kind", "trigger"))
                    .is_some()
            );
            assert!(approx_color(
                driver.drawn_background_of_key("filter-kind").unwrap().color,
                expected_surface,
            ));

            driver.pointer_move(
                active_rest.rect.x + active_rest.rect.width / 2.0,
                active_rest.rect.y + active_rest.rect.height / 2.0,
            );
            let active_hover = driver
                .drawn_background_of_key(("filter-date", "trigger"))
                .expect("hovered active filter trigger drawn");
            assert!(approx_color(
                active_hover.color,
                meridian_style::alpha(style.accent.soft, 1.4),
            ));
        }
    }

    fn search_clearance_driver(
        search_open: bool,
        search_filters_height: Option<f32>,
    ) -> (
        meridian_toolkit::testing::Driver<StyleProbe<impl Fn() -> View<Message>>>,
        PathBuf,
    ) {
        let mut pane = PaneState::new(Location::Path(PathBuf::from("/tmp")));
        pane.view_mode = ViewMode::Grid;
        pane.grid_zoom = 64;
        pane.search_open = search_open;
        pane.search_filters_height = search_filters_height;
        pane.entries = Rc::new(
            (0..16)
                .map(|i| test_file_entry(&format!("file-{i:02}.txt")))
                .collect(),
        );
        let first_path = pane.entries[0].path.clone();
        let ctrl = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        let mut sel = Selection::default();
        sel.press(0, ctrl);
        sel.press(1, ctrl);
        pane.selection = Rc::new(sel);
        let (cut, dragging) = (Rc::new(HashSet::new()), Rc::new(HashSet::new()));
        let thumbnails = crate::thumbnails::ThumbnailStore::default();
        let devices = Rc::new(Vec::new());
        let busy = Rc::new(HashMap::new());
        let driver = meridian_toolkit::testing::Driver::with_size(480.0, 280.0, |_| StyleProbe {
            choices: meridian_style::Choices::default(),
            build: move || {
                let marks = FileMarks {
                    cut: &cut,
                    dragging: &dragging,
                    thumbnails: &thumbnails,
                    clock_24h: true,
                };
                pane_files(
                    WindowId(1),
                    0,
                    true,
                    &pane,
                    None,
                    &devices,
                    &busy,
                    marks,
                    PaneChrome::default(),
                )
            },
        });
        (driver, first_path)
    }

    #[test]
    fn search_filters_float_over_grid_with_clearance_and_scroll_underneath() {
        let (mut open_driver, first_path) = search_clearance_driver(true, None);
        let filter_rect = open_driver
            .drawn_background_of_key("filter-kind")
            .expect("filter pill drawn");
        let first_tile = open_driver
            .drawn_background_of_key(&first_path)
            .expect("first grid tile drawn");
        let filter_bottom = filter_rect.rect.y + filter_rect.rect.height;
        assert!((filter_rect.rect.y - FILTER_BAR_TOP).abs() < 0.5);
        assert!(
            first_tile.rect.y >= filter_bottom + FILTER_BAR_BOTTOM - 0.5,
            "first tile y={} must start below floating filter bar (bottom={filter_bottom})",
            first_tile.rect.y
        );

        open_driver.scroll(48.0);
        let filter_after = open_driver
            .drawn_background_of_key("filter-kind")
            .expect("filter pill stays pinned after scroll");
        let scrolled_tile = open_driver
            .drawn_background_of_key(&first_path)
            .expect("scrolled tile remains rendered under floating filter bar");
        assert!((filter_after.rect.y - FILTER_BAR_TOP).abs() < 0.5);
        assert!(
            scrolled_tile.rect.y < filter_bottom,
            "scrolled tile y={} must pass underneath floating filter bar (bottom={filter_bottom})",
            scrolled_tile.rect.y
        );

        let (wrapped_driver, wrapped_path) = search_clearance_driver(true, Some(64.0));
        let wrapped_tile = wrapped_driver
            .drawn_background_of_key(&wrapped_path)
            .expect("first tile drawn below wrapped filter bar");
        assert!(
            wrapped_tile.rect.y >= FILTER_BAR_TOP + 64.0 + FILTER_BAR_BOTTOM - 0.5,
            "wrapped clearance must shift first tile down (got y={})",
            wrapped_tile.rect.y
        );

        let (closed_driver, closed_path) = search_clearance_driver(false, None);
        assert!(
            closed_driver
                .drawn_background_of_key("filter-kind")
                .is_none()
        );
        let closed_tile = closed_driver
            .drawn_background_of_key(&closed_path)
            .expect("first tile drawn when search is closed");
        assert!(
            closed_tile.rect.y + 20.0 < first_tile.rect.y,
            "closing search must remove filter top clearance (closed y={}, open y={})",
            closed_tile.rect.y,
            first_tile.rect.y
        );
    }

    #[test]
    fn search_filter_transition_key_tracks_only_clearance_changes() {
        let mut pane = PaneState::new(Location::Path(PathBuf::from("/tmp")));
        let closed = filter_clearance_transition_key(&pane);
        pane.search_open = true;
        let open_single = filter_clearance_transition_key(&pane);
        assert_ne!(
            closed, open_single,
            "toggling search open must trigger the Spring::SWIFT layout transition"
        );

        pane.search.text = "report".into();
        assert_eq!(
            filter_clearance_transition_key(&pane),
            open_single,
            "typing search text without changing filter clearance must not retrigger the layout transition"
        );

        pane.search_filters_height = Some(68.0);
        let open_wrapped = filter_clearance_transition_key(&pane);
        assert_ne!(open_single, open_wrapped);

        pane.search_open = false;
        pane.search_filters_height = None;
        assert_eq!(filter_clearance_transition_key(&pane), closed);
    }

    #[test]
    fn resizing_across_filter_wrap_updates_clearance_key_and_tile_position() {
        use meridian_toolkit::surface::{Component, Surface, WindowOptions, window};

        struct ResizeClearanceProbe {
            pane: PaneState,
            devices: Rc<Vec<DiskDevice>>,
            cut: Rc<HashSet<String>>,
            dragging: Rc<HashSet<String>>,
            thumbnails: crate::thumbnails::ThumbnailStore,
            busy: Rc<HashMap<String, DeviceOp>>,
        }

        impl Component for ResizeClearanceProbe {
            type Message = Message;

            fn update(&mut self, msg: Message) {
                if let Message::SearchFiltersSized(_, _, height) = msg {
                    self.pane.search_filters_height = (height > 0.0).then_some(height);
                }
            }

            fn view(&self, _: &meridian_toolkit::Context) -> Vec<Surface<Message>> {
                let marks = FileMarks {
                    cut: &self.cut,
                    dragging: &self.dragging,
                    thumbnails: &self.thumbnails,
                    clock_24h: true,
                };
                let body = pane_files(
                    WindowId(1),
                    0,
                    true,
                    &self.pane,
                    None,
                    &self.devices,
                    &self.busy,
                    marks,
                    PaneChrome::default(),
                );
                vec![window("probe", WindowOptions::new(), body)]
            }
        }

        let mut pane = PaneState::new(Location::Path(PathBuf::from("/tmp")));
        pane.view_mode = ViewMode::Grid;
        pane.grid_zoom = 64;
        pane.search_open = true;
        pane.entries = Rc::new(vec![
            test_file_entry("alpha.txt"),
            test_file_entry("beta.txt"),
        ]);
        let ctrl = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        let mut selection = Selection::default();
        selection.press(0, ctrl);
        selection.press(1, ctrl);
        pane.selection = Rc::new(selection);
        let first_path = pane.entries[0].path.clone();

        let mut driver =
            meridian_toolkit::testing::Driver::with_size(640.0, 320.0, |_| ResizeClearanceProbe {
                pane,
                devices: Rc::new(Vec::new()),
                cut: Rc::new(HashSet::new()),
                dragging: Rc::new(HashSet::new()),
                thumbnails: crate::thumbnails::ThumbnailStore::default(),
                busy: Rc::new(HashMap::new()),
            });
        let wide_key = driver.with(|p| filter_clearance_transition_key(&p.pane));
        let wide_tile_y = driver
            .drawn_background_of_key(&first_path)
            .expect("first tile drawn at wide width")
            .rect
            .y;

        driver.resize(260.0, 320.0);
        let narrow_key = driver.with(|p| filter_clearance_transition_key(&p.pane));
        let narrow_height = driver
            .with(|p| p.pane.search_filters_height)
            .expect("wrapped search filters reported height");
        let narrow_tile_y = driver
            .drawn_background_of_key(&first_path)
            .expect("first tile drawn at narrow width")
            .rect
            .y;
        assert_ne!(
            wide_key, narrow_key,
            "resizing across filter wrap must change the resize transition key"
        );
        assert!(
            narrow_tile_y >= FILTER_BAR_TOP + narrow_height + FILTER_BAR_BOTTOM - 0.5,
            "wrapped tile y={narrow_tile_y} must clear wrapped filter bar height {narrow_height}"
        );
        assert!(
            narrow_tile_y > wide_tile_y + 10.0,
            "wrapped filter chips must shift grid content downward (wide={wide_tile_y}, narrow={narrow_tile_y})"
        );

        driver.resize(640.0, 320.0);
        assert_eq!(
            driver.with(|p| filter_clearance_transition_key(&p.pane)),
            wide_key,
            "widening back above filter wrap must restore the original clearance key"
        );
    }

    fn density_test_pane() -> PaneState {
        let mut pane = PaneState::new(Location::Path(PathBuf::from("/tmp")));
        pane.entries = Rc::new(vec![
            test_file_entry("alpha.txt"),
            test_file_entry("beta.txt"),
        ]);
        let mut s = Selection::default();
        let ctrl = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        s.press(0, ctrl);
        s.press(1, ctrl);
        pane.selection = Rc::new(s);
        pane.list_zoom = 20;
        pane.grid_zoom = 64;
        pane
    }

    fn build_density_views(
        pane: &PaneState,
        cut: &Rc<HashSet<String>>,
        dragging: &Rc<HashSet<String>>,
    ) -> View<Message> {
        let thumbnails = crate::thumbnails::ThumbnailStore::default();
        let marks = FileMarks {
            cut,
            dragging,
            thumbnails: &thumbnails,
            clock_24h: true,
        };
        let filter = filter_dropdown(
            "Anything".into(),
            false,
            vec![("Anything".into(), true, Message::Noop)],
            "filter-kind",
        );
        let list = build_list(WindowId(1), 0, false, pane, marks, PaneChrome::default());
        let grid = build_grid(WindowId(1), 0, false, pane, marks, PaneChrome::default());
        let sel_pill = memo(
            SelPillKey {
                entries: pane.visible_entries_rc(),
                selection: Rc::clone(&pane.selection),
                density: meridian_toolkit::density(),
            },
            render_sel_pill,
        );
        meridian_toolkit::column![
            filter,
            sel_pill,
            overlay![list].min_size(580.0, 160.0).max_height(160.0),
            overlay![grid].min_size(580.0, 220.0).max_height(220.0),
        ]
        .spacing(8.0)
        .into()
    }

    #[test]
    fn views_follow_density_tiers_and_invalidate_memo() {
        let pane = density_test_pane();
        let alpha_path = pane.entries[0].path.clone();
        let (cut, dragging) = (Rc::new(HashSet::new()), Rc::new(HashSet::new()));
        let initial = meridian_style::Choices {
            density: meridian_toolkit::Density::Compact,
            ..meridian_style::Choices::default()
        };
        let mut driver = meridian_toolkit::testing::Driver::with_size(600.0, 560.0, |_| {
            StyleProbe::new(initial, move || build_density_views(&pane, &cut, &dragging))
        });

        let mut grid_heights = Vec::new();
        for density in meridian_toolkit::Density::ALL {
            driver.send(StyleMsg::SetChoices(meridian_style::Choices {
                density,
                ..initial
            }));
            let metrics = density.metrics();
            let filter_h = driver
                .drawn_background_of_key("filter-kind")
                .expect("filter pill drawn")
                .rect
                .height;
            let sel_h = driver
                .drawn_background_of_key("selection-pill-body")
                .expect("sel pill drawn")
                .rect
                .height;
            let row_h = driver
                .drawn_background_of_key(list_row_key(WindowId(1), 0, &alpha_path))
                .expect("list row drawn")
                .rect
                .height;
            let expected_row = (20.0 + 2.0 * metrics.row_ends).max(metrics.table_row);
            assert!((filter_h - metrics.small_button).abs() < 0.5);
            assert!((sel_h - metrics.small_button).abs() < 0.5);
            assert!((row_h - expected_row).abs() < 0.5);
            grid_heights.push(
                driver
                    .drawn_background_of_key(&alpha_path)
                    .expect("grid tile drawn")
                    .rect
                    .height,
            );
        }

        assert!(grid_heights[0] < grid_heights[1] && grid_heights[1] < grid_heights[2]);
        assert_eq!(grid_cell(64.0, 0.0), (108.0, 136.0));
    }

    fn build_columns_and_filters(
        pane: &PaneState,
        cut: &Rc<HashSet<String>>,
        dragging: &Rc<HashSet<String>>,
    ) -> View<Message> {
        let thumbnails = crate::thumbnails::ThumbnailStore::default();
        let marks = FileMarks {
            cut,
            dragging,
            thumbnails: &thumbnails,
            clock_24h: true,
        };
        let one = filter_dropdown(
            "One".into(),
            false,
            vec![("Anything".into(), true, Message::Noop)],
            "filter-one",
        );
        let three = filter_dropdown(
            "Three".into(),
            false,
            vec![
                ("Anything".into(), true, Message::Noop),
                ("Images".into(), false, Message::Noop),
                ("Audio".into(), false, Message::Noop),
            ],
            "filter-three",
        );
        let col = build_strip(WindowId(1), 0, false, pane, marks, PaneChrome::default());
        meridian_toolkit::column![
            one,
            three,
            overlay![col].min_size(260.0, 200.0).max_height(200.0),
        ]
        .spacing(8.0)
        .into()
    }

    #[test]
    fn columns_rows_and_filter_menu_items_follow_density_tiers() {
        let pane = density_test_pane();
        let alpha_path = pane.entries[0].path.clone();
        let (cut, dragging) = (Rc::new(HashSet::new()), Rc::new(HashSet::new()));
        let initial = meridian_style::Choices {
            density: meridian_toolkit::Density::Compact,
            ..meridian_style::Choices::default()
        };
        let mut driver = meridian_toolkit::testing::Driver::with_size(400.0, 360.0, |_| {
            StyleProbe::new(initial, move || {
                build_columns_and_filters(&pane, &cut, &dragging)
            })
        });

        for density in meridian_toolkit::Density::ALL {
            driver.send(StyleMsg::SetChoices(meridian_style::Choices {
                density,
                ..initial
            }));
            let metrics = density.metrics();
            let col_row = driver
                .drawn_background_of_key(list_row_key(WindowId(1), 0, &alpha_path))
                .expect("columns row drawn");
            let expected_row = (20.0 + 2.0 * metrics.row_ends).max(metrics.table_row);
            assert!((col_row.rect.height - expected_row).abs() < 0.5);

            driver.press_key("filter-one");
            let one_h = driver
                .drawn_background_of_key(("filter-one", "menu"))
                .expect("one-item filter menu opened")
                .rect
                .height;
            driver.shortcut("Escape");

            driver.press_key("filter-three");
            let three_h = driver
                .drawn_background_of_key(("filter-three", "menu"))
                .expect("three-item filter menu opened")
                .rect
                .height;
            driver.shortcut("Escape");

            let item_h = (three_h - one_h) / 2.0;
            assert!(
                (item_h - metrics.menu_item).abs() < 0.5,
                "{density:?}: filter menu item height {item_h} != {}",
                metrics.menu_item
            );
        }
    }

    #[test]
    fn computer_page_fits_narrow_split_pane_without_clipping_and_keeps_fixed_grid_when_wide() {
        let make_dev = |id: &str, name: &str| DiskDevice {
            id: id.to_owned(),
            object_path: None,
            drive_path: None,
            encrypted_path: None,
            name: name.to_owned(),
            mount_point: Some(PathBuf::from(format!("/mnt/{id}"))),
            device_path: Some(format!("/dev/{id}")),
            fs_type: "ext4".to_owned(),
            icon_name: "drive-harddisk".to_owned(),
            group: DeviceGroup::Local,
            is_system: id == "sys",
            is_mounted: true,
            is_encrypted: false,
            can_eject: id != "sys",
            ejectable: false,
            can_power_off: false,
            has_active_siblings: false,
            protocol_tag: None,
            free_bytes: Some(120 << 30),
            total_bytes: Some(512 << 30),
            vfs_mount_id: None,
            remote_uri: None,
            is_saved_server: false,
            subtitle: None,
        };
        let devices = vec![
            make_dev("sys", "System Partition With Very Long Name"),
            make_dev("data1", "Workspace NVMe Storage"),
            make_dev("data2", "Backup Archive Volume"),
        ];
        let build_for = |devs: Vec<DiskDevice>, pane_width: Option<f32>| {
            let actions = ComputerActions {
                activate: Rc::new(|_| Message::Noop),
                open_new_tab: None,
                eject: Some(Rc::new(|_| Message::Noop)),
                menu: None,
                show_hidden: None,
                on_drop: None,
                ask_drop: false,
                connect_server: None,
                busy_devices: Rc::default(),
            };
            computer_page(&devs, false, pane_width, PaneChrome::default(), &actions)
        };

        for split_w in [240.0_f32, 440.0_f32] {
            let devs = devices.clone();
            let driver = meridian_toolkit::testing::Driver::with_size(split_w, 600.0, |_| {
                StyleProbe::new(meridian_style::Choices::default(), move || {
                    build_for(devs.clone(), Some(split_w))
                })
            });
            let summary_rect = driver
                .drawn_background_of_key("computer-summary")
                .expect("summary card drawn in split pane")
                .rect;
            assert!(
                summary_rect.x >= 0.0 && summary_rect.x + summary_rect.width <= split_w + 0.5,
                "split_w={split_w}: summary card overflowed split pane ({summary_rect:?})"
            );
            let bar_rect = driver
                .drawn_background_of_key("computer-storage-bar")
                .expect("storage bar drawn in split pane")
                .rect;
            assert!(
                bar_rect.x >= summary_rect.x
                    && bar_rect.x + bar_rect.width <= summary_rect.x + summary_rect.width + 0.5,
                "split_w={split_w}: storage bar overflowed summary card (bar={bar_rect:?}, summary={summary_rect:?})"
            );
            let rect = driver
                .drawn_background_of_key(("disk", "data1".to_owned()))
                .expect("disk tile drawn in split pane")
                .rect;
            assert!(
                rect.x >= 0.0 && rect.x + rect.width <= split_w + 0.5,
                "split_w={split_w}: device card clipped past split pane border ({rect:?})"
            );
            assert!(
                rect.width >= split_w - 44.0,
                "split_w={split_w}: single-column device card should fill available line width ({rect:?})"
            );
        }

        let wide_devs = devices;
        let wide_driver = meridian_toolkit::testing::Driver::with_size(1040.0, 600.0, |_| {
            StyleProbe::new(meridian_style::Choices::default(), move || {
                build_for(wide_devs.clone(), Some(1040.0))
            })
        });
        let wide_rect = wide_driver
            .drawn_background_of_key(("disk", "data1".to_owned()))
            .expect("disk tile drawn in wide window")
            .rect;
        assert!(
            (wide_rect.width - DEVICE_TILE.0).abs() < 1.0,
            "wide multi-column card must keep fixed {} px width (got {})",
            DEVICE_TILE.0,
            wide_rect.width
        );
    }

    #[test]
    fn split_pane_loading_view_carries_pane_files_focus_key() {
        let mut pane = PaneState::new(Location::Path(PathBuf::from("/tmp")));
        pane.loading = true;
        let (cut, dragging) = (Rc::new(HashSet::new()), Rc::new(HashSet::new()));
        let thumbnails = crate::thumbnails::ThumbnailStore::default();
        let devices = Rc::new(Vec::new());
        let busy = Rc::new(HashMap::new());
        let mut driver =
            meridian_toolkit::testing::Driver::with_size(480.0, 320.0, |_| InteractionProbe {
                build: move || {
                    let marks = FileMarks {
                        cut: &cut,
                        dragging: &dragging,
                        thumbnails: &thumbnails,
                        clock_24h: true,
                    };
                    let loading = pane_files(
                        WindowId(1),
                        1,
                        true,
                        &pane,
                        Some(240.0),
                        &devices,
                        &busy,
                        marks,
                        PaneChrome::default(),
                    );
                    meridian_toolkit::column![
                        button("Other").autofocus().on_press(Message::Noop),
                        loading.expand(),
                    ]
                    .expand()
                    .into()
                },
                messages: Vec::new(),
            });
        assert_eq!(driver.focused().as_deref(), Some("Other"));
        driver.sender().focus(pane_focus_key(WindowId(1), 1));
        driver.settle();
        assert_ne!(
            driver.focused().as_deref(),
            Some("Other"),
            "focusing pane_focus_key on a loading split pane must move focus off prior control"
        );
    }

    #[test]
    fn pane_chrome_applies_top_and_bottom_scroll_insets() {
        let mut pane = PaneState::new(Location::Path(PathBuf::from("/tmp")));
        pane.view_mode = ViewMode::Grid;
        pane.grid_zoom = 64;
        pane.entries = Rc::new(
            (0..24)
                .map(|i| test_file_entry(&format!("file-{i:02}.txt")))
                .collect(),
        );
        let first_path = pane.entries[0].path.clone();
        let last_path = pane.entries[23].path.clone();
        let ctrl = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        let mut sel = Selection::default();
        sel.press(0, ctrl);
        sel.press(23, ctrl);
        pane.selection = Rc::new(sel);
        let (cut, dragging) = (Rc::new(HashSet::new()), Rc::new(HashSet::new()));
        let thumbnails = crate::thumbnails::ThumbnailStore::default();
        let devices = Rc::new(Vec::new());
        let busy = Rc::new(HashMap::new());
        let top_clearance =
            meridian_toolkit::toolbar_height(1.5) + crate::ui::toolbar::tabs_strip_clearance();
        let bottom_clearance = SELECTION_PILL_CLEARANCE;
        let viewport_h = 360.0_f32;
        let mut driver = meridian_toolkit::testing::Driver::with_size(480.0, viewport_h, |_| {
            StyleProbe::new(
                meridian_style::Choices {
                    corner_scale: 1.5,
                    ..meridian_style::Choices::default()
                },
                move || {
                    let marks = FileMarks {
                        cut: &cut,
                        dragging: &dragging,
                        thumbnails: &thumbnails,
                        clock_24h: true,
                    };
                    pane_files(
                        WindowId(1),
                        0,
                        true,
                        &pane,
                        None,
                        &devices,
                        &busy,
                        marks,
                        PaneChrome {
                            top: top_clearance,
                            bottom: bottom_clearance,
                        },
                    )
                },
            )
        });

        let spacing = grid_spacing();
        let first_top = driver
            .drawn_background_of_key(&first_path)
            .expect("first tile drawn at top")
            .rect;
        assert!(
            (first_top.y - (top_clearance + spacing)).abs() < 1.5,
            "first tile y={} must start below top_clearance ({top_clearance}) + spacing ({spacing})",
            first_top.y
        );

        // Scrolling to the end keeps the last tile clear above bottom_clearance (action_pill).
        driver.scroll(4000.0);
        let last_rect = driver
            .drawn_background_of_key(&last_path)
            .expect("last tile drawn at bottom")
            .rect;
        assert!(
            last_rect.y + last_rect.height <= viewport_h - bottom_clearance + 1.5,
            "last tile bottom={} must clear bottom_clearance={bottom_clearance} inside viewport_h={viewport_h}",
            last_rect.y + last_rect.height
        );
    }

    #[test]
    fn split_divider_starts_below_toolbar_and_active_indicator_stays_at_bottom() {
        let mut tab = crate::ui::state::TabState::new(Location::Path(PathBuf::from("/tmp")));
        tab.panes
            .push(PaneState::new(Location::Path(PathBuf::from("/tmp"))));
        tab.active_pane = 1;
        tab.split_width = 800.0;
        let win = WindowState::test_window(tab, (800.0, 500.0));
        let (cut, dragging) = (Rc::new(HashSet::new()), Rc::new(HashSet::new()));
        let thumbnails = crate::thumbnails::ThumbnailStore::default();
        let devices = Rc::new(Vec::new());
        let busy = Rc::new(HashMap::new());
        let top_clearance = meridian_toolkit::toolbar_height(1.5);
        let driver = meridian_toolkit::testing::Driver::with_size(800.0, 500.0, |_| {
            StyleProbe::new(meridian_style::Choices::default(), move || {
                let marks = FileMarks {
                    cut: &cut,
                    dragging: &dragging,
                    thumbnails: &thumbnails,
                    clock_24h: true,
                };
                split_panes(
                    &win,
                    &devices,
                    &busy,
                    marks,
                    PaneChrome {
                        top: top_clearance,
                        bottom: 0.0,
                    },
                )
            })
        });
        let divider = driver
            .drawn_background_of_key("split-divider-line")
            .expect("split divider line drawn")
            .rect;
        assert!(
            divider.y >= top_clearance - 0.5,
            "split divider y={} must start below toolbar top_clearance={top_clearance}",
            divider.y
        );
        let indicator = driver
            .drawn_background_of_key("active-pane-indicator")
            .expect("active pane indicator drawn")
            .rect;
        assert!(
            indicator.y > 400.0 && indicator.height <= 3.0,
            "active pane indicator must sit cleanly at bottom, not under toolbar: {indicator:?}"
        );
    }

    #[test]
    fn disabled_thumbnails_do_not_draw_cached_store_thumbnails() {
        let entry = test_file_entry("photo.png");
        let thumb_path = PathBuf::from("/tmp/cached-photo-thumb.png");
        let thumbnails = crate::thumbnails::ThumbnailStore::default();
        thumbnails.insert_batch(&[(
            entry.path.clone(),
            crate::thumbnails::mtime_of(&entry),
            thumb_path,
        )]);
        assert!(
            !crate::prefs::thumbnails_for(&Location::Network),
            "test assumes thumbnails are disabled on non-local locations by default"
        );

        let cut = Rc::new(HashSet::new());
        let dragging = Rc::new(HashSet::new());
        let devices = Rc::new(Vec::new());
        let busy = Rc::new(HashMap::new());

        for mode in [ViewMode::Grid, ViewMode::List, ViewMode::Columns] {
            thumbnails.reset_lookup_count();
            let mut disabled_pane = PaneState::new(Location::Network);
            disabled_pane.view_mode = mode;
            disabled_pane.entries = Rc::new(vec![entry.clone()]);
            let (cut_d, dragging_d, devices_d, busy_d, thumbs_d) = (
                Rc::clone(&cut),
                Rc::clone(&dragging),
                Rc::clone(&devices),
                Rc::clone(&busy),
                thumbnails.clone(),
            );
            let _driver = meridian_toolkit::testing::Driver::with_size(640.0, 400.0, |_| {
                StyleProbe::new(meridian_style::Choices::default(), move || {
                    let marks = FileMarks {
                        cut: &cut_d,
                        dragging: &dragging_d,
                        thumbnails: &thumbs_d,
                        clock_24h: true,
                    };
                    pane_files(
                        WindowId(1),
                        0,
                        true,
                        &disabled_pane,
                        None,
                        &devices_d,
                        &busy_d,
                        marks,
                        PaneChrome::default(),
                    )
                })
            });
            assert_eq!(
                thumbnails.lookup_count(),
                0,
                "mode={mode:?}: disabled thumbnails must not look up ThumbnailStore"
            );

            thumbnails.reset_lookup_count();
            let mut enabled_pane = PaneState::new(Location::Path(PathBuf::from("/tmp")));
            enabled_pane.view_mode = mode;
            enabled_pane.entries = Rc::new(vec![entry.clone()]);
            let (cut_e, dragging_e, devices_e, busy_e, thumbs_e) = (
                Rc::clone(&cut),
                Rc::clone(&dragging),
                Rc::clone(&devices),
                Rc::clone(&busy),
                thumbnails.clone(),
            );
            let _driver = meridian_toolkit::testing::Driver::with_size(640.0, 400.0, |_| {
                StyleProbe::new(meridian_style::Choices::default(), move || {
                    let marks = FileMarks {
                        cut: &cut_e,
                        dragging: &dragging_e,
                        thumbnails: &thumbs_e,
                        clock_24h: true,
                    };
                    pane_files(
                        WindowId(1),
                        0,
                        true,
                        &enabled_pane,
                        None,
                        &devices_e,
                        &busy_e,
                        marks,
                        PaneChrome::default(),
                    )
                })
            });
            assert!(
                thumbnails.lookup_count() > 0,
                "mode={mode:?}: enabled thumbnails must still look up ThumbnailStore"
            );
        }
    }
}
