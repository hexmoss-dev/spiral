//! Places sidebar (`sidebar`, `sidebar_title`, `sidebar_item`).

use std::collections::HashMap;
use std::rc::Rc;

use crate::tr;
use meridian_desktop::exec::path_of_uri;
use meridian_files::user::Folder;
use meridian_style::DISABLED;
use meridian_toolkit::{
    Align, DragData, DropData, DropEvent, DropPhase, Insets, Scroll, Spring, View, Widget,
    WidgetAccess, WidgetInput, WidgetLayout, WidgetLook, WidgetMotion, column, empty, icon,
    icon_button, label, memo, overlay, paint, row, sidebar, sidebar_item, sidebar_title, spinner,
    swatch,
};

use crate::bookmarks;
use crate::disks::{DeviceOp, DiskDevice};
use crate::location::Location;
use crate::ops::JobManager;
use crate::tags;
use crate::ui::state::{
    Message, SidebarDrag, SidebarMenuTarget, SidebarSection, WindowId, WindowState,
};
use crate::ui::views::{drop_highlight, dropped_files, takes_files};

/// The Places rows as the settings show them: each one's icon, name and
/// where it goes.
pub(crate) fn places(trash_full: bool) -> Vec<(&'static str, String, Location)> {
    let (show_computer, show_root, show_favorites, use_network) = crate::prefs::with_views(|v| {
        (
            v.show_computer,
            v.show_root,
            v.show_favorites,
            v.use_network,
        )
    });
    let mut rows = Vec::new();
    if show_computer {
        rows.push(("computer-symbolic", tr!("computer"), Location::Computer));
    }
    let home = meridian_dirs::home();
    rows.push((
        "user-home-symbolic",
        tr!("home"),
        Location::Path(home.clone()),
    ));
    if let Some(desktop) = crate::file_utils::existing_user_folder(Folder::Desktop)
        && desktop != home
    {
        rows.push((
            "user-desktop-symbolic",
            tr!("desktop"),
            Location::Path(desktop),
        ));
    }
    if show_root {
        rows.push((
            "drive-harddisk-symbolic",
            tr!("root"),
            Location::Path(std::path::PathBuf::from("/")),
        ));
    }
    if show_favorites {
        rows.push(("starred-symbolic", tr!("favorites"), Location::Favorites));
    }
    if use_network {
        rows.push((
            "network-workgroup-symbolic",
            tr!("network"),
            Location::Network,
        ));
    }
    let trash_icon = if trash_full {
        "user-trash-full-symbolic"
    } else {
        "user-trash-symbolic"
    };
    rows.push((trash_icon, tr!("trash"), Location::Trash));
    rows
}

/// The Bookmarks rows: the user's folders but those that are home itself,
/// then the bookmarks file's but home and those already listed; each one's
/// icon, name, where it goes and whether it is a bookmark.
pub(crate) fn bookmarked() -> Vec<(&'static str, String, Location, bool)> {
    let home = meridian_dirs::home();
    let mut rows: Vec<(&'static str, String, Location, bool)> = Vec::new();
    for (folder, icon_name) in [
        (Folder::Documents, "folder-documents-symbolic"),
        (Folder::Downloads, "folder-download-symbolic"),
        (Folder::Music, "folder-music-symbolic"),
        (Folder::Pictures, "folder-pictures-symbolic"),
        (Folder::Videos, "folder-videos-symbolic"),
    ] {
        let Some(path) = crate::file_utils::existing_user_folder(folder) else {
            continue;
        };
        if path == home {
            continue;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        rows.push((icon_name, name, Location::Path(path), false));
    }
    for (loc, custom_label) in bookmarks::load() {
        if loc == Location::Path(home.clone()) || rows.iter().any(|row| row.2 == loc) {
            continue;
        }
        let icon_name = if loc.is_local() {
            "folder-symbolic"
        } else {
            loc.icon_name()
        };
        let title = custom_label.unwrap_or_else(|| loc.display_name());
        rows.push((icon_name, title, loc, true));
    }
    rows
}

/// Applies the active live-reorder preview permutation to `items`, returning
/// the visual index of the dragged item's recessed slot when active.
fn preview_reorder<T>(
    items: &mut Vec<T>,
    key_of: impl Fn(&T) -> &str,
    drag: Option<&SidebarDrag>,
    section: SidebarSection,
) -> Option<usize> {
    let drag = drag.filter(|d| d.section == section)?;
    let from = items.iter().position(|item| key_of(item) == drag.item)?;
    let moved = items.remove(from);
    let to = drag.at.min(items.len());
    items.insert(to, moved);
    Some(to)
}

/// Handles drag-over and drop for a reorderable sidebar row in `section`:
/// hovering a neighbour live-shuffles the recessed slot via `SidebarItemOver`,
/// and dropping commits via `DropSidebarItem` (falling back to `direct` when a
/// drop arrives without an active live drag).
fn reordering(
    ev: &DropEvent,
    keys: &[String],
    win_id: WindowId,
    section: SidebarSection,
    at: usize,
    lifted: bool,
    direct: impl Fn(&str, bool) -> Option<Message>,
) -> Option<Message> {
    let after = ev.y > ev.place.y + ev.place.height / 2.0;
    let slot = at + usize::from(after);
    match &ev.phase {
        DropPhase::Over => match &ev.carried {
            DragData::Text(Some(key)) if keys.contains(key) => {
                if lifted {
                    Some(Message::Noop)
                } else {
                    Some(Message::SidebarItemOver(win_id, section, slot))
                }
            }
            _ => None,
        },
        DropPhase::Dropped(DropData::Text(key)) if keys.contains(key) => {
            let fallback = (!lifted)
                .then(|| direct(key, after))
                .flatten()
                .map(Box::new);
            Some(Message::DropSidebarItem(
                win_id,
                section,
                (!lifted).then_some(slot),
                fallback,
            ))
        }
        _ => None,
    }
}

/// A tag row's dot and name.
pub(crate) fn tag_content<M: 'static>(tag: &tags::Tag) -> View<M> {
    let dot = swatch(tags::rgba(&tag.color))
        .min_size(10.0, 10.0)
        .max_width(10.0)
        .max_height(10.0)
        .radius(meridian_style::control_radius(10.0))
        .align(Align::Center, Align::Center);
    row![
        overlay![dot].min_size(16.0, 16.0),
        label(tag.name.clone())
            .ellipsize()
            .align(Align::Start, Align::Center)
            .expand_width(),
    ]
    .spacing(12.0)
    .margin(Insets::x(14.0))
    .into()
}

pub(crate) fn build(
    win: &WindowState,
    devices: &Rc<Vec<DiskDevice>>,
    busy_devices: &Rc<HashMap<String, DeviceOp>>,
    jobs: &JobManager,
    trash_full: bool,
    drag: Option<&SidebarDrag>,
) -> View<Message> {
    // Return the bare Scroll without memo/column wrappers when no footer is
    // shown so AppWindow applies panel top padding inside the scroll content
    // instead of clipping scrolled rows below the top of the sidebar.
    let places = build_places(win, devices, busy_devices, trash_full, drag);
    let Some(btn) = crate::ui::jobs::jobs_button(jobs) else {
        return places.into();
    };
    let footer = column![
        empty()
            .min_size(0.0, 1.0)
            .background(meridian_toolkit::Paint::Foreground(meridian_style::LINE))
            .expand_width(),
        btn,
    ];
    column![places.expand(), footer].into()
}

struct SidebarCtx<'a> {
    win_id: WindowId,
    active_pane: usize,
    active_loc: &'a Location,
    show_hidden: bool,
    hidden: &'a [String],
    drag: Option<&'a SidebarDrag>,
    busy_devices: &'a HashMap<String, DeviceOp>,
    row_h: f32,
}

impl SidebarCtx<'_> {
    fn is_hidden(&self, key: &str) -> bool {
        self.hidden.iter().any(|k| k == key)
    }
}

struct PlaceRowSpec {
    icon_name: &'static str,
    title: String,
    loc: Location,
    row_key: String,
    section: &'static str,
    is_bookmark: bool,
    row_hidden: bool,
}

fn place_item(ctx: &SidebarCtx<'_>, spec: &PlaceRowSpec) -> View<Message> {
    let win_id = ctx.win_id;
    let chosen = *ctx.active_loc == spec.loc || ctx.active_loc.to_uri() == spec.row_key;
    let drop_target = spec.loc.as_path().is_some() || spec.loc == Location::Trash;
    let mut item = sidebar_item(
        spec.icon_name,
        spec.title.clone(),
        chosen,
        Message::Navigate(win_id, ctx.active_pane, spec.loc.clone()),
    )
    .on_middle_press(Message::NewTab(win_id, Some(spec.loc.clone())))
    .on_secondary_press({
        let key = spec.row_key.clone();
        let loc = spec.loc.clone();
        let section = spec.section;
        let is_bookmark = spec.is_bookmark;
        let is_hidden = spec.row_hidden;
        move |x, y| {
            Message::OpenSidebarPlaceMenu(Box::new(SidebarMenuTarget {
                win: win_id,
                at: (x, y),
                key: key.clone(),
                location: Some(loc.clone()),
                section,
                is_bookmark,
                device_id: None,
                is_hidden,
            }))
        }
    });
    if drop_target {
        let opens = Message::Navigate(win_id, ctx.active_pane, spec.loc.clone());
        item = takes_files(item, win_id, spec.loc.clone(), Some(opens));
        let reordering_bookmarks = spec.is_bookmark
            && ctx
                .drag
                .is_some_and(|d| d.section == SidebarSection::Bookmarks);
        if !reordering_bookmarks {
            item = drop_highlight(item);
        }
    }
    if spec.row_hidden {
        item = item.opacity(DISABLED);
    }
    item
}

struct SidebarGroup {
    key: &'static str,
    title: View<Message>,
    items: Vec<View<Message>>,
}

fn places_section(ctx: &SidebarCtx<'_>, trash_full: bool) -> Option<SidebarGroup> {
    let sec_hidden = ctx.is_hidden("section:places");
    if sec_hidden && !ctx.show_hidden {
        return None;
    }
    let mut items = Vec::new();
    for (icon_name, title, loc) in places(trash_full) {
        let row_key = loc.to_uri();
        let row_hidden = sec_hidden || ctx.is_hidden(&row_key);
        if row_hidden && !ctx.show_hidden {
            continue;
        }
        let spec = PlaceRowSpec {
            icon_name,
            title,
            loc,
            row_key: row_key.clone(),
            section: "places",
            is_bookmark: false,
            row_hidden,
        };
        items.push(place_item(ctx, &spec).animate(Spring::SWIFT).key(row_key));
    }
    (!items.is_empty()).then(|| SidebarGroup {
        key: "sec-places",
        title: sidebar_title(tr!("places")).key("sec-places"),
        items,
    })
}

fn split_bookmark_specs(
    ctx: &SidebarCtx<'_>,
    sec_hidden: bool,
) -> (Vec<PlaceRowSpec>, Vec<PlaceRowSpec>) {
    let mut pinned = Vec::new();
    let mut movable = Vec::new();
    for (icon_name, title, loc, is_bookmark) in bookmarked() {
        let row_key = loc.to_uri();
        let row_hidden = sec_hidden || ctx.is_hidden(&row_key);
        if row_hidden && !ctx.show_hidden {
            continue;
        }
        let spec = PlaceRowSpec {
            icon_name,
            title,
            loc,
            row_key,
            section: "bookmarks",
            is_bookmark,
            row_hidden,
        };
        if is_bookmark {
            movable.push(spec);
        } else {
            pinned.push(spec);
        }
    }
    (pinned, movable)
}

fn bookmarks_section(ctx: &SidebarCtx<'_>) -> Option<SidebarGroup> {
    let sec_hidden = ctx.is_hidden("section:bookmarks");
    if sec_hidden && !ctx.show_hidden {
        return None;
    }
    let (pinned, mut movable) = split_bookmark_specs(ctx, sec_hidden);
    let bookmarks: Rc<[String]> = movable.iter().map(|spec| spec.row_key.clone()).collect();
    let lifted_bm = preview_reorder(
        &mut movable,
        |spec| spec.row_key.as_str(),
        ctx.drag,
        SidebarSection::Bookmarks,
    );
    let mut items: Vec<View<Message>> = pinned
        .into_iter()
        .map(|spec| {
            place_item(ctx, &spec)
                .animate(Spring::SWIFT)
                .key(("bm", spec.row_key))
        })
        .collect();
    let row_h = ctx.row_h;
    for (at, spec) in movable.into_iter().enumerate() {
        let row = if lifted_bm == Some(at) {
            lifted_bookmark_slot(ctx.win_id, spec.row_key, at, Rc::clone(&bookmarks), row_h)
        } else {
            bookmark_movable_row(ctx, &spec, at, Rc::clone(&bookmarks))
        };
        items.push(row);
    }
    (!items.is_empty()).then(|| SidebarGroup {
        key: "sec-bookmarks",
        title: sidebar_title(tr!("bookmarks")).key("sec-bookmarks"),
        items,
    })
}

fn lifted_bookmark_slot(
    win_id: WindowId,
    row_key: String,
    at: usize,
    bookmarks: Rc<[String]>,
    row_h: f32,
) -> View<Message> {
    overlay![empty().min_size(0.0, row_h)]
        .min_size(0.0, row_h)
        .radius(8.0)
        .background(meridian_toolkit::Paint::Foreground(0.04))
        .on_drop(move |ev| {
            reordering(
                &ev,
                &bookmarks,
                win_id,
                SidebarSection::Bookmarks,
                at,
                true,
                |_, _| None,
            )
        })
        .animate(Spring::SWIFT)
        .key(("bm", row_key))
        .into()
}

fn bookmark_movable_row(
    ctx: &SidebarCtx<'_>,
    spec: &PlaceRowSpec,
    at: usize,
    bookmarks: Rc<[String]>,
) -> View<Message> {
    let win_id = ctx.win_id;
    let row_key = spec.row_key.clone();
    let anchor = spec.loc.clone();
    let drag_key = row_key.clone();
    let icon_name = spec.icon_name;
    let title = spec.title.clone();
    place_item(ctx, spec)
        .draggable(row_key.clone(), move |_| {
            sidebar_item(icon_name, title.clone(), true, Message::Noop)
        })
        .on_drag(move |drag| {
            Message::DragSidebarItem(
                win_id,
                SidebarSection::Bookmarks,
                drag_key.clone(),
                at,
                drag.phase,
            )
        })
        .on_drop(move |ev| {
            let direct = |key: &str, after| {
                let moved = Location::from_uri(key)?;
                Some(Message::MoveBookmark(moved, anchor.clone(), after))
            };
            reordering(
                &ev,
                &bookmarks,
                win_id,
                SidebarSection::Bookmarks,
                at,
                false,
                direct,
            )
            .or_else(|| dropped_files(win_id, &anchor, ev))
        })
        .animate(Spring::SWIFT)
        .key(("bm", row_key))
}

fn devices_section(ctx: &SidebarCtx<'_>, devices: &[DiskDevice]) -> Option<SidebarGroup> {
    let sec_hidden = ctx.is_hidden("section:devices");
    if sec_hidden && !ctx.show_hidden {
        return None;
    }
    let row_h = ctx.row_h;
    let mut items = Vec::new();
    let mut seen_keys = HashMap::new();
    let use_network = crate::prefs::use_network();
    for dev in devices {
        if dev.is_system
            || dev.is_saved_server
            || (dev.group == crate::disks::DeviceGroup::Network && !use_network)
        {
            continue;
        }
        let row_hidden = sec_hidden || ctx.is_hidden(&dev.id);
        if row_hidden && !ctx.show_hidden {
            continue;
        }
        let row_key = crate::disks::unique_device_key(&dev.id, &mut seen_keys);
        items.push(device_row(ctx, dev, row_hidden, row_h, &row_key));
    }
    (!items.is_empty()).then(|| SidebarGroup {
        key: "sec-devices",
        title: sidebar_title(tr!("devices")).key("sec-devices"),
        items,
    })
}

pub(crate) fn device_symbol(dev: &DiskDevice) -> &'static str {
    if dev.is_encrypted && !dev.is_mounted {
        "changes-prevent-symbolic"
    } else if dev.group == crate::disks::DeviceGroup::Network {
        "folder-remote-symbolic"
    } else if crate::disks::is_mobile_fstype(&dev.fs_type) {
        "phone-symbolic"
    } else if dev.can_eject {
        "drive-removable-media-symbolic"
    } else {
        "drive-harddisk-symbolic"
    }
}

fn device_trailing(
    win_id: WindowId,
    dev: &DiskDevice,
    spinning: bool,
    row_key: &str,
) -> Option<View<Message>> {
    if spinning {
        return Some(
            spinner()
                .min_size(16.0, 16.0)
                .align(Align::Center, Align::Center)
                .key(("dev-spinner", row_key.to_owned())),
        );
    }
    if !(dev.is_mounted && dev.can_eject) {
        return None;
    }
    let eject_label = if dev.group == crate::disks::DeviceGroup::Network {
        tr!("disconnect")
    } else {
        tr!("eject")
    };
    Some(
        icon_button("media-eject-symbolic", eject_label)
            .flat()
            .small()
            .on_press(Message::EjectDevice(win_id, Box::new(dev.clone())))
            .into(),
    )
}

fn device_row_content(
    win_id: WindowId,
    dev: &DiskDevice,
    chosen: bool,
    spinning: bool,
    dim_label: bool,
    row_key: &str,
) -> View<Message> {
    let trailing = device_trailing(win_id, dev, spinning, row_key);
    let leading: View<Message> = row![
        icon(device_symbol(dev), 16.0).align(Align::Center, Align::Center),
        label(dev.name.clone())
            .ellipsize()
            .align(Align::Start, Align::Center)
            .expand_width(),
    ]
    .spacing(12.0)
    .expand_width()
    .into();
    let leading = if dim_label {
        leading.opacity(DISABLED)
    } else {
        leading
    };
    let row_content = row![leading, ..trailing]
        .spacing(8.0)
        .margin(Insets::x(14.0));
    if chosen {
        row_content.foreground(paint::ACCENT_TEXT).into()
    } else {
        row_content.into()
    }
}

fn device_row(
    ctx: &SidebarCtx<'_>,
    dev: &DiskDevice,
    row_hidden: bool,
    row_h: f32,
    row_key: &str,
) -> View<Message> {
    let win_id = ctx.win_id;
    let loc = dev.mount_point.clone().map(Location::Path);
    let chosen = loc.as_ref().is_some_and(|l| l == ctx.active_loc);
    let busy_op = dev.busy_op(ctx.busy_devices);
    let spinning = busy_op.is_some_and(DeviceOp::shows_spinner);
    let dim_row = row_hidden || (!dev.is_mounted && !spinning);
    let dim_label = !dim_row && !dev.is_mounted;
    let mut item = overlay![device_row_content(
        win_id, dev, chosen, spinning, dim_label, row_key
    )]
    .min_size(0.0, row_h)
    .radius(8.0)
    .hover_background(paint::LIST_ROW_HOVER)
    .pressed_background(paint::LIST_ROW_PRESSED)
    .color_transition(Spring::QUICK)
    .on_press(Message::ActivateDevice(win_id, Box::new(dev.clone())))
    .on_secondary_press({
        let id = dev.id.clone();
        let loc = loc.clone();
        move |x, y| {
            Message::OpenSidebarPlaceMenu(Box::new(SidebarMenuTarget {
                win: win_id,
                at: (x, y),
                key: id.clone(),
                location: loc.clone(),
                section: "devices",
                is_bookmark: false,
                device_id: Some(id.clone()),
                is_hidden: row_hidden,
            }))
        }
    })
    .tooltip(dev.tooltip_with_op(busy_op))
    .accessible_name(dev.name.clone());
    if dev.is_mounted
        && let Some(dest) = loc
    {
        item = item.on_middle_press(Message::NewTab(win_id, Some(dest.clone())));
        let opens = Message::Navigate(win_id, ctx.active_pane, dest.clone());
        item = drop_highlight(takes_files(item, win_id, dest, Some(opens)));
    }
    if chosen {
        item = item.background(meridian_toolkit::Paint::Foreground(0.1));
    }
    if dim_row {
        item = item.opacity(DISABLED);
    }
    item.animate(Spring::SWIFT)
        .key(("dev", row_key.to_owned()))
        .into()
}

struct TagRowSpec {
    tag: tags::Tag,
    loc: Location,
    uri: String,
    row_hidden: bool,
    at: usize,
    lifted: bool,
    row_h: f32,
}

fn tags_section(ctx: &SidebarCtx<'_>) -> Option<SidebarGroup> {
    let sec_hidden = ctx.is_hidden("section:tags");
    if sec_hidden && !ctx.show_hidden {
        return None;
    }
    let mut visible_tags: Vec<(tags::Tag, Location, String, bool)> = tags::all()
        .into_iter()
        .filter_map(|tag| {
            let loc = Location::Tag(tag.name.clone());
            let uri = loc.to_uri();
            let row_hidden = sec_hidden || ctx.is_hidden(&uri);
            if row_hidden && !ctx.show_hidden {
                return None;
            }
            Some((tag, loc, uri, row_hidden))
        })
        .collect();
    let tag_keys: Rc<[String]> = visible_tags
        .iter()
        .map(|(_, _, uri, _)| uri.clone())
        .collect();
    let lifted_tag = preview_reorder(
        &mut visible_tags,
        |(tag, _, _, _)| tag.name.as_str(),
        ctx.drag,
        SidebarSection::Tags,
    );
    let row_h = ctx.row_h;
    let items: Vec<View<Message>> = visible_tags
        .into_iter()
        .enumerate()
        .map(|(at, (tag, loc, uri, row_hidden))| {
            let spec = TagRowSpec {
                tag,
                loc,
                uri,
                row_hidden,
                at,
                lifted: lifted_tag == Some(at),
                row_h,
            };
            tag_row(ctx, spec, Rc::clone(&tag_keys))
        })
        .collect();
    (!items.is_empty()).then(|| SidebarGroup {
        key: "sec-tags",
        title: sidebar_title(tr!("tags")).key("sec-tags"),
        items,
    })
}

fn tag_row_base(ctx: &SidebarCtx<'_>, spec: &TagRowSpec, chosen: bool) -> View<Message> {
    let win_id = ctx.win_id;
    let content = tag_content(&spec.tag);
    let content = if chosen {
        content.foreground(paint::ACCENT_TEXT)
    } else {
        content
    };
    let content = if spec.lifted {
        content.opacity(0.0)
    } else {
        content
    };
    let uri = spec.uri.clone();
    let loc = spec.loc.clone();
    let row_hidden = spec.row_hidden;
    overlay![content]
        .min_size(0.0, spec.row_h)
        .radius(8.0)
        .hover_background(paint::LIST_ROW_HOVER)
        .pressed_background(paint::LIST_ROW_PRESSED)
        .color_transition(Spring::QUICK)
        .on_press(Message::Navigate(win_id, ctx.active_pane, spec.loc.clone()))
        .on_middle_press(Message::NewTab(win_id, Some(spec.loc.clone())))
        .on_secondary_press(move |x, y| {
            Message::OpenSidebarPlaceMenu(Box::new(SidebarMenuTarget {
                win: win_id,
                at: (x, y),
                key: uri.clone(),
                location: Some(loc.clone()),
                section: "tags",
                is_bookmark: false,
                device_id: None,
                is_hidden: row_hidden,
            }))
        })
        .accessible_name(spec.tag.name.clone())
        .into()
}

fn tag_drop_message(
    ev: &DropEvent,
    tag_keys: &[String],
    win_id: WindowId,
    name: &str,
    at: usize,
    lifted: bool,
) -> Option<Message> {
    let direct = |key: &str, after| match Location::from_uri(key)? {
        Location::Tag(moved) => Some(Message::MoveTag(moved, name.to_owned(), after)),
        _ => None,
    };
    reordering(
        ev,
        tag_keys,
        win_id,
        SidebarSection::Tags,
        at,
        lifted,
        direct,
    )
    .or_else(|| {
        if lifted {
            return None;
        }
        match &ev.phase {
            DropPhase::Over if ev.carried == DragData::Files => Some(Message::Noop),
            DropPhase::Dropped(DropData::Files(uris)) => Some(Message::TagFiles(
                win_id,
                uris.iter().filter_map(|uri| path_of_uri(uri)).collect(),
                name.to_owned(),
                true,
            )),
            _ => None,
        }
    })
}

fn tag_row(ctx: &SidebarCtx<'_>, spec: TagRowSpec, tag_keys: Rc<[String]>) -> View<Message> {
    let win_id = ctx.win_id;
    let chosen = *ctx.active_loc == spec.loc;
    let name = spec.tag.name.clone();
    let drag_name = spec.tag.name.clone();
    let dragged = spec.tag.clone();
    let row_h = spec.row_h;
    let at = spec.at;
    let lifted = spec.lifted;
    let mut item = tag_row_base(ctx, &spec, chosen)
        .draggable(spec.uri, move |_| {
            overlay![tag_content(&dragged)]
                .min_size(0.0, row_h)
                .radius(8.0)
                .background(meridian_toolkit::Paint::Foreground(0.1))
                .into()
        })
        .on_drag(move |drag| {
            Message::DragSidebarItem(
                win_id,
                SidebarSection::Tags,
                drag_name.clone(),
                at,
                drag.phase,
            )
        })
        .on_drop(move |ev| tag_drop_message(&ev, &tag_keys, win_id, &name, at, lifted));
    let reordering_tags = ctx.drag.is_some_and(|d| d.section == SidebarSection::Tags);
    if !lifted && !reordering_tags {
        item = drop_highlight(item);
    }
    if lifted {
        item = item.background(meridian_toolkit::Paint::Foreground(0.04));
    } else if chosen {
        item = item.background(meridian_toolkit::Paint::Foreground(0.1));
    }
    if spec.row_hidden && !lifted {
        item = item.opacity(DISABLED);
    }
    item.animate(Spring::SWIFT).key(("tag", spec.tag.name))
}

const SIDEBAR_SPACING: f32 = 4.0;
const SIDEBAR_SECTIONS: f32 = 11.0;

struct SidebarKey {
    win_id: WindowId,
    active_pane: usize,
    active_loc: Location,
    show_hidden: bool,
    trash_full: bool,
    devices: Rc<Vec<DiskDevice>>,
    busy_devices: Rc<HashMap<String, DeviceOp>>,
    drag: Option<SidebarDrag>,
    prefs_gen: u64,
    bookmarks_gen: u64,
    user_dirs_gen: u64,
    density: meridian_toolkit::Density,
}

impl PartialEq for SidebarKey {
    fn eq(&self, other: &Self) -> bool {
        self.win_id == other.win_id
            && self.active_pane == other.active_pane
            && self.active_loc == other.active_loc
            && self.show_hidden == other.show_hidden
            && self.trash_full == other.trash_full
            && Rc::ptr_eq(&self.devices, &other.devices)
            && Rc::ptr_eq(&self.busy_devices, &other.busy_devices)
            && self.drag == other.drag
            && self.prefs_gen == other.prefs_gen
            && self.bookmarks_gen == other.bookmarks_gen
            && self.user_dirs_gen == other.user_dirs_gen
            && self.density == other.density
    }
}

fn render_sidebar_sections(key: &SidebarKey) -> View<Message> {
    let (hidden, use_tags) = crate::prefs::with_views(|v| (v.hidden_places.clone(), v.use_tags));
    let ctx = SidebarCtx {
        win_id: key.win_id,
        active_pane: key.active_pane,
        active_loc: &key.active_loc,
        show_hidden: key.show_hidden,
        hidden: &hidden,
        drag: key.drag.as_ref(),
        busy_devices: key.busy_devices.as_ref(),
        row_h: key.density.metrics().sidebar_row,
    };
    let mut sections: Vec<View<Message>> = Vec::new();
    for group in [
        places_section(&ctx, key.trash_full),
        bookmarks_section(&ctx),
        devices_section(&ctx, key.devices.as_slice()),
        use_tags.then(|| tags_section(&ctx)).flatten(),
    ]
    .into_iter()
    .flatten()
    {
        sections.push(
            column([group.title].into_iter().chain(group.items))
                .spacing(SIDEBAR_SPACING)
                .animate(Spring::SWIFT)
                .key(group.key)
                .into(),
        );
    }
    column(sections).spacing(SIDEBAR_SECTIONS).into()
}

fn build_places(
    win: &WindowState,
    devices: &Rc<Vec<DiskDevice>>,
    busy_devices: &Rc<HashMap<String, DeviceOp>>,
    trash_full: bool,
    drag: Option<&SidebarDrag>,
) -> Scroll<Message> {
    let win_id = win.id;
    let key = SidebarKey {
        win_id,
        active_pane: win.tab().active_pane,
        active_loc: win.pane().location.clone(),
        show_hidden: win.sidebar_show_hidden,
        trash_full,
        devices: Rc::clone(devices),
        busy_devices: Rc::clone(busy_devices),
        drag: drag.cloned(),
        prefs_gen: crate::prefs::generation(),
        bookmarks_gen: bookmarks::generation(),
        user_dirs_gen: crate::file_utils::user_dirs_generation(),
        density: meridian_toolkit::density(),
    };
    let content = memo(key, render_sidebar_sections);
    sidebar(std::iter::once((content, Vec::new())))
        .on_secondary_press(move |x, y| Message::OpenSidebarEmptyMenu(win_id, (x, y)))
        .on_drop(move |ev| match ev.phase {
            DropPhase::Over if ev.carried == DragData::Files => Some(Message::Noop),
            DropPhase::Dropped(DropData::Files(uris)) => Some(Message::BookmarkFolders(
                win_id,
                uris.iter().filter_map(|uri| path_of_uri(uri)).collect(),
            )),
            _ => None,
        })
        .expand()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disks::DeviceGroup;
    use crate::ui::state::TabState;
    use crate::ui::views::tests::{StyleMsg, StyleProbe};
    use meridian_toolkit::Density;
    use meridian_toolkit::testing::Driver;
    use std::path::PathBuf;

    fn sample_device() -> DiskDevice {
        DiskDevice {
            id: "usb-1".into(),
            object_path: None,
            drive_path: None,
            encrypted_path: None,
            name: "Backup".into(),
            mount_point: Some(PathBuf::from("/run/media/backup")),
            device_path: None,
            fs_type: "ext4".into(),
            icon_name: "drive-removable-media-symbolic".into(),
            group: DeviceGroup::Removable,
            is_system: false,
            is_mounted: true,
            is_encrypted: false,
            can_eject: false,
            ejectable: false,
            can_power_off: false,
            has_active_siblings: false,
            protocol_tag: None,
            free_bytes: Some(500_000),
            total_bytes: Some(1_000_000),
            vfs_mount_id: None,
            remote_uri: None,
            is_saved_server: false,
            subtitle: None,
        }
    }

    #[test]
    fn sidebar_custom_rows_follow_density_tiers_and_invalidate_memo() {
        let win = WindowState::test_window(
            TabState::new(Location::Path(PathBuf::from("/run/media/backup"))),
            (260.0, 500.0),
        );
        let devices = Rc::new(vec![sample_device()]);
        let busy = Rc::new(HashMap::new());
        let jobs = JobManager::new();
        let initial = meridian_style::Choices {
            density: Density::Compact,
            ..meridian_style::Choices::default()
        };
        let mut driver = Driver::with_size(260.0, 500.0, |_| {
            StyleProbe::new(initial, move || {
                build(&win, &devices, &busy, &jobs, false, None)
            })
        });

        for density in Density::ALL {
            driver.send(StyleMsg::SetChoices(meridian_style::Choices {
                density,
                ..meridian_style::Choices::default()
            }));
            let rect = driver
                .drawn_background_of_key(("dev", "usb-1".to_owned()))
                .expect("selected device row background drawn");
            let expected = density.metrics().sidebar_row;
            assert!(
                (rect.rect.height - expected).abs() < 0.5,
                "{density:?}: device sidebar row height {} != expected {expected}",
                rect.rect.height
            );
        }
    }

    #[test]
    fn duplicate_device_ids_emit_no_duplicate_sibling_key_warnings() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tracing::field::{Field, Visit};
        use tracing_subscriber::Layer;
        use tracing_subscriber::layer::{Context, SubscriberExt};

        struct DupCounter(Arc<AtomicUsize>);
        struct MsgCheck<'a>(&'a AtomicUsize);
        impl Visit for MsgCheck<'_> {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message"
                    && format!("{value:?}").contains("duplicate sibling key")
                {
                    self.0.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        impl<S: tracing::Subscriber> Layer<S> for DupCounter {
            fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
                event.record(&mut MsgCheck(&self.0));
            }
        }

        let count = Arc::new(AtomicUsize::new(0));
        let subscriber = tracing_subscriber::registry().with(DupCounter(Arc::clone(&count)));
        let _guard = tracing::subscriber::set_default(subscriber);

        let win = WindowState::test_window(
            TabState::new(Location::Path(PathBuf::from("/tmp"))),
            (260.0, 500.0),
        );
        let mut first = sample_device();
        first.id = "device:/dev/mapper/cryptroot".into();
        first.name = "TEMP".into();
        first.mount_point = Some(PathBuf::from("/home/ada/TEMP"));
        let mut second = first.clone();
        second.name = "Pictures".into();
        second.mount_point = Some(PathBuf::from("/home/ada/Pictures"));

        let devices = Rc::new(vec![first, second]);
        let busy = Rc::new(HashMap::new());
        let jobs = JobManager::new();
        let _driver = Driver::with_size(260.0, 500.0, |_| {
            StyleProbe::new(meridian_style::Choices::default(), move || {
                build(&win, &devices, &busy, &jobs, false, None)
            })
        });
        assert_eq!(
            count.load(Ordering::Relaxed),
            0,
            "sidebar devices with duplicate dev.id must not emit duplicate sibling key warnings"
        );
    }

    #[test]
    fn sidebar_build_exposes_direct_scroll_alignment_matching_bare_sidebar() {
        use meridian_toolkit::testing::AppDriver;
        use meridian_toolkit::{App, Body, Context, Page, Placed};
        use std::cell::Cell;

        struct SidebarProbe {
            bare: bool,
            placed: Rc<Cell<Option<Placed>>>,
        }

        impl App for SidebarProbe {
            type Message = Message;

            fn update(&mut self, _message: Message) {}

            fn body(&self, _: &Context) -> Body<Message> {
                let win = WindowState::test_window(
                    TabState::new(Location::Path(meridian_dirs::home())),
                    (900.0, 260.0),
                );
                let devices = Rc::new(vec![sample_device()]);
                let busy = Rc::new(HashMap::new());
                let jobs = JobManager::new();
                let placed = Rc::clone(&self.placed);
                let side: View<Message> = if self.bare {
                    sidebar(vec![(
                        sidebar_title(tr!("places")),
                        vec![sidebar_item(
                            "user-home-symbolic",
                            tr!("home"),
                            true,
                            Message::Noop,
                        )],
                    )])
                    .expand()
                    .into()
                } else {
                    build(&win, &devices, &busy, &jobs, false, None)
                };
                Body::sidebar(
                    side.on_placed(move |at| {
                        placed.set(Some(at));
                        Message::Noop
                    }),
                    Page::new(empty()),
                )
            }
        }

        let bare_placed = Rc::new(Cell::new(None));
        let bare_slot = Rc::clone(&bare_placed);
        let _bare = AppDriver::with_size(900.0, 260.0, move |_| SidebarProbe {
            bare: true,
            placed: bare_slot,
        });

        let spiral_placed = Rc::new(Cell::new(None));
        let spiral_slot = Rc::clone(&spiral_placed);
        let mut spiral_driver = AppDriver::with_size(900.0, 260.0, move |_| SidebarProbe {
            bare: false,
            placed: spiral_slot,
        });

        let bare_at = bare_placed.get().expect("bare sidebar placed");
        let spiral_at = spiral_placed.get().expect("spiral sidebar placed");
        assert!(
            (spiral_at.y - bare_at.y).abs() < 0.5,
            "sidebar::build y={} must match bare sidebar Scroll y={} so AppWindow pads inside the scroll instead of clipping at the top",
            spiral_at.y,
            bare_at.y
        );

        let home_key = Location::Path(meridian_dirs::home()).to_uri();
        let before = spiral_driver
            .drawn_background_of_key(&home_key)
            .expect("selected Home row drawn")
            .rect;
        spiral_driver.scroll_in(&tr!("home"), 60.0);
        let after = spiral_driver
            .drawn_background_of_key(&home_key)
            .expect("scrolled Home row remains rendered into top padding band")
            .rect;
        assert!(
            after.y < before.y - 20.0,
            "scrolling sidebar must move Home row upward (before={}, after={})",
            before.y,
            after.y
        );
    }

    #[test]
    fn sidebar_key_invalidates_on_bookmark_and_location_changes_only() {
        let win_a = WindowState::test_window(
            TabState::new(Location::Path(PathBuf::from("/tmp/a"))),
            (260.0, 500.0),
        );
        let win_b = WindowState::test_window(
            TabState::new(Location::Path(PathBuf::from("/tmp/b"))),
            (260.0, 500.0),
        );
        let devices = Rc::new(vec![sample_device()]);
        let busy = Rc::new(HashMap::new());
        let make_key = |win: &WindowState| SidebarKey {
            win_id: win.id,
            active_pane: win.tab().active_pane,
            active_loc: win.pane().location.clone(),
            show_hidden: win.sidebar_show_hidden,
            trash_full: false,
            devices: Rc::clone(&devices),
            busy_devices: Rc::clone(&busy),
            drag: None,
            prefs_gen: crate::prefs::generation(),
            bookmarks_gen: bookmarks::generation(),
            user_dirs_gen: crate::file_utils::user_dirs_generation(),
            density: Density::Default,
        };
        let k1 = make_key(&win_a);
        let k2 = make_key(&win_a);
        assert!(k1 == k2, "identical sidebar inputs must hit memo");
        assert!(
            k1 != make_key(&win_b),
            "location change must invalidate memo"
        );

        let loc = Location::Path(PathBuf::from("/tmp/memo-bookmark-test"));
        bookmarks::add(&loc);
        assert!(
            k1 != make_key(&win_a),
            "bookmark mutation must bump generation and invalidate sidebar memo"
        );
        bookmarks::remove(&loc);
    }
}
