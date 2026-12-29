//! File and folder item context menu sections.

use crate::dbus::connect::{self, ConnectDevice};
use crate::disks::DiskDevice;
use crate::entry::FileEntry;
use crate::location::Location;
use crate::tags;
use crate::tr;
use crate::ui::state::Choosing;
use crate::ui::state::Message;
use crate::ui::state::WindowId;
use crate::ui::state::WindowKind;
use crate::ui::state::WindowState;
use meridian_toolkit::MenuItem;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::path::PathBuf;

/// Whether files can be made in or taken out of `dir`.
pub(super) fn writable(dir: &Path) -> bool {
    rustix::fs::access(dir, rustix::fs::Access::WRITE_OK).is_ok()
}

pub(super) fn all_parents_writable(
    paths: &[PathBuf],
    mut check_writable: impl FnMut(&Path) -> bool,
) -> bool {
    let mut checked: HashSet<&Path> = HashSet::new();
    paths.iter().all(|path| {
        path.parent()
            .is_some_and(|dir| !checked.insert(dir) || check_writable(dir))
    })
}

pub(super) fn resolve_selected_entries<'a>(
    visible: &'a [FileEntry],
    paths: &[PathBuf],
) -> Vec<&'a FileEntry> {
    if paths.is_empty() {
        return Vec::new();
    }
    if paths.len() == 1 {
        return visible
            .iter()
            .find(|entry| entry.path == paths[0])
            .into_iter()
            .collect();
    }
    let by_path: HashMap<&Path, &FileEntry> = visible
        .iter()
        .map(|entry| (entry.path.as_path(), entry))
        .collect();
    paths
        .iter()
        .filter_map(|path| by_path.get(path.as_path()).copied())
        .collect()
}

struct ItemMenuCtx<'a> {
    win: &'a WindowState,
    paths: &'a [PathBuf],
    entries: Vec<&'a FileEntry>,
    general: crate::prefs::General,
    all_folders: bool,
    any_folder: bool,
    single_folder: bool,
    in_trash: bool,
    here: Option<&'a Path>,
    searching: bool,
    can_write: bool,
    can_delete: bool,
    in_list: bool,
}

impl<'a> ItemMenuCtx<'a> {
    fn new(win: &'a WindowState, paths: &'a [PathBuf]) -> Self {
        let pane = win.pane();
        let n = paths.len();
        let entries = resolve_selected_entries(pane.visible_entries(), paths);
        let all_folders = n > 0 && entries.len() == n && entries.iter().all(|e| e.is_dir);
        let any_folder = entries.iter().any(|e| e.is_dir);
        let here = pane.location.as_path();
        let searching = pane.search_results.is_some();
        let in_list = searching
            || matches!(
                pane.location,
                Location::Favorites | Location::Recent | Location::Tag(_)
            );
        Self {
            win,
            paths,
            entries,
            general: crate::prefs::general(),
            all_folders,
            any_folder,
            single_folder: n == 1 && all_folders,
            in_trash: pane.location == Location::Trash,
            here,
            searching,
            can_write: here.is_some_and(writable),
            can_delete: all_parents_writable(paths, writable),
            in_list,
        }
    }
}

fn push_folder_open_items(ctx: &ItemMenuCtx<'_>, open: &mut Vec<MenuItem<Message>>) {
    let win_id = ctx.win.id;
    if ctx.all_folders && ctx.general.show_open_new_tab && ctx.win.kind != WindowKind::Desktop {
        open.push(MenuItem::new(
            tr!("open-in-new-tab"),
            Message::OpenInNewTabs(win_id),
        ));
    }
    if ctx.all_folders && ctx.general.show_open_new_window {
        open.push(MenuItem::new(
            tr!("open-in-new-window"),
            Message::OpenInNewWindows(win_id),
        ));
    }
    if ctx.single_folder
        && ctx.entries.first().is_some_and(|e| e.target_uri.is_none())
        && crate::terminal::available()
    {
        open.push(MenuItem::new(
            tr!("open-in-terminal"),
            Message::OpenTerminal(win_id, ctx.paths.first().cloned()),
        ));
    }
}

fn item_open_section(ctx: &ItemMenuCtx<'_>) -> Vec<MenuItem<Message>> {
    let win_id = ctx.win.id;
    let n = ctx.paths.len();
    let mut open = vec![MenuItem::new(tr!("open"), Message::OpenSelected(win_id))];
    if n == 1 && !ctx.any_folder {
        open.push(MenuItem::new(tr!("preview"), Message::OpenPreview(win_id)));
    }
    push_folder_open_items(ctx, &mut open);
    if n == 1 && ctx.in_list && ctx.paths.first().is_some_and(|p| p.parent().is_some()) {
        open.push(MenuItem::new(
            tr!("open-item-location"),
            Message::OpenItemLocation(win_id, false),
        ));
        open.push(MenuItem::new(
            tr!("open-item-location-in-new-tab"),
            Message::OpenItemLocation(win_id, true),
        ));
    }
    if n > 0 && !ctx.any_folder && !ctx.in_trash {
        let mime = ctx
            .entries
            .first()
            .map(|e| e.mime_type.clone())
            .unwrap_or_default();
        open.push(MenuItem::new(
            tr!("open-with-2"),
            Message::OpenWithDialog(win_id, ctx.paths.to_vec(), mime),
        ));
    }
    if let [entry] = ctx.entries.as_slice()
        && crate::disks::is_local_path(&entry.path)
        && (entry.is_launchable_program() || (entry.is_script() && entry.is_executable))
    {
        open.push(MenuItem::new(
            tr!("run-as-a-program"),
            Message::RunSelected(win_id),
        ));
        if ctx.general.manage_appimages && !ctx.in_trash && entry.is_type2_appimage {
            if crate::appimage::is_in_applications_dir(&entry.path) {
                open.push(MenuItem::new(
                    tr!("appimage-settings-menu"),
                    Message::OpenAppImageSettings(win_id, entry.path.clone()),
                ));
            } else {
                open.push(MenuItem::new(
                    tr!("install-to-applications"),
                    Message::InstallAppImage(win_id, entry.path.clone(), false),
                ));
            }
        }
    }
    open
}

fn push_other_pane_transfer_items(ctx: &ItemMenuCtx<'_>, transfer: &mut Vec<MenuItem<Message>>) {
    let tab = ctx.win.tab();
    let other_pane = (tab.panes.len() > 1 && !ctx.win.narrow)
        .then(|| tab.panes.get(1 - tab.active_pane.min(1)))
        .flatten()
        .and_then(|p| p.location.as_path())
        .filter(|dir| writable(dir));
    let Some(other) = other_pane else {
        return;
    };
    let win_id = ctx.win.id;
    transfer.push(MenuItem::new(
        tr!("copy-to-other-pane"),
        Message::TransferToOtherPane(win_id, false),
    ));
    if ctx.can_delete && ctx.here != Some(other) {
        transfer.push(MenuItem::new(
            tr!("move-to-other-pane"),
            Message::TransferToOtherPane(win_id, true),
        ));
    }
}

fn item_transfer_section(ctx: &ItemMenuCtx<'_>) -> Vec<MenuItem<Message>> {
    let win_id = ctx.win.id;
    let n = ctx.paths.len();
    let mut transfer = vec![
        MenuItem::new(tr!("cut"), Message::CutSelected(win_id))
            .enabled(n > 0 && !ctx.in_trash && ctx.can_delete),
        MenuItem::new(tr!("copy-2"), Message::CopySelected(win_id)).enabled(n > 0),
    ];
    if n > 0 && !ctx.in_trash {
        if ctx.general.show_copy_to {
            transfer.push(MenuItem::new(
                tr!("copy-to"),
                Message::OpenFolderChooser(win_id, Choosing::CopyTo),
            ));
        }
        if ctx.can_delete && ctx.general.show_move_to {
            transfer.push(MenuItem::new(
                tr!("move-to"),
                Message::OpenFolderChooser(win_id, Choosing::MoveTo),
            ));
        }
        push_other_pane_transfer_items(ctx, &mut transfer);
    }
    if ctx.single_folder
        && !ctx.in_trash
        && let Some(folder) = ctx.paths.first().filter(|p| writable(p))
    {
        transfer.push(MenuItem::new(
            tr!("paste-into-folder"),
            Message::PasteInto(win_id, folder.clone()),
        ));
    }
    if n > 0 && ctx.can_write && ctx.general.show_create_link {
        transfer.push(MenuItem::new(
            tr!("create-link"),
            Message::CreateLink(win_id),
        ));
    }
    transfer
}

fn item_make_section(ctx: &ItemMenuCtx<'_>) -> Vec<MenuItem<Message>> {
    let win_id = ctx.win.id;
    let n = ctx.paths.len();
    let archives = n > 0
        && ctx.entries.len() == n
        && ctx
            .entries
            .iter()
            .all(|e| crate::ops::archive::is_archive(&e.mime_type));
    let mut make = Vec::new();
    if archives && ctx.can_write {
        make.push(MenuItem::new(
            tr!("extract-here"),
            Message::ExtractSelected(win_id),
        ));
    }
    if archives {
        make.push(MenuItem::new(
            tr!("extract-to"),
            Message::OpenFolderChooser(win_id, Choosing::ExtractTo),
        ));
    }
    if n > 1 && ctx.can_write && ctx.can_delete && !ctx.searching {
        make.push(MenuItem::new(
            tr!("new-folder-with-selection"),
            Message::OpenNewFolderWithSelection(win_id),
        ));
    }
    if n > 0 && ctx.can_write {
        make.push(MenuItem::new(
            tr!("compress-2"),
            Message::OpenCompress(win_id),
        ));
    }
    make
}

fn sendable_local_paths(ctx: &ItemMenuCtx<'_>) -> Vec<PathBuf> {
    if ctx.paths.is_empty()
        || matches!(
            ctx.win.pane().location,
            Location::Trash
                | Location::Computer
                | Location::Network
                | Location::RemoteHost(_)
                | Location::Remote(_)
        )
    {
        return Vec::new();
    }
    let entries_by_path: HashMap<&Path, &FileEntry> = ctx
        .entries
        .iter()
        .map(|entry| (entry.path.as_path(), *entry))
        .collect();
    let checker = crate::disks::LocalPathChecker::new();
    let candidates = ctx.paths.iter().filter_map(|path| {
        if let Some(entry) = entries_by_path.get(path.as_path())
            && (entry.target_uri.is_some()
                || entry.trash_original.is_some()
                || entry.trash_info.is_some()
                || entry.is_broken_symlink)
        {
            return None;
        }
        Some(path.as_path())
    });
    connect::filter_local_paths(candidates, |path| checker.is_local(path))
}

fn item_send_section(
    ctx: &ItemMenuCtx<'_>,
    connect_devices: &[ConnectDevice],
) -> Vec<MenuItem<Message>> {
    if connect_devices.is_empty() {
        return Vec::new();
    }
    let send_paths = sendable_local_paths(ctx);
    if send_paths.is_empty() {
        return Vec::new();
    }
    let win_id = ctx.win.id;
    let peers: Vec<MenuItem<Message>> = connect_devices
        .iter()
        .map(|device| {
            MenuItem::new(
                device.menu_label(),
                Message::SendToDevice {
                    win: win_id,
                    device_id: device.id.clone(),
                    device_name: device.name.clone(),
                    paths: send_paths.clone(),
                },
            )
        })
        .collect();
    vec![MenuItem::submenu(tr!("send-to-device"), vec![peers])]
}

fn item_drop_ins_section(ctx: &ItemMenuCtx<'_>) -> Vec<MenuItem<Message>> {
    if ctx.in_trash {
        return Vec::new();
    }
    let mimes: Vec<String> = ctx.entries.iter().map(|e| e.mime_type.clone()).collect();
    let make_item = |act: meridian_desktop::DesktopEntry| {
        MenuItem::new(
            act.name(),
            Message::RunDropIn(ctx.win.id, Box::new(act), ctx.paths.to_vec()),
        )
    };
    crate::drop_ins::group_entries(crate::drop_ins::for_selection(&mimes))
        .into_iter()
        .map(|group| match group {
            crate::drop_ins::MenuGroup::Item(act) => make_item(act),
            crate::drop_ins::MenuGroup::Submenu { label, entries } => MenuItem::submenu(
                label,
                vec![entries.into_iter().map(&make_item).collect::<Vec<_>>()],
            ),
        })
        .collect()
}

fn item_favorites_section(ctx: &ItemMenuCtx<'_>) -> Vec<MenuItem<Message>> {
    let win_id = ctx.win.id;
    let n = ctx.paths.len();
    let (any_starred, any_unstarred) = crate::starred::selection_flags(ctx.paths);
    let mut favorites = Vec::new();
    if !ctx.in_trash && any_unstarred {
        favorites.push(MenuItem::new(
            tr!("add-to-favorites"),
            Message::SetStarred(win_id, ctx.paths.to_vec(), true),
        ));
    }
    if any_starred {
        favorites.push(MenuItem::new(
            tr!("remove-from-favorites"),
            Message::SetStarred(win_id, ctx.paths.to_vec(), false),
        ));
    }
    if n > 0 && !ctx.in_trash && tags::enabled() {
        let tag_items: Vec<MenuItem<Message>> = tags::all()
            .into_iter()
            .map(|t| {
                let all =
                    !ctx.entries.is_empty() && ctx.entries.iter().all(|e| e.tags.contains(&t.name));
                MenuItem::new(
                    t.name.clone(),
                    Message::TagFiles(win_id, ctx.paths.to_vec(), t.name, !all),
                )
                .swatch(tags::rgba(&t.color))
                .checked(all)
            })
            .collect();
        favorites.push(MenuItem::submenu(tr!("tags"), vec![tag_items]));
    }
    favorites
}

fn item_remove_section(ctx: &ItemMenuCtx<'_>) -> Vec<MenuItem<Message>> {
    let win_id = ctx.win.id;
    let n = ctx.paths.len();
    let mut remove = Vec::new();
    if ctx.in_trash && n > 0 && ctx.entries.iter().all(|e| e.trash_original.is_some()) {
        remove.push(MenuItem::new(
            tr!("restore-from-trash"),
            Message::RestoreSelected(win_id),
        ));
    }
    remove.push(
        MenuItem::new(tr!("rename-2"), Message::OpenRename(win_id))
            .enabled(n > 0 && !ctx.in_trash && ctx.can_delete),
    );
    let managed_only = n > 0
        && !ctx.in_trash
        && ctx
            .paths
            .iter()
            .all(|path| crate::disks::is_managed_path(path));
    if !managed_only {
        remove.push(
            MenuItem::new(tr!("move-to-trash"), Message::TrashSelected(win_id))
                .enabled(n > 0 && !ctx.in_trash && ctx.can_delete),
        );
    }
    if ctx.general.manage_appimages
        && !ctx.in_trash
        && let [entry] = ctx.entries.as_slice()
        && entry.is_type2_appimage
        && crate::appimage::is_in_applications_dir(&entry.path)
    {
        remove.push(
            MenuItem::new(
                tr!("uninstall-appimage-menu"),
                Message::AskUninstallAppImage(
                    win_id,
                    entry.path.clone(),
                    entry.display_name.clone(),
                ),
            )
            .destructive(),
        );
    }
    if n > 0
        && ctx.can_delete
        && !ctx.in_trash
        && (managed_only || ctx.general.show_delete_permanently)
    {
        remove.push(
            MenuItem::new(
                tr!("delete-permanently-3"),
                Message::AskDeleteSelected(win_id),
            )
            .destructive(),
        );
    }
    if n > 0 && ctx.can_delete && ctx.in_trash {
        remove.push(
            MenuItem::new(tr!("delete-from-trash"), Message::AskDeleteSelected(win_id))
                .destructive(),
        );
    }
    remove
}

pub(super) fn unmount_action_label(device: &DiskDevice) -> String {
    if device.group == crate::disks::DeviceGroup::Network {
        tr!("disconnect")
    } else if (device.can_safely_remove() && !device.has_active_siblings)
        || (device.object_path.is_none() && device.can_eject)
    {
        tr!("eject")
    } else {
        tr!("unmount")
    }
}

pub(super) fn push_lock_device_item(
    items: &mut Vec<MenuItem<Message>>,
    win_id: WindowId,
    device: &DiskDevice,
) {
    if device.can_lock() {
        items.push(MenuItem::new(
            tr!("lock"),
            Message::LockDevice(win_id, Box::new(device.clone())),
        ));
    }
}

fn item_device_section(
    win_id: WindowId,
    paths: &[PathBuf],
    devices: &[DiskDevice],
) -> Vec<MenuItem<Message>> {
    // A drive listed in the folder can be sent away from here as from the sidebar; one
    // that takes its medium back is ejected, the rest unmounted.
    let [path] = paths else {
        return Vec::new();
    };
    let Some(dev) = devices
        .iter()
        .find(|d| d.is_mounted && !d.is_system && d.mount_point.as_ref() == Some(path))
    else {
        return Vec::new();
    };
    let mut items = Vec::new();
    push_lock_device_item(&mut items, win_id, dev);
    items.push(MenuItem::new(
        unmount_action_label(dev),
        Message::EjectDevice(win_id, Box::new(dev.clone())),
    ));
    items
}

/// The menu of the items at `paths`, the selection: each entry where it can do something
/// with all of them.
pub(in crate::ui) fn item_menu(
    win: &WindowState,
    paths: &[PathBuf],
    devices: &[DiskDevice],
    connect_devices: &[ConnectDevice],
    by_finger: bool,
) -> Vec<Vec<MenuItem<Message>>> {
    let ctx = ItemMenuCtx::new(win, paths);
    let properties = vec![MenuItem::new(
        tr!("properties"),
        Message::OpenProperties(
            win.id,
            (ctx.entries.len() == 1).then(|| Box::new(ctx.entries[0].clone())),
        ),
    )];
    let select = if by_finger
        && !paths.is_empty()
        && !win.pane().selection_mode
        && win.pane().supports_selection_mode()
        && win.kind != WindowKind::Desktop
    {
        vec![MenuItem::new(
            tr!("select"),
            Message::EnterSelectionMode(win.id),
        )]
    } else {
        Vec::new()
    };
    vec![
        item_open_section(&ctx),
        select,
        item_transfer_section(&ctx),
        item_make_section(&ctx),
        item_send_section(&ctx, connect_devices),
        item_drop_ins_section(&ctx),
        item_favorites_section(&ctx),
        item_remove_section(&ctx),
        item_device_section(win.id, paths, devices),
        properties,
    ]
}
