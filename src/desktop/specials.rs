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
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::disks::DeviceGroup;

    fn sample_dev(id: &str, mounted: bool, encrypted: bool, group: DeviceGroup) -> DiskDevice {
        DiskDevice {
            id: id.to_owned(),
            object_path: Some(format!("/org/freedesktop/UDisks2/block_devices/{id}")),
            drive_path: Some("/org/freedesktop/UDisks2/drives/usb".to_owned()),
            encrypted_path: encrypted
                .then(|| format!("/org/freedesktop/UDisks2/block_devices/{id}")),
            name: id.to_owned(),
            mount_point: mounted.then(|| PathBuf::from(format!("/run/media/ada/{id}"))),
            device_path: Some(format!("/dev/{id}")),
            fs_type: "vfat".to_owned(),
            icon_name: if encrypted {
                "drive-harddisk-encrypted".to_owned()
            } else {
                "drive-removable-media".to_owned()
            },
            group,
            is_system: false,
            is_mounted: mounted,
            is_encrypted: encrypted,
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

    #[test]
    fn derives_mounted_unmounted_and_locked_external_drives_with_dimming() {
        let prefs = DesktopPrefs {
            show_home: true,
            show_trash: true,
            show_drives: true,
            ..DesktopPrefs::default()
        };

        let mounted = sample_dev("usb1", true, false, DeviceGroup::Removable);
        let unmounted = sample_dev("usb2", false, false, DeviceGroup::Removable);
        let locked = sample_dev("luks1", false, true, DeviceGroup::Removable);
        let mut system = sample_dev("root", true, false, DeviceGroup::Local);
        system.is_system = true;
        system.can_power_off = false;
        system.can_eject = false;
        let mut internal_unmounted = sample_dev("win", false, false, DeviceGroup::Local);
        internal_unmounted.can_power_off = false;
        internal_unmounted.can_eject = false;
        let mut internal_mounted = sample_dev("data", true, false, DeviceGroup::Local);
        internal_mounted.can_power_off = false;
        internal_mounted.can_eject = true;

        let items = from_devices_with_prefs(
            &[
                system,
                internal_unmounted,
                internal_mounted,
                mounted,
                unmounted,
                locked,
            ],
            true,
            &prefs,
        );
        assert_eq!(items.len(), 5);
        assert_eq!(items[1].icon_name, "user-trash-full");

        let d1 = items.iter().find(|i| i.id == "drive:usb1").unwrap();
        assert!(!d1.dimmed);
        assert_eq!(
            d1.location,
            Some(Location::Path(PathBuf::from("/run/media/ada/usb1")))
        );

        let d2 = items.iter().find(|i| i.id == "drive:usb2").unwrap();
        assert!(d2.dimmed);
        assert_eq!(d2.location, None);

        let d3 = items.iter().find(|i| i.id == "drive:luks1").unwrap();
        assert!(d3.dimmed);
        assert_eq!(d3.location, None);
        assert_eq!(d3.icon_name, "drive-harddisk-encrypted");

        let after_eject = from_devices_with_prefs(&[], false, &prefs);
        assert_eq!(after_eject.len(), 2);
        assert_eq!(after_eject[1].icon_name, "user-trash");
    }

    #[test]
    fn desktop_shows_mounted_network_shares_and_excludes_local_disks() {
        let prefs = DesktopPrefs {
            show_home: false,
            show_trash: false,
            show_drives: true,
            ..DesktopPrefs::default()
        };
        let mut network_mounted = sample_dev("smb1", true, false, DeviceGroup::Network);
        network_mounted.can_power_off = false;
        network_mounted.can_eject = true;
        let mut network_unmounted = sample_dev("smb2", false, false, DeviceGroup::Network);
        network_unmounted.can_power_off = false;
        network_unmounted.can_eject = true;
        let mut local_mounted = sample_dev("data", true, false, DeviceGroup::Local);
        local_mounted.can_power_off = false;
        local_mounted.can_eject = true;
        let mut local_locked = sample_dev("vault", false, true, DeviceGroup::Local);
        local_locked.can_power_off = false;
        local_locked.can_eject = false;
        let mut local_unmounted = sample_dev("win", false, false, DeviceGroup::Local);
        local_unmounted.can_power_off = false;
        local_unmounted.can_eject = false;

        let items = from_devices_with_prefs(
            &[
                network_mounted,
                network_unmounted,
                local_mounted,
                local_locked,
                local_unmounted,
            ],
            false,
            &prefs,
        );
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "drive:smb1");
        assert!(!items[0].removable);
        assert!(!items[0].dimmed);
    }

    #[test]
    fn drive_icon_names_never_fall_back_to_folder() {
        let prefs = DesktopPrefs {
            show_home: true,
            show_trash: true,
            show_drives: true,
            ..DesktopPrefs::default()
        };
        let locked_usb = sample_dev("luks1", false, true, DeviceGroup::Removable);
        let mut locked_hdd = sample_dev("luks2", false, true, DeviceGroup::Local);
        locked_hdd.can_power_off = true;
        let unlocked_usb = sample_dev("usb1", true, false, DeviceGroup::Removable);
        let items = from_devices_with_prefs(&[locked_usb, locked_hdd, unlocked_usb], false, &prefs);

        let home = items.iter().find(|i| i.id == "home").unwrap();
        assert_eq!(home.icon_names(), vec!["user-home", "folder"]);

        let d1 = items.iter().find(|i| i.id == "drive:luks1").unwrap();
        assert!(d1.locked);
        assert_eq!(
            d1.icon_names(),
            vec![
                "drive-removable-media-encrypted",
                "drive-harddisk-encrypted",
                "drive-removable-media",
                "drive-harddisk",
            ]
        );
        assert!(!d1.icon_names().iter().any(|name| name == "folder"));

        let d2 = items.iter().find(|i| i.id == "drive:luks2").unwrap();
        assert!(d2.locked);
        assert_eq!(
            d2.icon_names(),
            vec![
                "drive-harddisk-encrypted",
                "drive-harddisk",
                "drive-removable-media",
            ]
        );

        let d3 = items.iter().find(|i| i.id == "drive:usb1").unwrap();
        assert!(!d3.locked);
        assert_eq!(
            d3.icon_names(),
            vec!["drive-removable-media", "drive-harddisk"]
        );
    }

    #[test]
    fn busy_drive_operations_show_spinner_and_stay_undimmed() {
        let prefs = DesktopPrefs {
            show_home: false,
            show_trash: false,
            show_drives: true,
            ..DesktopPrefs::default()
        };
        let locked = sample_dev("luks1", false, true, DeviceGroup::Removable);
        let unmounted = sample_dev("usb1", false, false, DeviceGroup::Removable);
        let mounted = sample_dev("usb2", true, false, DeviceGroup::Removable);
        let flushing = sample_dev("usb3", false, false, DeviceGroup::Removable);
        let busy = HashMap::from([
            (locked.busy_key().to_owned(), DeviceOp::Unlocking),
            (unmounted.busy_key().to_owned(), DeviceOp::Mounting),
            (mounted.busy_key().to_owned(), DeviceOp::Locking),
            (flushing.busy_key().to_owned(), DeviceOp::Ejecting),
        ]);
        let items = from_devices_with_prefs_and_busy(
            &[locked, unmounted, mounted, flushing],
            false,
            &prefs,
            &busy,
        );
        for id in ["drive:luks1", "drive:usb1", "drive:usb2", "drive:usb3"] {
            let item = items.iter().find(|i| i.id == id).unwrap();
            assert!(item.spinning, "{id} should spin while busy");
            assert!(!item.dimmed, "{id} should not dim while spinning");
        }
    }
}
