//! Background, sidebar, breadcrumb, tab, desktop, and Computer context menus.

use super::item_menu::item_menu;
use super::item_menu::push_lock_device_item;
use super::item_menu::unmount_action_label;
use super::item_menu::writable;
use super::preferences::DESKTOP_PREFERENCES;
use crate::dbus::connect::ConnectDevice;
use crate::disks::DiskDevice;
use crate::enums::Arrangement;
use crate::enums::SortKey;
use crate::location::Location;
use crate::tags;
use crate::tr;
use crate::ui::state::ContextMenu;
use crate::ui::state::DropChoice;
use crate::ui::state::Message;
use crate::ui::state::NamedPlace;
use crate::ui::state::WindowId;
use crate::ui::state::WindowKind;
use crate::ui::state::WindowState;
use meridian_toolkit::MenuItem;
use meridian_toolkit::View;
use meridian_toolkit::menu;
use meridian_toolkit::menu_at;
use std::path::Path;
use std::path::PathBuf;

fn desktop_arrange_menu(win_id: WindowId) -> Vec<MenuItem<Message>> {
    let prefs = crate::prefs::desktop();
    let arrange_items: Vec<_> = [
        (tr!("in-a-grid"), Arrangement::Grid),
        (tr!("by-sort-order"), Arrangement::Auto),
        (tr!("anywhere"), Arrangement::Free),
    ]
    .into_iter()
    .map(|(label, arrangement)| {
        MenuItem::new(label, Message::SetDesktopArrangement(win_id, arrangement))
            .checked(prefs.arrangement == arrangement)
    })
    .collect();
    let sort_keys = [
        (tr!("name"), SortKey::Name),
        (tr!("size"), SortKey::Size),
        (tr!("type"), SortKey::Type),
        (tr!("modified"), SortKey::Modified),
    ]
    .into_iter()
    .map(|(label, key)| {
        MenuItem::new(label, Message::SetDesktopSort(win_id, key)).checked(prefs.sort_key == key)
    })
    .collect();
    let sort_order = vec![
        MenuItem::new(
            tr!("reversed-order"),
            Message::ToggleDesktopSortReversed(win_id),
        )
        .checked(prefs.sort_reversed),
    ];
    let mut arrange = vec![
        MenuItem::submenu(tr!("arrange-icons"), vec![arrange_items]),
        MenuItem::submenu(tr!("sort-by"), vec![sort_keys, sort_order]),
    ];
    if prefs.arrangement != Arrangement::Auto {
        arrange.push(MenuItem::new(
            tr!("sort-now"),
            Message::SortDesktopNow(win_id),
        ));
    }
    arrange
}

/// The menu of the empty desktop: what is made and pasted there, how its
/// icons are arranged and sorted, a terminal there and its settings.
fn desktop_background_menu(win: &WindowState, dir: Option<&Path>) -> Vec<Vec<MenuItem<Message>>> {
    let win_id = win.id;
    let mut groups = background_menu(win, dir);
    groups.truncate(3);
    let terminal = groups.pop().unwrap_or_default();
    groups.push(desktop_arrange_menu(win_id));
    groups.push(terminal);
    groups.push(vec![MenuItem::new(
        tr!("desktop-settings"),
        Message::OpenPreferencesAt(win_id, DESKTOP_PREFERENCES),
    )]);
    let drop_ins: Vec<MenuItem<Message>> =
        crate::drop_ins::menu_entries(crate::drop_ins::DESKTOP_MENU)
            .into_iter()
            .map(|act| {
                MenuItem::new(
                    act.name(),
                    Message::RunDropIn(win_id, Box::new(act), Vec::new()),
                )
            })
            .collect();
    if !drop_ins.is_empty() {
        groups.push(drop_ins);
    }
    groups
}

/// The menu of the folder `dir` on screen, opened where no item is.
fn background_menu(win: &WindowState, dir: Option<&Path>) -> Vec<Vec<MenuItem<Message>>> {
    let win_id = win.id;
    let pane = win.pane();
    let in_trash = pane.location == Location::Trash;
    let can_write = dir.is_some_and(writable);

    let mut new = Vec::new();
    if can_write {
        new.push(MenuItem::new(
            tr!("new-folder-2"),
            Message::OpenNewFolder(win_id),
        ));
        // A single entry while the templates folder is empty, the menu of what is in it
        // where it is not.
        let templates = crate::templates::list();
        new.push(if templates.is_empty() {
            MenuItem::new(tr!("new-document"), Message::OpenNewFile(win_id))
        } else {
            let tpl_items: Vec<MenuItem<Message>> = templates
                .into_iter()
                .map(|tpl| MenuItem::new(tpl.label, Message::CreateFromTemplate(win_id, tpl.path)))
                .collect();
            let empty = vec![MenuItem::new(
                tr!("empty-document"),
                Message::OpenNewFile(win_id),
            )];
            MenuItem::submenu(tr!("new-document-2"), vec![tpl_items, empty])
        });
    }
    let mut edit = vec![MenuItem::new(tr!("paste"), Message::Paste(win_id)).enabled(can_write)];
    if can_write {
        edit.push(MenuItem::new(
            tr!("paste-as-link"),
            Message::PasteLinks(win_id),
        ));
    }
    edit.push(MenuItem::new(tr!("select-all"), Message::SelectAll(win_id)));
    let mut folder = Vec::new();
    if let Some(dir) = dir
        && crate::terminal::available()
    {
        folder.push(MenuItem::new(
            tr!("open-in-terminal"),
            Message::OpenTerminal(win_id, Some(dir.to_path_buf())),
        ));
    }
    let mut bookmark = Vec::new();
    if dir.is_some() && !crate::bookmarks::contains(&pane.location) {
        bookmark.push(MenuItem::new(
            tr!("add-to-bookmarks"),
            Message::AddBookmark(win_id, pane.location.clone()),
        ));
    }
    let mut last = Vec::new();
    if in_trash && !pane.entries.is_empty() {
        last.push(MenuItem::new(tr!("empty-trash"), Message::AskEmptyTrash(win_id)).destructive());
    }
    if pane.location != Location::Computer {
        last.push(MenuItem::new(
            tr!("properties"),
            Message::OpenProperties(win_id, None),
        ));
    }
    vec![new, edit, folder, bookmark, last]
}

fn tag_place_menu_items(
    win_id: WindowId,
    tag: &str,
    naming: &mut Vec<MenuItem<Message>>,
    making: &mut Vec<MenuItem<Message>>,
) {
    let current = tags::color_of(tag).unwrap_or_default();
    let named: Vec<MenuItem<Message>> = tags::COLORS
        .iter()
        .map(|&color| {
            MenuItem::new(
                tags::color_name(color),
                Message::SetTagColour(win_id, tag.to_owned(), color.to_owned()),
            )
            .swatch(tags::rgba(color))
            .checked(current == color)
        })
        .collect();
    let is_custom = tags::is_custom(&current);
    let custom_item = MenuItem::new(
        tr!("custom-2"),
        Message::OpenTagColour(win_id, Some(tag.to_owned())),
    )
    .checked(is_custom);
    let custom_item = if is_custom {
        custom_item.swatch(tags::rgba(&current))
    } else {
        custom_item
    };
    naming.push(MenuItem::submenu(
        tr!("tag-colour"),
        vec![named, vec![custom_item]],
    ));
    naming.push(MenuItem::new(
        tr!("rename-2"),
        Message::OpenRenamePlace(win_id, NamedPlace::Tag(tag.to_owned())),
    ));
    naming.push(
        MenuItem::new(
            tr!("remove-2"),
            Message::AskRemoveTag(win_id, tag.to_owned()),
        )
        .destructive(),
    );
    if tags::all().len() < tags::MAX {
        making.push(MenuItem::new(tr!("new-tag-2"), Message::OpenNewTag(win_id)));
    }
}

fn sidebar_device_menu_items(
    win_id: WindowId,
    device: &DiskDevice,
    items: &mut Vec<MenuItem<Message>>,
    naming: &mut Vec<MenuItem<Message>>,
) {
    if !device.is_mounted {
        let label = if device.is_encrypted {
            tr!("unlock")
        } else if device.is_saved_server {
            tr!("connect")
        } else {
            tr!("mount")
        };
        items.push(MenuItem::new(
            label,
            Message::ActivateDevice(win_id, Box::new(device.clone())),
        ));
        push_lock_device_item(naming, win_id, device);
        if device.can_safely_remove() && !device.has_active_siblings {
            naming.push(MenuItem::new(
                tr!("eject"),
                Message::EjectDevice(win_id, Box::new(device.clone())),
            ));
        }
        if device.is_saved_server
            && let Some(uri) = &device.remote_uri
        {
            naming.push(
                MenuItem::new(
                    tr!("forget-server"),
                    Message::ForgetServer(win_id, uri.clone()),
                )
                .destructive(),
            );
        }
    } else if !device.is_system {
        push_lock_device_item(naming, win_id, device);
        naming.push(MenuItem::new(
            unmount_action_label(device),
            Message::EjectDevice(win_id, Box::new(device.clone())),
        ));
    }
}

pub(in crate::ui) fn sidebar_place_menu(
    win: &WindowState,
    key: &str,
    location: Option<&Location>,
    device: Option<&DiskDevice>,
    is_bookmark: bool,
    is_hidden: bool,
    trash_full: bool,
) -> Vec<Vec<MenuItem<Message>>> {
    let win_id = win.id;
    let mut items = Vec::new();
    let mut naming = Vec::new();
    let mut making = Vec::new();
    if let Some(loc) = location {
        items.push(MenuItem::new(
            tr!("open-in-new-tab"),
            Message::NewTab(win_id, Some(loc.clone())),
        ));
        items.push(MenuItem::new(
            tr!("open-in-new-window"),
            Message::NewWindow(Some(loc.clone())),
        ));
        if is_bookmark {
            naming.push(MenuItem::new(
                tr!("rename-2"),
                Message::OpenRenamePlace(win_id, NamedPlace::Bookmark(loc.clone())),
            ));
            naming.push(MenuItem::new(
                tr!("remove-bookmark"),
                Message::RemoveBookmark(win_id, loc.clone()),
            ));
        }
        if let Location::Tag(tag) = loc {
            tag_place_menu_items(win_id, tag, &mut naming, &mut making);
        }
        if loc == &Location::Trash && trash_full {
            naming.push(
                MenuItem::new(tr!("empty-trash"), Message::AskEmptyTrash(win_id)).destructive(),
            );
        }
    }
    if let Some(device) = device {
        sidebar_device_menu_items(win_id, device, &mut items, &mut naming);
    }
    let visibility = vec![
        MenuItem::new(
            if is_hidden {
                tr!("show-in-sidebar")
            } else {
                tr!("hide-from-sidebar")
            },
            Message::HideSidebarPlace(win_id, key.to_owned(), !is_hidden),
        ),
        MenuItem::new(
            tr!("show-hidden-places"),
            Message::ToggleSidebarShowHidden(win_id),
        )
        .checked(win.sidebar_show_hidden),
    ];
    vec![items, naming, making, visibility]
}

fn crumb_menu(win_id: WindowId, location: &Location) -> Vec<Vec<MenuItem<Message>>> {
    let opening = vec![
        MenuItem::new(
            tr!("open-in-new-tab"),
            Message::NewTab(win_id, Some(location.clone())),
        ),
        MenuItem::new(
            tr!("open-in-new-window"),
            Message::NewWindow(Some(location.clone())),
        ),
    ];
    let mut keeping = Vec::new();
    if location.as_path().is_some() && !crate::bookmarks::contains(location) {
        keeping.push(MenuItem::new(
            tr!("add-to-bookmarks"),
            Message::AddBookmark(win_id, location.clone()),
        ));
    }
    keeping.push(MenuItem::new(
        tr!("copy-location"),
        Message::CopyLocation(win_id, location.clone()),
    ));
    let properties = location
        .as_path()
        .map(|path| {
            vec![MenuItem::new(
                tr!("properties"),
                Message::OpenPropertiesForPath(win_id, path.to_path_buf()),
            )]
        })
        .unwrap_or_default();
    vec![opening, keeping, properties]
}

fn tab_context_menu(win: &WindowState, index: usize) -> Vec<Vec<MenuItem<Message>>> {
    let (win_id, count) = (win.id, win.tabs.len());
    let moving = vec![
        MenuItem::new(tr!("move-tab-left"), Message::MoveTab(win_id, index, false))
            .enabled(index > 0),
        MenuItem::new(tr!("move-tab-right"), Message::MoveTab(win_id, index, true))
            .enabled(index + 1 < count),
        MenuItem::new(
            tr!("move-tab-to-new-window"),
            Message::MoveTabToNewWindow(win_id, index),
        )
        .enabled(count > 1),
    ];
    let closing = vec![
        MenuItem::new(
            tr!("close-other-tabs"),
            Message::CloseOtherTabs(win_id, index),
        )
        .enabled(count > 1),
        MenuItem::new(tr!("close-tab"), Message::CloseTab(win_id, index)),
    ];
    vec![moving, closing]
}

fn drop_context_menu(
    win_id: WindowId,
    dest: &Path,
    sources: &[PathBuf],
    movable: bool,
) -> Vec<Vec<MenuItem<Message>>> {
    let choose = |choice| Message::DropAs(win_id, dest.to_path_buf(), sources.to_vec(), choice);
    let items = [
        Some(MenuItem::new(tr!("copy-here"), choose(DropChoice::Copy))),
        movable.then(|| MenuItem::new(tr!("move-here"), choose(DropChoice::Move))),
        Some(MenuItem::new(tr!("link-here"), choose(DropChoice::Link))),
    ]
    .into_iter()
    .flatten()
    .collect();
    vec![items]
}

pub(in crate::ui) fn desktop_place_menu(
    win_id: WindowId,
    special: &crate::desktop::specials::SpecialItem,
    devices: &[DiskDevice],
    trash_full: bool,
) -> Vec<Vec<MenuItem<Message>>> {
    if let Some(device) = special
        .device_id
        .as_ref()
        .and_then(|id| devices.iter().find(|device| &device.id == id))
    {
        return desktop_drive_menu(win_id, &special.id, device);
    }
    let mut items = vec![MenuItem::new(
        tr!("open"),
        Message::DesktopOpenSpecial(win_id, special.id.clone()),
    )];
    if special.location == Some(Location::Trash) && trash_full {
        items.push(MenuItem::new(tr!("empty-trash"), Message::AskEmptyTrash(win_id)).destructive());
    }
    vec![items]
}

fn desktop_drive_menu(
    win_id: WindowId,
    special_id: &str,
    device: &DiskDevice,
) -> Vec<Vec<MenuItem<Message>>> {
    let can_eject_drive = device.can_safely_remove() && !device.has_active_siblings;
    let mut items = Vec::new();
    if device.is_mounted {
        items.push(MenuItem::new(
            tr!("open"),
            Message::DesktopOpenSpecial(win_id, special_id.to_owned()),
        ));
        push_lock_device_item(&mut items, win_id, device);
        if !device.is_system {
            items.push(MenuItem::new(
                unmount_action_label(device),
                Message::EjectDevice(win_id, Box::new(device.clone())),
            ));
        }
    } else {
        let (label, msg) = if device.is_encrypted {
            (
                tr!("unlock"),
                Message::ActivateDevice(win_id, Box::new(device.clone())),
            )
        } else if device.object_path.is_some() {
            (
                tr!("mount"),
                Message::DesktopMountDevice(win_id, Box::new(device.clone()), false),
            )
        } else {
            (
                tr!("mount"),
                Message::DesktopOpenSpecial(win_id, special_id.to_owned()),
            )
        };
        items.push(MenuItem::new(label, msg));
        push_lock_device_item(&mut items, win_id, device);
        if can_eject_drive {
            items.push(MenuItem::new(
                tr!("eject"),
                Message::EjectDevice(win_id, Box::new(device.clone())),
            ));
        }
    }
    vec![items]
}

pub(in crate::ui) fn computer_tile_menu(
    win_id: WindowId,
    device: &DiskDevice,
    is_hidden: bool,
) -> Vec<Vec<MenuItem<Message>>> {
    let mut primary = vec![MenuItem::new(
        if device.is_mounted {
            tr!("open")
        } else if device.is_encrypted {
            tr!("unlock")
        } else if device.is_saved_server {
            tr!("connect")
        } else {
            tr!("mount")
        },
        Message::ActivateDevice(win_id, Box::new(device.clone())),
    )];
    if device.is_mounted
        && let Some(mp) = &device.mount_point
    {
        let loc = Location::Path(mp.clone());
        primary.push(MenuItem::new(
            tr!("open-in-new-tab"),
            Message::NewTab(win_id, Some(loc.clone())),
        ));
        primary.push(MenuItem::new(
            tr!("open-in-new-window"),
            Message::NewWindow(Some(loc)),
        ));
    }
    push_lock_device_item(&mut primary, win_id, device);
    if device.is_mounted && device.can_eject {
        primary.push(MenuItem::new(
            unmount_action_label(device),
            Message::EjectDevice(win_id, Box::new(device.clone())),
        ));
    } else if !device.is_mounted && device.can_safely_remove() && !device.has_active_siblings {
        primary.push(MenuItem::new(
            tr!("eject"),
            Message::EjectDevice(win_id, Box::new(device.clone())),
        ));
    }
    if device.is_saved_server
        && let Some(uri) = &device.remote_uri
    {
        primary.push(
            MenuItem::new(
                tr!("forget-server"),
                Message::ForgetServer(win_id, uri.clone()),
            )
            .destructive(),
        );
    }
    let visibility = vec![MenuItem::new(
        if is_hidden {
            tr!("show-on-computer-page")
        } else {
            tr!("hide-from-computer-page")
        },
        Message::HideComputerPlace(win_id, device.id.clone(), !is_hidden),
    )];
    vec![primary, visibility]
}

fn sidebar_empty_menu(win: &WindowState) -> Vec<Vec<MenuItem<Message>>> {
    vec![vec![
        MenuItem::new(
            tr!("show-hidden-places"),
            Message::ToggleSidebarShowHidden(win.id),
        )
        .checked(win.sidebar_show_hidden),
    ]]
}

fn context_menu_sections(
    win: &WindowState,
    ctx: &ContextMenu,
    devices: &[DiskDevice],
    connect_devices: &[ConnectDevice],
    trash_full: bool,
) -> ((f32, f32), Vec<Vec<MenuItem<Message>>>) {
    let win_id = win.id;
    match ctx {
        ContextMenu::Item {
            at,
            paths,
            by_finger,
        } => (
            *at,
            item_menu(win, paths, devices, connect_devices, *by_finger),
        ),
        ContextMenu::Background { at, dir } if win.kind == WindowKind::Desktop => {
            (*at, desktop_background_menu(win, dir.as_deref()))
        }
        ContextMenu::Background { at, dir } => (*at, background_menu(win, dir.as_deref())),
        ContextMenu::SidebarPlace {
            at,
            key,
            location,
            is_bookmark,
            device_id,
            is_hidden,
            ..
        } => {
            let device = device_id
                .as_deref()
                .and_then(|id| devices.iter().find(|dev| dev.id == id));
            (
                *at,
                sidebar_place_menu(
                    win,
                    key,
                    location.as_ref(),
                    device,
                    *is_bookmark,
                    *is_hidden,
                    trash_full,
                ),
            )
        }
        ContextMenu::Crumb { at, location } => (*at, crumb_menu(win_id, location)),
        ContextMenu::Tab { at, index } => (*at, tab_context_menu(win, *index)),
        ContextMenu::Drop {
            at,
            dest,
            sources,
            movable,
            ..
        } => (*at, drop_context_menu(win_id, dest, sources, *movable)),
        ContextMenu::SidebarEmpty { at } => (*at, sidebar_empty_menu(win)),
        ContextMenu::DesktopPlace { at, special } => (
            *at,
            desktop_place_menu(win_id, special, devices, trash_full),
        ),
        ContextMenu::ComputerTile {
            at,
            device,
            is_hidden,
        } => (*at, computer_tile_menu(win_id, device, *is_hidden)),
    }
}

pub(super) fn build_context_menu(
    win: &WindowState,
    ctx: &ContextMenu,
    devices: &[DiskDevice],
    connect_devices: &[ConnectDevice],
    trash_full: bool,
) -> View<Message> {
    let (at, sections) = context_menu_sections(win, ctx, devices, connect_devices, trash_full);
    menu_at(at, true, menu(sections), Message::DismissMenu(win.id))
}
