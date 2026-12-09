//! Special desktop items shown alongside files in `~/Desktop`: Home, Trash, and mounted drives.

use crate::tr;

use crate::disks::{self, DeviceGroup};
use crate::location::Location;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecialItem {
    pub id: String,
    pub label: String,
    pub icon_name: String,
    pub location: Location,
    pub can_eject: bool,
    pub device_id: Option<String>,
}

pub fn list() -> Vec<SpecialItem> {
    let prefs = crate::prefs::desktop();
    let mut items = Vec::new();
    if prefs.show_home {
        items.push(SpecialItem {
            id: "home".to_owned(),
            label: tr!("home"),
            icon_name: "user-home".to_owned(),
            location: Location::home(),
            can_eject: false,
            device_id: None,
        });
    }
    if prefs.show_trash {
        let icon = if crate::trash::is_full() {
            "user-trash-full"
        } else {
            "user-trash"
        };
        items.push(SpecialItem {
            id: "trash".to_owned(),
            label: tr!("trash"),
            icon_name: icon.to_owned(),
            location: Location::Trash,
            can_eject: false,
            device_id: None,
        });
    }
    if prefs.show_drives {
        let all = disks::merge_vfs_devices(
            disks::list_devices(),
            &crate::vfs::cached_mounts(),
            &[],
            &[],
            crate::prefs::use_network(),
            false,
        );
        for dev in all {
            if dev.is_system || !dev.is_mounted {
                continue;
            }
            if dev.group == DeviceGroup::Local && !dev.can_eject {
                continue;
            }
            let Some(mp) = dev.mount_point else {
                continue;
            };
            items.push(SpecialItem {
                id: format!("drive:{}", dev.id),
                label: dev.name,
                icon_name: dev.icon_name,
                location: Location::Path(mp),
                can_eject: dev.can_eject,
                device_id: Some(dev.id),
            });
        }
    }
    items
}
