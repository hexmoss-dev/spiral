//! Special desktop items shown alongside files in `~/Desktop`: Home, Trash,
//! and external drives derived directly from the live `devices` list.

use std::collections::HashMap;
use std::hash::BuildHasher;

use crate::disks::{DeviceGroup, DeviceOp, DiskDevice};
use crate::location::Location;
use crate::prefs::DesktopPrefs;
use crate::tr;

pub(crate) const ENCRYPTED_REMOVABLE_ICON: &str = "drive-removable-media-encrypted";
pub(crate) const ENCRYPTED_HARDDISK_ICON: &str = "drive-harddisk-encrypted";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecialItem {
    pub id: String,
    pub label: String,
    pub icon_name: String,
    pub location: Option<Location>,
    pub dimmed: bool,
    pub locked: bool,
    pub removable: bool,
    pub spinning: bool,
    pub device_id: Option<String>,
}

fn push_unique(names: &mut Vec<String>, candidate: &str) {
    if !candidate.is_empty() && !names.iter().any(|existing| existing == candidate) {
        names.push(candidate.to_owned());
    }
}

impl SpecialItem {
    /// Icon lookup chain for desktop special items. Drive tiles always fall
    /// back to drive icons and never to a generic folder icon.
    pub fn icon_names(&self) -> Vec<String> {
        if self.device_id.is_none() {
            return vec![self.icon_name.clone(), "folder".to_owned()];
        }
        let mut names = Vec::with_capacity(4);
        if self.locked {
            if self.icon_name != ENCRYPTED_HARDDISK_ICON {
                push_unique(&mut names, &self.icon_name);
            }
            if self.removable {
                push_unique(&mut names, ENCRYPTED_REMOVABLE_ICON);
                push_unique(&mut names, ENCRYPTED_HARDDISK_ICON);
                push_unique(&mut names, "drive-removable-media");
                push_unique(&mut names, "drive-harddisk");
            } else {
                push_unique(&mut names, ENCRYPTED_HARDDISK_ICON);
                push_unique(&mut names, "drive-harddisk");
                push_unique(&mut names, "drive-removable-media");
            }
            return names;
        }
        push_unique(&mut names, &self.icon_name);
        if self.removable {
            push_unique(&mut names, "drive-removable-media");
            push_unique(&mut names, "drive-harddisk");
        } else {
            push_unique(&mut names, "drive-harddisk");
            push_unique(&mut names, "drive-removable-media");
        }
        names
    }
}

pub fn from_devices<S: BuildHasher>(
    devices: &[DiskDevice],
    trash_full: bool,
    busy: &HashMap<String, DeviceOp, S>,
) -> Vec<SpecialItem> {
    from_devices_with_prefs_and_busy(devices, trash_full, &crate::prefs::desktop(), busy)
}

#[cfg(test)]
pub fn from_devices_with_prefs(
    devices: &[DiskDevice],
    trash_full: bool,
    prefs: &DesktopPrefs,
) -> Vec<SpecialItem> {
    from_devices_with_prefs_and_busy(
        devices,
        trash_full,
        prefs,
        &HashMap::<String, DeviceOp>::new(),
    )
}

pub fn from_devices_with_prefs_and_busy<S: BuildHasher>(
    devices: &[DiskDevice],
    trash_full: bool,
    prefs: &DesktopPrefs,
    busy: &HashMap<String, DeviceOp, S>,
) -> Vec<SpecialItem> {
    let mut items = Vec::new();
    if prefs.show_home {
        items.push(SpecialItem {
            id: "home".to_owned(),
            label: tr!("home"),
            icon_name: "user-home".to_owned(),
            location: Some(Location::home()),
            dimmed: false,
            locked: false,
            removable: false,
            spinning: false,
            device_id: None,
        });
    }
    if prefs.show_trash {
        let icon = if trash_full {
            "user-trash-full"
        } else {
            "user-trash"
        };
        items.push(SpecialItem {
            id: "trash".to_owned(),
            label: tr!("trash"),
            icon_name: icon.to_owned(),
            location: Some(Location::Trash),
            dimmed: false,
            locked: false,
            removable: false,
            spinning: false,
            device_id: None,
        });
    }
    if prefs.show_drives {
        for dev in devices {
            if dev.is_system || dev.is_saved_server {
                continue;
            }
            if !(dev.is_external()
                || (dev.group != DeviceGroup::Local && dev.is_mounted && dev.can_eject))
            {
                continue;
            }
            let spinning = dev.busy_op(busy).is_some_and(DeviceOp::shows_spinner);
            items.push(SpecialItem {
                id: format!("drive:{}", dev.id),
                label: dev.name.clone(),
                icon_name: dev.icon_name.clone(),
                location: dev.mount_point.clone().map(Location::Path),
                dimmed: !dev.is_mounted && !spinning,
                locked: dev.is_encrypted && !dev.is_mounted,
                removable: dev.group == DeviceGroup::Removable,
                spinning,
                device_id: Some(dev.id.clone()),
            });
        }
    }
    items
}

#[cfg(test)]
mod tests;
