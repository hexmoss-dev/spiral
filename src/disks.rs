//! Mounted filesystems, disk space, UDisks2 block devices, and system summary.

mod actions;
mod discovery;
mod facts;
mod mounts;
mod watch;

use std::collections::HashMap;
#[cfg(test)]
use std::collections::HashSet;
#[cfg(test)]
use std::fs;
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Mutex;
#[cfg(test)]
use std::time::Duration;

use crate::tr;
#[cfg(test)]
use actions::{resolve_holder_names, sync_before_unmount};
#[cfg(test)]
use discovery::{
    device_from_volume, has_connected_mtp_usb_in, list_devices_from, list_devices_from_with_space,
    merge_vfs_devices,
};
use meridian_drives::{Volume as ExternalVolume, VolumeState};
use meridian_loop::bus::Objects;
#[cfg(test)]
use mounts::{
    Places, ProcMount, is_local_following_links, is_local_path_with, mount_in,
    should_empty_trash_on_unmount_with, shown, unescape_mount, user_name,
};
#[cfg(test)]
use watch::{UDEV_UEVENT_MAGIC, parse_usb_hotplug_uevent, watch_usb_uevent_fd};
use zbus::zvariant::OwnedObjectPath;
#[cfg(test)]
use zbus::zvariant::OwnedValue;

pub use actions::{
    MountError, UnmountError, UnmountOutcome, lock_device, mount_device, unlock_and_mount_device,
    unmount_device,
};
pub(crate) use discovery::unique_device_key;
pub use discovery::{list_devices, list_devices_async};
pub use facts::{DISK_TOOL, DiskFacts, OsSummary, disk_facts, os_summary, space};
pub use mounts::{Mount, mount_of};
pub(crate) use mounts::{
    XattrScope, is_local_path, is_managed_path, is_mobile_fstype, normalize_lexical,
    supports_xattrs,
};
pub use watch::{DeviceWatch, watch_devices};

/// Last successful UDisks2 managed-object snapshot, kept so transient bus errors
/// never wipe unmounted drives from the list and removals reuse known siblings.
static LAST_OBJECTS: Mutex<Option<Objects>> = Mutex::new(None);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceGroup {
    Local,
    Removable,
    Network,
}

/// Active asynchronous drive operation tracked for spinner badges and duplicate-click guards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceOp {
    Unlocking,
    Mounting,
    Locking,
    Ejecting,
    WaitingForTransfers,
}

impl DeviceOp {
    /// Whether this operation renders an active progress spinner on drive entries.
    #[must_use]
    pub const fn shows_spinner(self) -> bool {
        matches!(
            self,
            Self::Unlocking
                | Self::Mounting
                | Self::Locking
                | Self::Ejecting
                | Self::WaitingForTransfers
        )
    }

    /// Short status text appended to drive tooltips and Computer subtitles while busy.
    #[must_use]
    pub fn status_label(self) -> Option<String> {
        match self {
            Self::Ejecting => Some(tr!("drive-op-ejecting")),
            Self::Locking => Some(tr!("drive-op-locking")),
            Self::WaitingForTransfers => Some(tr!("drive-op-waiting-transfers")),
            Self::Unlocking | Self::Mounting => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskDevice {
    /// Stable identifier: `uuid:UUID`, `device:/dev/...`, or `file://...`.
    pub id: String,
    /// UDisks2 object path when backed by a block device.
    pub object_path: Option<String>,
    /// Backing UDisks2 Drive object path, resolved through `CryptoBackingDevice`.
    pub drive_path: Option<String>,
    /// Backing UDisks2 Encrypted object path for locked or unlocked LUKS volumes.
    pub encrypted_path: Option<String>,
    pub name: String,
    pub mount_point: Option<PathBuf>,
    pub device_path: Option<String>,
    pub fs_type: String,
    pub icon_name: String,
    pub group: DeviceGroup,
    pub is_system: bool,
    pub is_mounted: bool,
    pub is_encrypted: bool,
    pub can_eject: bool,
    pub ejectable: bool,
    pub can_power_off: bool,
    pub has_active_siblings: bool,
    pub protocol_tag: Option<String>,
    pub free_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub vfs_mount_id: Option<String>,
    pub remote_uri: Option<String>,
    pub is_saved_server: bool,
    pub subtitle: Option<String>,
}

impl DiskDevice {
    pub fn can_safely_remove(&self) -> bool {
        self.ejectable || self.can_power_off
    }

    pub fn is_external(&self) -> bool {
        self.group == DeviceGroup::Removable || self.can_safely_remove()
    }

    pub fn can_lock(&self) -> bool {
        !self.is_system && self.encrypted_path.is_some() && !self.is_encrypted
    }

    /// Stable identifier used to track in-flight operations for this drive.
    #[must_use]
    pub fn busy_key(&self) -> &str {
        self.object_path.as_deref().unwrap_or(&self.id)
    }

    /// Active in-flight operation for this drive, matching either its own key
    /// or its backing LUKS container path while an unlock-and-mount is running.
    #[must_use]
    pub fn busy_op<S: std::hash::BuildHasher>(
        &self,
        busy: &HashMap<String, DeviceOp, S>,
    ) -> Option<DeviceOp> {
        busy.get(self.busy_key())
            .or_else(|| {
                self.encrypted_path
                    .as_deref()
                    .and_then(|path| busy.get(path))
            })
            .copied()
    }

    pub fn to_volume(&self) -> Option<ExternalVolume> {
        let object_path = OwnedObjectPath::try_from(self.object_path.clone()?).ok()?;
        let state = if let Some(mount_point) = &self.mount_point {
            VolumeState::Mounted {
                mount_point: mount_point.clone(),
                mount_points: vec![mount_point.clone()],
            }
        } else if self.is_encrypted {
            VolumeState::Locked
        } else {
            VolumeState::Unmounted
        };
        let drive = self
            .can_safely_remove()
            .then(|| {
                self.drive_path
                    .as_ref()
                    .and_then(|path| OwnedObjectPath::try_from(path.clone()).ok())
            })
            .flatten();
        let encrypted = self
            .encrypted_path
            .as_ref()
            .and_then(|path| OwnedObjectPath::try_from(path.clone()).ok())
            .or_else(|| self.is_encrypted.then(|| object_path.clone()));
        Some(ExternalVolume {
            object_path,
            device: self
                .device_path
                .as_ref()
                .map(PathBuf::from)
                .unwrap_or_default(),
            uuid: self.id.strip_prefix("uuid:").unwrap_or_default().to_owned(),
            label: self.name.clone(),
            fs_type: self.fs_type.clone(),
            size: self.total_bytes.unwrap_or(0),
            name: self.name.clone(),
            icon: self.icon_name.clone(),
            state,
            drive,
            encrypted,
            removable: self.group == DeviceGroup::Removable,
            ejectable: self.ejectable,
            can_power_off: self.can_power_off,
            read_only: false,
        })
    }

    pub fn used_fraction(&self) -> Option<f32> {
        let total = self.total_bytes.filter(|&t| t > 0)?;
        let free = self.free_bytes?;
        let used = total.saturating_sub(free);
        Some((used as f64 / total as f64).clamp(0.0, 1.0) as f32)
    }

    pub fn tooltip(&self) -> String {
        if let Some(uri) = &self.remote_uri {
            uri.clone()
        } else if let Some(mp) = &self.mount_point {
            if self.fs_type.is_empty() {
                mp.display().to_string()
            } else {
                format!("{} ({})", mp.display(), self.fs_type)
            }
        } else if let Some(dev) = &self.device_path {
            dev.clone()
        } else {
            self.name.clone()
        }
    }

    /// Mount roots belonging to this device, empty when unmounted.
    #[must_use]
    pub fn mount_points(&self) -> Vec<PathBuf> {
        self.mount_point.clone().into_iter().collect()
    }

    /// Tooltip string decorated with any active syncing/ejecting/waiting status.
    #[must_use]
    pub fn tooltip_with_op(&self, op: Option<DeviceOp>) -> String {
        let base = self.tooltip();
        match op.and_then(DeviceOp::status_label) {
            Some(status) => format!("{base} · {status}"),
            None => base,
        }
    }
}

#[cfg(test)]
mod tests;
