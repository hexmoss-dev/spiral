use std::path::{Path, PathBuf};

use meridian_drives::{
    DriveError, LockOutcome, RemoveOutcome, Volume as ExternalVolume, VolumeState,
};
use zbus::zvariant::OwnedObjectPath;

use crate::tr;

use super::mounts::{is_managed_fstype, is_managed_path, should_empty_trash_on_unmount};
use super::{DiskDevice, LAST_OBJECTS};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnmountOutcome {
    Ejected,
    Unmounted,
    UnmountedSiblingsRemain,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MountError {
    #[error("invalid UDisks2 object path: {0}")]
    InvalidObjectPath(String),
    #[error("{0}")]
    Drive(String),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UnmountError {
    #[error("{}", format_busy_holders(.holders))]
    Busy { holders: Vec<String> },
    #[error("{0}")]
    Failed(String),
}

fn format_busy_holders(holders: &[String]) -> String {
    if holders.is_empty() {
        tr!("drive-busy-generic")
    } else {
        format!("{} {}", tr!("drive-busy-apps"), holders.join(", "))
    }
}

/// Mount a UDisks2 filesystem object via `meridian-drives`, returning its mount point.
pub async fn mount_device(object_path: &str) -> Result<PathBuf, MountError> {
    let object_path = OwnedObjectPath::try_from(object_path.to_owned())
        .map_err(|err| MountError::InvalidObjectPath(err.to_string()))?;
    let volume = ExternalVolume {
        object_path,
        device: PathBuf::new(),
        uuid: String::new(),
        label: String::new(),
        fs_type: String::new(),
        size: 0,
        name: String::new(),
        icon: String::new(),
        state: VolumeState::Unmounted,
        drive: None,
        encrypted: None,
        removable: false,
        ejectable: false,
        can_power_off: false,
        read_only: false,
    };
    meridian_drives::mount(&volume)
        .await
        .map_err(|err| MountError::Drive(err.to_string()))
}

/// Single `/proc/<pid>/comm` process name fits within one memory page.
const MAX_PROC_COMM_BYTES: u64 = 4 * 1024;

pub(super) fn resolve_holder_names(pids: Vec<u32>) -> Vec<String> {
    let own = std::process::id();
    let mut names = Vec::new();
    for pid in pids {
        let name = if pid == own {
            "Spiral".to_owned()
        } else {
            let comm_path = std::path::PathBuf::from(format!("/proc/{pid}/comm"));
            let Ok(raw) =
                spiral_vfs_common::read_to_string_bounded(&comm_path, MAX_PROC_COMM_BYTES)
            else {
                continue;
            };
            raw.trim().to_owned()
        };
        if !name.is_empty() && !names.iter().any(|kept| kept == &name) {
            names.push(name);
        }
    }
    names
}

pub(super) fn sync_before_unmount(mount_point: &Path, force: bool) {
    if !force && !meridian_drives::holders(mount_point).is_empty() {
        return;
    }
    if let Err(err) = crate::ops::sync_pace::sync_path(mount_point) {
        tracing::warn!(
            "failed to sync {} before unmount: {err}",
            mount_point.display()
        );
    }
}

fn managed_unmount_target(device: &DiskDevice) -> Option<Result<String, UnmountError>> {
    if let Some(mount_id) = &device.vfs_mount_id {
        return Some(Ok(mount_id.clone()));
    }
    let mp = device.mount_point.as_deref()?;
    if !is_managed_path(mp) && !is_managed_fstype(&device.fs_type) {
        return None;
    }
    Some(
        crate::vfs::cached_mount_for_path(mp)
            .map(|mount| mount.id)
            .ok_or_else(|| UnmountError::Failed(tr!("vfs-service-unavailable"))),
    )
}

/// Safely remove or unmount a managed VFS mount, UDisks2 volume (unmount, lock
/// encrypted backing container, and eject/power off when no sibling partition
/// remains active), or fallback FUSE/user mount.
pub async fn unmount_device(
    device: &DiskDevice,
    force: bool,
) -> Result<UnmountOutcome, UnmountError> {
    if let Some(target) = managed_unmount_target(device) {
        let mount_id = target?;
        return crate::vfs::unmount(&mount_id, force)
            .await
            .map(|()| UnmountOutcome::Ejected)
            .map_err(|err| UnmountError::Failed(err.to_string()));
    }
    if let Some(mp) = device.mount_point.clone() {
        let dev_snapshot = device.clone();
        blocking::unblock(move || {
            if !force && should_empty_trash_on_unmount(&dev_snapshot) {
                crate::trash::empty_drive(&mp);
            }
            sync_before_unmount(&mp, force);
        })
        .await;
    }
    if let Some(volume) = device.to_volume() {
        let snapshot = LAST_OBJECTS
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
            .unwrap_or_default();
        return match meridian_drives::remove(&volume, &snapshot, force).await {
            Ok(RemoveOutcome::Ejected) => Ok(UnmountOutcome::Ejected),
            Ok(RemoveOutcome::Unmounted) => Ok(UnmountOutcome::Unmounted),
            Ok(RemoveOutcome::UnmountedSiblingsRemain) => {
                Ok(UnmountOutcome::UnmountedSiblingsRemain)
            }
            Err(DriveError::Busy(pids)) => {
                let holders = blocking::unblock(move || resolve_holder_names(pids)).await;
                Err(UnmountError::Busy { holders })
            }
            Err(DriveError::Call(why)) => Err(UnmountError::Failed(why)),
            Err(error) => Err(UnmountError::Failed(error.to_string())),
        };
    }
    unmount_fallback(device).await
}

/// Unmounts (if mounted) and locks an unlocked LUKS volume without ejecting or
/// powering off the underlying drive.
pub async fn lock_device(device: &DiskDevice, force: bool) -> Result<(), UnmountError> {
    let Some(volume) = device.to_volume() else {
        return Err(UnmountError::Failed(DriveError::NotEncrypted.to_string()));
    };
    if let Some(mp) = device.mount_point.clone() {
        blocking::unblock(move || sync_before_unmount(&mp, force)).await;
    }
    match meridian_drives::lock(&volume, force).await {
        Ok(LockOutcome::Locked | LockOutcome::AlreadyLocked) => Ok(()),
        Err(DriveError::Busy(pids)) => {
            let holders = blocking::unblock(move || resolve_holder_names(pids)).await;
            Err(UnmountError::Busy { holders })
        }
        Err(DriveError::Call(why)) => Err(UnmountError::Failed(why)),
        Err(error) => Err(UnmountError::Failed(error.to_string())),
    }
}

pub(super) fn unmount_command(program: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new(program);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    cmd
}

async fn unmount_fallback(device: &DiskDevice) -> Result<UnmountOutcome, UnmountError> {
    let Some(mp) = device.mount_point.clone() else {
        return Err(UnmountError::Failed(tr!("device-is-not-mounted")));
    };
    let is_fuse = device.fs_type.starts_with("fuse.");
    blocking::unblock(move || {
        let fuse_ok = is_fuse
            && unmount_command("fusermount3")
                .arg("-u")
                .arg(&mp)
                .status()
                .is_ok_and(|s| s.success());
        if fuse_ok {
            return Ok(UnmountOutcome::Unmounted);
        }
        let status = unmount_command("umount")
            .arg(&mp)
            .status()
            .map_err(|e| UnmountError::Failed(e.to_string()))?;
        if status.success() {
            Ok(UnmountOutcome::Unmounted)
        } else {
            Err(UnmountError::Failed(format!(
                "unmount exited with {status}"
            )))
        }
    })
    .await
}

/// Unlock an encrypted LUKS device with `passphrase` and mount its cleartext
/// filesystem via `meridian-drives`, retrying while udev publishes the cleartext
/// filesystem interface.
pub async fn unlock_and_mount_device(
    object_path: &str,
    passphrase: &str,
) -> Result<PathBuf, MountError> {
    let object_path = OwnedObjectPath::try_from(object_path.to_owned())
        .map_err(|err| MountError::InvalidObjectPath(err.to_string()))?;
    let volume = ExternalVolume {
        object_path: object_path.clone(),
        device: PathBuf::new(),
        uuid: String::new(),
        label: String::new(),
        fs_type: String::new(),
        size: 0,
        name: String::new(),
        icon: String::new(),
        state: VolumeState::Locked,
        drive: None,
        encrypted: Some(object_path),
        removable: false,
        ejectable: false,
        can_power_off: false,
        read_only: false,
    };
    meridian_drives::unlock_and_mount(&volume, passphrase)
        .await
        .map_err(|err| MountError::Drive(err.to_string()))
}
