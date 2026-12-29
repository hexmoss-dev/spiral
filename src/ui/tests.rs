use super::*;

pub(super) use std::fs;
pub(super) use std::path::Path;

pub(super) use meridian_desktop::exec::uri_of_path;

pub(super) use crate::entry::{self, FileEntry};
pub(super) use crate::enums::{SortKey, ViewMode};
pub(super) use crate::ui::state::{
    BandPick, ContextMenu, DragStep, DropChoice, NamedPlace, Pasting, SidebarSection,
    StripMenuTarget, TabState, WindowDialog,
};

mod appimage;
mod connect;
mod desktop;
mod devices_and_vfs;
mod dialogs_and_prefs;
mod file_actions;
mod launch_and_lifecycle;
mod preview;
mod search_and_navigation;
mod tabs;
mod toolbar_layout;
mod views_and_selection;

fn chosen(driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>) -> Vec<usize> {
    driver.with(|app| app.windows[0].pane().selection.chosen().collect())
}

/// A driver over a folder holding `names`, its files read.
fn driven(
    dir: &Path,
    names: &[&str],
) -> (meridian_toolkit::testing::AppDriver<SpiralApp>, WindowId) {
    for name in names {
        fs::write(dir.join(name), "").unwrap();
    }
    let root = dir.to_path_buf();
    let mut driver = meridian_toolkit::testing::AppDriver::new(move |sender| {
        SpiralApp::for_test(sender, Location::Path(root))
    });
    let wid = driver.with(|app| app.windows[0].id);
    let listing = crate::folder::load(
        &Location::Path(dir.to_path_buf()),
        false,
        SortKey::Name,
        false,
    );
    let generation = driver.with(|app| app.windows[0].pane().load_gen);
    driver.send(Message::FolderLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation,
        entries: listing.entries,
        error: None,
        finished: true,
    });
    (driver, wid)
}

/// As `driven`, running `SpiralApp` as a `Component` (for desktop surfaces) with `setup`.
fn driven_as(
    dir: &Path,
    names: &[&str],
    setup: impl FnOnce(&mut SpiralApp) + 'static,
) -> (meridian_toolkit::testing::Driver<SpiralApp>, WindowId) {
    for name in names {
        fs::write(dir.join(name), "").unwrap();
    }
    let root = dir.to_path_buf();
    let mut driver = meridian_toolkit::testing::Driver::new(move |sender| {
        let mut app = SpiralApp::for_test(sender, Location::Path(root));
        setup(&mut app);
        app
    });
    let wid = driver.with(|app| app.windows[0].id);
    let listing = crate::folder::load(
        &Location::Path(dir.to_path_buf()),
        false,
        SortKey::Name,
        false,
    );
    let generation = driver.with(|app| app.windows[0].pane().load_gen);
    driver.send(Message::FolderLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation,
        entries: listing.entries,
        error: None,
        finished: true,
    });
    (driver, wid)
}

fn driven_sized(
    dir: &Path,
    count: usize,
    width: f32,
    height: f32,
) -> (meridian_toolkit::testing::AppDriver<SpiralApp>, WindowId) {
    for i in 0..count {
        fs::write(dir.join(format!("item_{i:02}.txt")), "x").unwrap();
    }
    let root = dir.to_path_buf();
    let mut driver = meridian_toolkit::testing::AppDriver::with_size(width, height, |sender| {
        let mut app = SpiralApp::for_test(sender, Location::Path(root));
        let pane = app.windows[0].pane_mut();
        pane.view_mode = ViewMode::Grid;
        pane.grid_zoom = 64;
        app
    });
    let wid = driver.with(|app| app.windows[0].id);
    load_pane_sync(&mut driver, wid, 0, 0, &Location::Path(dir.to_path_buf()));
    (driver, wid)
}

fn load_pane_sync(
    driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>,
    wid: WindowId,
    tab: usize,
    pane: usize,
    loc: &Location,
) {
    let listing = crate::folder::load(loc, false, SortKey::Name, false);
    let generation = driver.with(|app| app.win(wid).unwrap().tabs[tab].panes[pane].load_gen);
    driver.send(Message::FolderLoaded {
        win: wid,
        tab,
        pane,
        generation,
        entries: listing.entries,
        error: None,
        finished: true,
    });
}

fn menu_labels(sections: Vec<Vec<meridian_toolkit::MenuItem<Message>>>) -> Vec<String> {
    sections
        .into_iter()
        .flatten()
        .map(|item| item.label().to_owned())
        .collect()
}

fn select_first_two(
    driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>,
    wid: WindowId,
    pane_idx: usize,
) {
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    driver.send(Message::ClearSelection(wid));
    driver.send(Message::ItemClick(wid, pane_idx, 0, ctrl));
    driver.send(Message::ItemClick(wid, pane_idx, 1, ctrl));
}

fn test_luks_device(id: &str, mounted: bool, locked: bool, is_system: bool) -> DiskDevice {
    DiskDevice {
        id: id.to_owned(),
        object_path: Some(format!("/org/freedesktop/UDisks2/block_devices/{id}")),
        drive_path: Some("/org/freedesktop/UDisks2/drives/usb".to_owned()),
        encrypted_path: Some("/org/freedesktop/UDisks2/block_devices/sdb1".to_owned()),
        name: id.to_owned(),
        mount_point: mounted.then(|| PathBuf::from(format!("/run/media/ada/{id}"))),
        device_path: Some(format!("/dev/{id}")),
        fs_type: "ext4".into(),
        icon_name: if locked {
            "drive-harddisk-encrypted".into()
        } else {
            "drive-removable-media".into()
        },
        group: crate::disks::DeviceGroup::Removable,
        is_system,
        is_mounted: mounted,
        is_encrypted: locked,
        can_eject: true,
        ejectable: false,
        can_power_off: true,
        has_active_siblings: false,
        protocol_tag: None,
        free_bytes: None,
        total_bytes: None,
        vfs_mount_id: None,
        remote_uri: None,
        is_saved_server: false,
        subtitle: None,
    }
}
