//! Folder views (Grid, List, Column/Miller), Computer page, banners, and split panes.

mod chrome;
pub(crate) mod computer;
pub(crate) mod grid;
pub(crate) mod list;
pub(crate) mod strip;

use crate::disks::DeviceOp;
use crate::disks::DiskDevice;
use crate::entry::FileEntry;
use crate::enums::ViewMode;
use crate::location::Location;
use crate::tr;
use crate::ui::state::Dropped;
use crate::ui::state::Message;
use crate::ui::state::PaneState;
use crate::ui::state::WindowId;
use crate::ui::state::WindowState;
use chrome::build_search_filters;
use chrome::empty_pane_copy;
use chrome::filter_clearance_transition_key;
use chrome::pane_network_banner;
use chrome::pane_sel_pill;
use chrome::pane_trash_banner;
use chrome::search_filter_clearance;
use computer::pane_computer_view;
use grid::build_grid;
use list::build_list;
use meridian_toolkit::Align;
use meridian_toolkit::Cursor;
use meridian_toolkit::DragData;
use meridian_toolkit::DropAction;
use meridian_toolkit::DropData;
use meridian_toolkit::DropEvent;
use meridian_toolkit::DropPhase;
use meridian_toolkit::Font;
use meridian_toolkit::Insets;
use meridian_toolkit::Keystroke;
use meridian_toolkit::Keysym;
use meridian_toolkit::Modifiers;
use meridian_toolkit::Paint;
use meridian_toolkit::Spring;
use meridian_toolkit::View;
use meridian_toolkit::Widget;
use meridian_toolkit::WidgetInput;
use meridian_toolkit::WidgetLayout;
use meridian_toolkit::WidgetLook;
use meridian_toolkit::WidgetMotion;
use meridian_toolkit::column;
use meridian_toolkit::empty;
use meridian_toolkit::empty_state;
use meridian_toolkit::fitted_picture;
use meridian_toolkit::label;
use meridian_toolkit::overlay;
use meridian_toolkit::paint;
use meridian_toolkit::row;
use meridian_toolkit::spinner;
use meridian_toolkit::themed_icon;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;
use strip::build_strip;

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

/// The key of a pane's file list or grid, focused when search closes or results take focus.
pub(crate) fn pane_focus_key(win_id: WindowId, pane_idx: usize) -> (&'static str, WindowId, usize) {
    ("pane-files", win_id, pane_idx)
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
pub(crate) mod tests;
