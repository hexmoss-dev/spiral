//! Places sidebar (`sidebar`, `sidebar_title`, `sidebar_item`).

use std::rc::Rc;

use crate::tr;
use meridian_desktop::exec::path_of_uri;
use meridian_files::user::Folder;
use meridian_style::DISABLED;
use meridian_toolkit::{
    Align, DragData, DropData, DropEvent, DropPhase, Insets, Spring, View, Widget, WidgetAccess,
    WidgetInput, WidgetLayout, WidgetLook, WidgetMotion, column, density_sized, empty, icon,
    icon_button, label, memo, overlay, paint, row, sidebar, sidebar_item, sidebar_title, swatch,
    touch_density,
};

use crate::bookmarks;
use crate::disks::DiskDevice;
use crate::location::Location;
use crate::ops::JobManager;
use crate::tags;
use crate::ui::state::{
    Message, SidebarDrag, SidebarMenuTarget, SidebarSection, WindowId, WindowState,
};
use crate::ui::views::{dropped_files, takes_files};

/// The Places rows as the settings show them: each one's icon, name and
/// where it goes.
pub(crate) fn places(trash_full: bool) -> Vec<(&'static str, String, Location)> {
    let (show_computer, show_root, show_favorites) =
        crate::prefs::with_views(|v| (v.show_computer, v.show_root, v.show_favorites));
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

struct SidebarKey {
    win_id: WindowId,
    active_pane: usize,
    active_loc: Location,
    show_hidden: bool,
    trash_full: bool,
    prefs_gen: u64,
    bookmarks_gen: u64,
    user_dirs_gen: u64,
    touch: bool,
    drag: Option<SidebarDrag>,
    devices: Rc<Vec<DiskDevice>>,
}

impl PartialEq for SidebarKey {
    fn eq(&self, other: &Self) -> bool {
        self.win_id == other.win_id
            && self.active_pane == other.active_pane
            && self.active_loc == other.active_loc
            && self.show_hidden == other.show_hidden
            && self.trash_full == other.trash_full
            && self.prefs_gen == other.prefs_gen
            && self.bookmarks_gen == other.bookmarks_gen
            && self.user_dirs_gen == other.user_dirs_gen
            && self.touch == other.touch
            && self.drag == other.drag
            && Rc::ptr_eq(&self.devices, &other.devices)
    }
}

pub fn build(
    win: &WindowState,
    devices: &Rc<Vec<DiskDevice>>,
    jobs: &JobManager,
    trash_full: bool,
    drag: Option<&SidebarDrag>,
) -> View<Message> {
    let key = SidebarKey {
        win_id: win.id,
        active_pane: win.tab().active_pane,
        active_loc: win.pane().location.clone(),
        show_hidden: win.sidebar_show_hidden,
        trash_full,
        prefs_gen: crate::prefs::generation(),
        bookmarks_gen: bookmarks::generation(),
        user_dirs_gen: crate::file_utils::user_dirs_generation(),
        touch: touch_density(),
        drag: drag.cloned(),
        devices: Rc::clone(devices),
    };
    let places = memo(key, build_places).expand();
    let jobs_footer = crate::ui::jobs::jobs_button(jobs).map(|btn| {
        column![
            empty()
                .min_size(0.0, 1.0)
                .background(meridian_toolkit::Paint::Foreground(meridian_style::LINE))
                .expand_width(),
            btn,
        ]
    });
    column![places, ..jobs_footer].into()
}

fn build_places(key: &SidebarKey) -> View<Message> {
    let win_id = key.win_id;
    let active_pane = key.active_pane;
    let active_loc = &key.active_loc;
    let devices = key.devices.as_slice();
    let trash_full = key.trash_full;
    let (hidden, use_tags) = crate::prefs::with_views(|v| (v.hidden_places.clone(), v.use_tags));
    let show_hidden = key.show_hidden;

    let is_hidden = |key: &str| hidden.iter().any(|k| k == key);

    let mut sections: Vec<(View<Message>, Vec<View<Message>>)> = Vec::new();

    let places_sec_hidden = is_hidden("section:places");
    if !places_sec_hidden || show_hidden {
        let mut items = Vec::new();
        let mut add_place = |icon_name: &str, title: String, loc: Location| {
            let key = loc.to_uri();
            let row_hidden = places_sec_hidden || is_hidden(&key);
            if row_hidden && !show_hidden {
                return;
            }
            let chosen = *active_loc == loc;
            let drop_target = loc.as_path().is_some() || loc == Location::Trash;
            let mut item = sidebar_item(
                icon_name,
                title,
                chosen,
                Message::Navigate(win_id, active_pane, loc.clone()),
            )
            .on_middle_press(Message::NewTab(win_id, Some(loc.clone())))
            .on_secondary_press({
                let key = key.clone();
                let loc = loc.clone();
                move |x, y| {
                    Message::OpenSidebarPlaceMenu(Box::new(SidebarMenuTarget {
                        win: win_id,
                        at: (x, y),
                        key: key.clone(),
                        location: Some(loc.clone()),
                        section: "places",
                        is_bookmark: false,
                        device_id: None,
                        is_hidden: row_hidden,
                    }))
                }
            });
            if drop_target {
                let opens = Message::Navigate(win_id, active_pane, loc.clone());
                item = takes_files(item, win_id, loc.clone(), Some(opens));
            }
            if row_hidden {
                item = item.opacity(DISABLED);
            }
            items.push(item.key(key));
        };

        for (icon_name, title, loc) in places(trash_full) {
            add_place(icon_name, title, loc);
        }
        if !items.is_empty() {
            sections.push((sidebar_title(tr!("places")).key("sec-places"), items));
        }
    }

    let bm_sec_hidden = is_hidden("section:bookmarks");
    if !bm_sec_hidden || show_hidden {
        let mut items = Vec::new();
        let mut pinned = Vec::new();
        let mut movable = Vec::new();
        for (icon_name, title, loc, is_bookmark) in bookmarked() {
            let row_key = loc.to_uri();
            let row_hidden = bm_sec_hidden || is_hidden(&row_key);
            if row_hidden && !show_hidden {
                continue;
            }
            if is_bookmark {
                movable.push((icon_name, title, loc, row_key, row_hidden));
            } else {
                pinned.push((icon_name, title, loc, row_key, row_hidden));
            }
        }
        let bookmarks: Rc<[String]> = movable
            .iter()
            .map(|(_, _, _, row_key, _)| row_key.clone())
            .collect();
        let lifted_bm = preview_reorder(
            &mut movable,
            |(_, _, _, row_key, _)| row_key.as_str(),
            key.drag.as_ref(),
            SidebarSection::Bookmarks,
        );
        for (icon_name, title, loc, row_key, row_hidden) in pinned {
            let chosen = *active_loc == loc;
            let drop_target = loc.as_path().is_some() || loc == Location::Trash;
            let mut item = sidebar_item(
                icon_name,
                title,
                chosen,
                Message::Navigate(win_id, active_pane, loc.clone()),
            )
            .on_middle_press(Message::NewTab(win_id, Some(loc.clone())))
            .on_secondary_press({
                let key = row_key.clone();
                let loc = loc.clone();
                move |x, y| {
                    Message::OpenSidebarPlaceMenu(Box::new(SidebarMenuTarget {
                        win: win_id,
                        at: (x, y),
                        key: key.clone(),
                        location: Some(loc.clone()),
                        section: "bookmarks",
                        is_bookmark: false,
                        device_id: None,
                        is_hidden: row_hidden,
                    }))
                }
            });
            if drop_target {
                let opens = Message::Navigate(win_id, active_pane, loc.clone());
                item = takes_files(item, win_id, loc, Some(opens));
            }
            if row_hidden {
                item = item.opacity(DISABLED);
            }
            items.push(item.animate(Spring::SWIFT).key(("bm", row_key)));
        }
        let row_h = density_sized(40.0, 48.0);
        for (at, (icon_name, title, loc, row_key, row_hidden)) in movable.into_iter().enumerate() {
            let lifted = lifted_bm == Some(at);
            let bookmarks = Rc::clone(&bookmarks);
            let anchor = loc.clone();
            let row: View<Message> = if lifted {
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
            } else {
                let chosen = *active_loc == loc;
                let drop_target = loc.as_path().is_some() || loc == Location::Trash;
                let mut item = sidebar_item(
                    icon_name,
                    title.clone(),
                    chosen,
                    Message::Navigate(win_id, active_pane, loc.clone()),
                )
                .on_middle_press(Message::NewTab(win_id, Some(loc.clone())))
                .on_secondary_press({
                    let key = row_key.clone();
                    let loc = loc.clone();
                    move |x, y| {
                        Message::OpenSidebarPlaceMenu(Box::new(SidebarMenuTarget {
                            win: win_id,
                            at: (x, y),
                            key: key.clone(),
                            location: Some(loc.clone()),
                            section: "bookmarks",
                            is_bookmark: true,
                            device_id: None,
                            is_hidden: row_hidden,
                        }))
                    }
                });
                if drop_target {
                    let opens = Message::Navigate(win_id, active_pane, loc.clone());
                    item = takes_files(item, win_id, loc, Some(opens));
                }
                let drag_key = row_key.clone();
                item = item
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
                    });
                if row_hidden {
                    item = item.opacity(DISABLED);
                }
                item.animate(Spring::SWIFT).key(("bm", row_key))
            };
            items.push(row);
        }
        if !items.is_empty() {
            sections.push((sidebar_title(tr!("bookmarks")).key("sec-bookmarks"), items));
        }
    }

    let dev_sec_hidden = is_hidden("section:devices");
    if !dev_sec_hidden || show_hidden {
        let mut items = Vec::new();
        for dev in devices {
            if dev.is_system {
                continue;
            }
            let row_hidden = dev_sec_hidden || is_hidden(&dev.id);
            if row_hidden && !show_hidden {
                continue;
            }
            let loc = dev.mount_point.clone().map(Location::Path);
            let chosen = loc.as_ref().is_some_and(|l| l == active_loc);
            let sym = if dev.is_encrypted && !dev.is_mounted {
                "changes-prevent-symbolic"
            } else if dev.can_eject {
                "drive-removable-media-symbolic"
            } else {
                "drive-harddisk-symbolic"
            };
            let eject = (dev.is_mounted && dev.can_eject).then(|| {
                icon_button("media-eject-symbolic", tr!("eject"))
                    .flat()
                    .small()
                    .on_press(Message::EjectDevice(win_id, Box::new(dev.clone())))
            });
            let row_content = row![
                icon(sym, 16.0).align(Align::Center, Align::Center),
                label(dev.name.clone())
                    .ellipsize()
                    .align(Align::Start, Align::Center)
                    .expand_width(),
                ..eject,
            ]
            .spacing(12.0)
            .margin(Insets::x(14.0));
            let row_content = if chosen {
                row_content.foreground(paint::ACCENT_TEXT)
            } else {
                row_content
            };
            let row_h = density_sized(40.0, 48.0);
            let mut item = overlay![row_content]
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
                .tooltip(dev.tooltip())
                .accessible_name(dev.name.clone());
            if dev.is_mounted
                && let Some(dest) = loc
            {
                let opens = Message::Navigate(win_id, active_pane, dest.clone());
                item = takes_files(item, win_id, dest, Some(opens));
            }
            if chosen {
                item = item.background(meridian_toolkit::Paint::Foreground(0.1));
            }
            if row_hidden || !dev.is_mounted {
                item = item.opacity(DISABLED);
            }
            items.push(item.key(("dev", dev.id.clone())).into());
        }
        if !items.is_empty() {
            sections.push((sidebar_title(tr!("devices")).key("sec-devices"), items));
        }
    }

    if use_tags {
        let tag_sec_hidden = is_hidden("section:tags");
        if !tag_sec_hidden || show_hidden {
            let mut items = Vec::new();
            let mut visible_tags: Vec<(tags::Tag, Location, String, bool)> = tags::all()
                .into_iter()
                .filter_map(|tag| {
                    let loc = Location::Tag(tag.name.clone());
                    let uri = loc.to_uri();
                    let row_hidden = tag_sec_hidden || is_hidden(&uri);
                    if row_hidden && !show_hidden {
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
                key.drag.as_ref(),
                SidebarSection::Tags,
            );
            let row_h = density_sized(40.0, 48.0);
            for (at, (tag, loc, uri, row_hidden)) in visible_tags.into_iter().enumerate() {
                let lifted = lifted_tag == Some(at);
                let chosen = *active_loc == loc;
                let content = tag_content(&tag);
                let content = if chosen {
                    content.foreground(paint::ACCENT_TEXT)
                } else {
                    content
                };
                let content = if lifted {
                    content.opacity(0.0)
                } else {
                    content
                };
                let item = overlay![content]
                    .min_size(0.0, row_h)
                    .radius(8.0)
                    .hover_background(paint::LIST_ROW_HOVER)
                    .pressed_background(paint::LIST_ROW_PRESSED)
                    .color_transition(Spring::QUICK)
                    .on_press(Message::Navigate(win_id, active_pane, loc.clone()))
                    .on_middle_press(Message::NewTab(win_id, Some(loc.clone())))
                    .on_secondary_press({
                        let uri = uri.clone();
                        let loc = loc.clone();
                        move |x, y| {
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
                        }
                    })
                    .accessible_name(tag.name.clone());
                let name = tag.name.clone();
                let drag_name = tag.name.clone();
                let tag_keys = Rc::clone(&tag_keys);
                let dragged = tag.clone();
                let mut item = item
                    .draggable(uri, move |_| {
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
                    .on_drop(move |ev| {
                        let direct = |key: &str, after| match Location::from_uri(key)? {
                            Location::Tag(moved) => {
                                Some(Message::MoveTag(moved, name.clone(), after))
                            }
                            _ => None,
                        };
                        reordering(
                            &ev,
                            &tag_keys,
                            win_id,
                            SidebarSection::Tags,
                            at,
                            lifted,
                            direct,
                        )
                        .or_else(|| {
                            (!lifted)
                                .then(|| match ev.phase {
                                    DropPhase::Over if ev.carried == DragData::Files => {
                                        Some(Message::Noop)
                                    }
                                    DropPhase::Dropped(DropData::Files(uris)) => {
                                        Some(Message::TagFiles(
                                            win_id,
                                            uris.iter()
                                                .filter_map(|uri| path_of_uri(uri))
                                                .collect(),
                                            name.clone(),
                                            true,
                                        ))
                                    }
                                    _ => None,
                                })
                                .flatten()
                        })
                    });
                if lifted {
                    item = item.background(meridian_toolkit::Paint::Foreground(0.04));
                } else if chosen {
                    item = item.background(meridian_toolkit::Paint::Foreground(0.1));
                }
                if row_hidden && !lifted {
                    item = item.opacity(DISABLED);
                }
                items.push(item.animate(Spring::SWIFT).key(("tag", tag.name)).into());
            }
            if !items.is_empty() {
                sections.push((sidebar_title(tr!("tags")).key("sec-tags"), items));
            }
        }
    }

    sidebar(sections)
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
        .into()
}
