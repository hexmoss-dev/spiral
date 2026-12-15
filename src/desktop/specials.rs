//! Special desktop items shown alongside files in `~/Desktop`: Home, Trash,
//! and external drives derived directly from the live `devices` list.

use crate::disks::DiskDevice;
use crate::location::Location;
use crate::prefs::DesktopPrefs;
use crate::tr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecialItem {
    pub id: String,
    pub label: String,
    pub icon_name: String,
    pub location: Option<Location>,
    pub dimmed: bool,
    pub device_id: Option<String>,
}

pub fn from_devices(devices: &[DiskDevice], trash_full: bool) -> Vec<SpecialItem> {
    from_devices_with_prefs(devices, trash_full, &crate::prefs::desktop())
}

pub fn from_devices_with_prefs(
    devices: &[DiskDevice],
    trash_full: bool,
    prefs: &DesktopPrefs,
) -> Vec<SpecialItem> {
    let mut items = Vec::new();
    if prefs.show_home {
        items.push(SpecialItem {
            id: "home".to_owned(),
            label: tr!("home"),
            icon_name: "user-home".to_owned(),
            location: Some(Location::home()),
            dimmed: false,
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
            device_id: None,
        });
    }
    if prefs.show_drives {
        for dev in devices {
            if dev.is_system || dev.is_saved_server {
                continue;
            }
            if !(dev.is_external() || (dev.is_mounted && dev.can_eject)) {
                continue;
            }
            items.push(SpecialItem {
                id: format!("drive:{}", dev.id),
                label: dev.name.clone(),
                icon_name: dev.icon_name.clone(),
                location: dev.mount_point.clone().map(Location::Path),
                dimmed: !dev.is_mounted,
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

        let items = from_devices_with_prefs(&[system, mounted, unmounted, locked], true, &prefs);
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
}
