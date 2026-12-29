use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use meridian_drives::{Volume as ExternalVolume, VolumeState};
use meridian_loop::bus::Objects;
use zbus::OwnedObjectPath;

use crate::tr;

use super::facts::space;
use super::mounts::{
    Places, ProcMount, can_user_unmount, classify_mount, is_gvfs_hidden, is_mobile_fstype,
    normalize_lexical, parse_proc_mounts, proc_options,
};
use super::{DeviceGroup, DiskDevice, LAST_OBJECTS};

static LAST_UDISKS: Mutex<Option<(Vec<DiskDevice>, HashSet<PathBuf>)>> = Mutex::new(None);
static SYSTEM_CONN: Mutex<Option<zbus::Connection>> = Mutex::new(None);

/// Discover mounted and unmounted disks from `/proc/self/mounts` and UDisks2.
pub fn list_devices() -> Vec<DiskDevice> {
    list_devices_with_remote_space(true)
}

fn list_devices_with_remote_space(read_remote_space: bool) -> Vec<DiskDevice> {
    let places = Places::read();
    let proc_mounts = parse_proc_mounts();
    list_devices_from_with_space(
        fetch_udisks2_objects(),
        &proc_mounts,
        &places,
        &LAST_UDISKS,
        read_remote_space,
    )
}

#[cfg(test)]
pub(super) fn list_devices_from(
    fetched: zbus::Result<Objects>,
    proc_mounts: &[ProcMount],
    places: &Places,
    cache: &Mutex<Option<(Vec<DiskDevice>, HashSet<PathBuf>)>>,
) -> Vec<DiskDevice> {
    list_devices_from_with_space(fetched, proc_mounts, places, cache, true)
}

pub(super) fn list_devices_from_with_space(
    fetched: zbus::Result<Objects>,
    proc_mounts: &[ProcMount],
    places: &Places,
    cache: &Mutex<Option<(Vec<DiskDevice>, HashSet<PathBuf>)>>,
    read_remote_space: bool,
) -> Vec<DiskDevice> {
    let mut devices = Vec::new();
    let mut seen_mounts = HashSet::new();

    match fetched {
        Ok(objects) => {
            if let Ok(mut guard) = LAST_OBJECTS.lock() {
                *guard = Some(objects.clone());
            }
            let (udisks, udisks_mounts) = list_udisks2_in(&objects, proc_mounts, places);
            if let Ok(mut guard) = cache.lock() {
                *guard = Some((udisks.clone(), udisks_mounts.clone()));
            }
            seen_mounts.extend(udisks_mounts);
            devices.extend(udisks);
        }
        Err(err) => {
            tracing::debug!("UDisks2 GetManagedObjects failed, keeping previous snapshot: {err}");
            if let Ok(guard) = cache.lock()
                && let Some((cached, cached_mounts)) = guard.as_ref()
            {
                seen_mounts.extend(cached_mounts.iter().cloned());
                devices.extend(cached.iter().cloned());
            }
        }
    }

    append_proc_mounts(
        &mut devices,
        &mut seen_mounts,
        proc_mounts,
        places,
        read_remote_space,
    );

    devices.sort_by(|a, b| {
        b.is_system
            .cmp(&a.is_system)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    devices
}

/// Disambiguates sibling UI keys when multiple entries share `id`.
pub(crate) fn unique_device_key<'a>(id: &'a str, seen: &mut HashMap<&'a str, usize>) -> String {
    let count = seen.entry(id).or_insert(0);
    let key = if *count == 0 {
        id.to_owned()
    } else {
        format!("{id}#{count}")
    };
    *count += 1;
    key
}

fn proc_mount_id(
    m: &ProcMount,
    is_system: bool,
    source_counts: &HashMap<String, usize>,
    seen_ids: &mut HashSet<String>,
) -> String {
    let shared_dev = source_counts.get(m.source.as_str()).copied().unwrap_or(0) > 1;
    let preferred = if m.source.starts_with("/dev/") && (is_system || !shared_dev) {
        format!("device:{}", m.source)
    } else {
        meridian_desktop::exec::uri_of_path(&m.mount_point)
    };
    if seen_ids.insert(preferred.clone()) {
        preferred
    } else {
        let fallback = meridian_desktop::exec::uri_of_path(&m.mount_point);
        seen_ids.insert(fallback.clone());
        fallback
    }
}

fn append_proc_mounts(
    devices: &mut Vec<DiskDevice>,
    seen_mounts: &mut HashSet<PathBuf>,
    proc_mounts: &[ProcMount],
    places: &Places,
    read_remote_space: bool,
) {
    let mut visible = Vec::new();
    let mut source_counts: HashMap<String, usize> = HashMap::new();
    for dev in devices.iter() {
        if let Some(source) = dev.device_path.as_deref() {
            *source_counts.entry(source.to_owned()).or_insert(0) += 1;
        }
    }
    for m in proc_mounts {
        if seen_mounts.contains(&m.mount_point) {
            continue;
        }
        if m.mount_point != Path::new("/") && !places.shows(&m.mount_point, &m.fs_type, &m.options)
        {
            continue;
        }
        if seen_mounts.insert(m.mount_point.clone()) {
            if m.source.starts_with("/dev/") {
                *source_counts.entry(m.source.clone()).or_insert(0) += 1;
            }
            visible.push(m);
        }
    }
    let mut seen_ids: HashSet<String> = devices.iter().map(|d| d.id.clone()).collect();
    for m in visible {
        let is_system = m.mount_point == Path::new("/");
        let (group, protocol_tag) = classify_mount(m);
        let can_eject = can_user_unmount(m);
        let name = if is_system {
            tr!("system")
        } else {
            m.mount_point.file_name().map_or_else(
                || m.mount_point.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            )
        };
        let icon_name = if is_mobile_fstype(&m.fs_type) {
            "phone".to_owned()
        } else {
            match group {
                DeviceGroup::Network => "folder-remote".to_owned(),
                DeviceGroup::Removable => "drive-removable-media".to_owned(),
                DeviceGroup::Local => "drive-harddisk".to_owned(),
            }
        };
        let (free_bytes, total_bytes) = if !read_remote_space && group == DeviceGroup::Network {
            (None, None)
        } else {
            space(&m.mount_point).map_or((None, None), |(f, t)| (Some(f), Some(t)))
        };
        let id = proc_mount_id(m, is_system, &source_counts, &mut seen_ids);
        devices.push(DiskDevice {
            id,
            object_path: None,
            drive_path: None,
            encrypted_path: None,
            name,
            mount_point: Some(m.mount_point.clone()),
            device_path: m.source.starts_with("/dev/").then(|| m.source.clone()),
            fs_type: m.fs_type.clone(),
            icon_name,
            group,
            is_system,
            is_mounted: true,
            is_encrypted: false,
            can_eject,
            ejectable: false,
            can_power_off: false,
            has_active_siblings: false,
            protocol_tag,
            free_bytes,
            total_bytes,
            vfs_mount_id: None,
            remote_uri: None,
            is_saved_server: false,
            subtitle: None,
        });
    }
}

fn system_connection() -> zbus::Result<zbus::Connection> {
    let mut guard = SYSTEM_CONN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(conn) = guard.as_ref()
        && !conn.is_closed()
    {
        return Ok(conn.clone());
    }
    let fresh = zbus::block_on(zbus::Connection::system())?;
    *guard = Some(fresh.clone());
    Ok(fresh)
}

fn drop_system_connection() {
    let mut guard = SYSTEM_CONN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = None;
}

fn fetch_udisks2_objects() -> zbus::Result<Objects> {
    let call = |conn: &zbus::Connection| -> zbus::Result<Objects> {
        zbus::block_on(async {
            let reply = conn
                .call_method(
                    Some(meridian_drives::UDISKS_SERVICE),
                    meridian_drives::UDISKS_ROOT,
                    Some("org.freedesktop.DBus.ObjectManager"),
                    "GetManagedObjects",
                    &(),
                )
                .await?;
            reply.body().deserialize()
        })
    };
    let conn = system_connection()?;
    if let Ok(objects) = call(&conn) {
        Ok(objects)
    } else {
        drop_system_connection();
        let fresh = system_connection()?;
        call(&fresh)
    }
}

fn has_connected_mtp_usb() -> bool {
    has_connected_mtp_usb_in(Path::new("/sys/bus/usb/devices"))
}

pub(super) fn has_connected_mtp_usb_in(root: &Path) -> bool {
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        path.file_name()
            .is_some_and(|name| name.as_encoded_bytes().contains(&b':'))
            && is_probable_mtp_sysfs_interface(&path)
    })
}

/// Covers 4 KiB, 16 KiB, and 64 KiB Linux kernel sysfs page sizes.
const MAX_SYSFS_ATTR_BYTES: u64 = 64 * 1024;

fn is_probable_mtp_sysfs_interface(path: &Path) -> bool {
    let Ok(class_raw) = spiral_vfs_common::read_to_string_bounded(
        &path.join("bInterfaceClass"),
        MAX_SYSFS_ATTR_BYTES,
    ) else {
        return false;
    };
    let Ok(class) = u8::from_str_radix(class_raw.trim(), 16) else {
        return false;
    };
    if class == 0x06 {
        let sub = spiral_vfs_common::read_to_string_bounded(
            &path.join("bInterfaceSubClass"),
            MAX_SYSFS_ATTR_BYTES,
        )
        .ok()
        .and_then(|s| u8::from_str_radix(s.trim(), 16).ok());
        let proto = spiral_vfs_common::read_to_string_bounded(
            &path.join("bInterfaceProtocol"),
            MAX_SYSFS_ATTR_BYTES,
        )
        .ok()
        .and_then(|s| u8::from_str_radix(s.trim(), 16).ok());
        if sub == Some(0x01) && proto == Some(0x01) {
            return true;
        }
    }
    matches!(class, 0x06 | 0xff)
        && spiral_vfs_common::read_to_string_bounded(&path.join("interface"), MAX_SYSFS_ATTR_BYTES)
            .is_ok_and(|label| label.to_ascii_lowercase().contains("mtp"))
}

fn device_id_from_parts(
    uuid: Option<&str>,
    device_path: Option<&str>,
    object_path: &OwnedObjectPath,
) -> String {
    if let Some(u) = uuid.filter(|s| !s.is_empty()) {
        format!("uuid:{u}")
    } else if let Some(dev) = device_path {
        format!("device:{dev}")
    } else {
        object_path.to_string()
    }
}

fn device_space(
    mount_point: Option<&Path>,
    fallback_size: Option<u64>,
) -> (Option<u64>, Option<u64>) {
    mount_point
        .and_then(space)
        .map_or((None, fallback_size), |(free, total)| {
            (Some(free), Some(total))
        })
}

fn empty_device(id: String, name: String, group: DeviceGroup) -> DiskDevice {
    DiskDevice {
        id,
        object_path: None,
        drive_path: None,
        encrypted_path: None,
        name,
        mount_point: None,
        device_path: None,
        fs_type: String::new(),
        icon_name: "drive-harddisk".to_owned(),
        group,
        is_system: false,
        is_mounted: false,
        is_encrypted: false,
        can_eject: false,
        ejectable: false,
        can_power_off: false,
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

fn volume_display_name(volume_name: String, is_system: bool, fallback_size: Option<u64>) -> String {
    if is_system {
        tr!("system")
    } else if !volume_name.is_empty() {
        volume_name
    } else if let Some(bytes) = fallback_size {
        tr!("size-volume", size = crate::prefs::size(bytes))
    } else {
        tr!("volume")
    }
}

pub(super) fn device_from_volume(
    volume: ExternalVolume,
    group: DeviceGroup,
    has_active_siblings: bool,
) -> DiskDevice {
    let mount_point = volume.mount_point().map(Path::to_path_buf);
    let is_system = group == DeviceGroup::Local && mount_point.as_deref() == Some(Path::new("/"));
    let is_locked = volume.is_locked();
    let device_path = (!volume.device.as_os_str().is_empty())
        .then(|| volume.device.to_string_lossy().into_owned());
    let id = device_id_from_parts(
        Some(&volume.uuid),
        device_path.as_deref(),
        &volume.object_path,
    );
    let fallback_size = (volume.size > 0).then_some(volume.size);
    let (free_bytes, total_bytes) = device_space(mount_point.as_deref(), fallback_size);
    let name = volume_display_name(volume.name, is_system, fallback_size);
    let can_eject = match group {
        DeviceGroup::Removable | DeviceGroup::Network => true,
        DeviceGroup::Local => {
            !is_system
                && mount_point
                    .as_deref()
                    .is_some_and(|mp| mp.starts_with("/run/media") || mp.starts_with("/media"))
        }
    };
    DiskDevice {
        object_path: Some(volume.object_path.to_string()),
        drive_path: volume.drive.map(|path| path.to_string()),
        encrypted_path: volume.encrypted.map(|path| path.to_string()),
        is_mounted: mount_point.is_some(),
        mount_point,
        device_path,
        fs_type: volume.fs_type,
        icon_name: if is_locked {
            "drive-harddisk-encrypted".to_owned()
        } else {
            volume.icon
        },
        is_system,
        is_encrypted: is_locked,
        can_eject,
        ejectable: volume.ejectable,
        can_power_off: volume.can_power_off,
        has_active_siblings,
        free_bytes,
        total_bytes,
        ..empty_device(id, name, group)
    }
}

fn device_from_external_volume(volume: ExternalVolume, objects: &Objects) -> DiskDevice {
    let has_active_siblings = volume.drive.as_ref().is_some_and(|drive| {
        meridian_drives::has_active_siblings(
            objects,
            drive,
            &volume.object_path,
            volume.encrypted.as_ref(),
        )
    });
    device_from_volume(volume, DeviceGroup::Removable, has_active_siblings)
}

fn list_udisks2_in(
    objects: &Objects,
    proc_mounts: &[ProcMount],
    places: &Places,
) -> (Vec<DiskDevice>, HashSet<PathBuf>) {
    let mut out = Vec::new();
    let mut seen_objects = HashSet::new();
    let mut seen_mounts = HashSet::new();

    for volume in meridian_drives::external_volumes_in(objects) {
        if let VolumeState::Mounted {
            mount_point,
            mount_points,
        } = &volume.state
        {
            if is_gvfs_hidden(mount_point, proc_mounts, places) {
                seen_objects.insert(volume.object_path.clone());
                seen_mounts.extend(mount_points.iter().cloned());
                continue;
            }
            seen_mounts.extend(mount_points.iter().cloned());
        }
        seen_objects.insert(volume.object_path.clone());
        out.push(device_from_external_volume(volume, objects));
    }

    for volume in meridian_drives::internal_volumes_in(objects) {
        if seen_objects.contains(&volume.object_path) {
            continue;
        }
        if let VolumeState::Mounted {
            mount_point,
            mount_points,
        } = &volume.state
        {
            let is_system = mount_point == Path::new("/");
            if !is_system
                && !places.shows(
                    mount_point,
                    &volume.fs_type,
                    proc_options(mount_point, proc_mounts),
                )
            {
                seen_objects.insert(volume.object_path.clone());
                seen_mounts.extend(mount_points.iter().cloned());
                continue;
            }
            seen_mounts.extend(mount_points.iter().cloned());
        }
        seen_objects.insert(volume.object_path.clone());
        out.push(device_from_volume(volume, DeviceGroup::Local, false));
    }

    (out, seen_mounts)
}

fn managed_mount_device(mount: &spiral_vfs_common::MountInfo, read_space: bool) -> DiskDevice {
    let mp = PathBuf::from(&mount.mount_path);
    let parsed = spiral_vfs_common::RemoteUri::parse(&mount.uri).ok();
    let (free_bytes, total_bytes) = if read_space {
        space(&mp).map_or((None, None), |(free, total)| (Some(free), Some(total)))
    } else {
        (None, None)
    };
    let subtitle = (!mount.is_removable && total_bytes.is_none())
        .then(|| parsed.as_ref().map(crate::vfs::mount_subtitle))
        .flatten();
    let icon_name = mount
        .icon_name
        .strip_suffix("-symbolic")
        .unwrap_or(&mount.icon_name)
        .to_owned();
    DiskDevice {
        id: format!("vfs:{}", mount.id),
        object_path: None,
        drive_path: None,
        encrypted_path: None,
        name: mount.display_name.clone(),
        mount_point: Some(mp),
        device_path: None,
        fs_type: parsed
            .as_ref()
            .map(|uri| uri.scheme().fstype().to_owned())
            .unwrap_or_default(),
        icon_name,
        group: if mount.is_removable {
            DeviceGroup::Removable
        } else {
            DeviceGroup::Network
        },
        is_system: false,
        is_mounted: true,
        is_encrypted: false,
        can_eject: true,
        ejectable: false,
        can_power_off: false,
        has_active_siblings: false,
        protocol_tag: (!mount.is_removable)
            .then(|| mount.protocol_tag.clone())
            .filter(|tag| !tag.is_empty()),
        free_bytes,
        total_bytes,
        vfs_mount_id: Some(mount.id.clone()),
        remote_uri: Some(mount.uri.clone()),
        is_saved_server: false,
        subtitle,
    }
}

fn discovered_mtp_device(entry: &spiral_vfs_common::DiscoveredEntry) -> DiskDevice {
    let icon_name = entry
        .icon_name
        .strip_suffix("-symbolic")
        .unwrap_or(&entry.icon_name);
    DiskDevice {
        id: format!("mtp:{}", entry.id),
        object_path: None,
        drive_path: None,
        encrypted_path: None,
        name: entry.display_name.clone(),
        mount_point: None,
        device_path: (!entry.bus_device.is_empty()).then(|| entry.bus_device.clone()),
        fs_type: spiral_vfs_common::FSTYPE_MTP.to_owned(),
        icon_name: if icon_name.is_empty() {
            "phone".to_owned()
        } else {
            icon_name.to_owned()
        },
        group: DeviceGroup::Removable,
        is_system: false,
        is_mounted: false,
        is_encrypted: false,
        can_eject: false,
        ejectable: false,
        can_power_off: false,
        has_active_siblings: false,
        protocol_tag: None,
        free_bytes: None,
        total_bytes: None,
        vfs_mount_id: None,
        remote_uri: Some(entry.uri.clone()),
        is_saved_server: false,
        subtitle: None,
    }
}

fn saved_server_device(uri: &spiral_vfs_common::RemoteUri) -> DiskDevice {
    DiskDevice {
        id: format!("server:{}", uri.as_str()),
        object_path: None,
        drive_path: None,
        encrypted_path: None,
        name: crate::vfs::saved_server_label(uri),
        mount_point: None,
        device_path: None,
        fs_type: uri.scheme().fstype().to_owned(),
        icon_name: "folder-remote".to_owned(),
        group: DeviceGroup::Network,
        is_system: false,
        is_mounted: false,
        is_encrypted: false,
        can_eject: false,
        ejectable: false,
        can_power_off: false,
        has_active_siblings: false,
        protocol_tag: Some(uri.scheme().protocol_tag().to_owned()),
        free_bytes: None,
        total_bytes: None,
        vfs_mount_id: None,
        remote_uri: Some(uri.as_str().to_owned()),
        is_saved_server: true,
        subtitle: None,
    }
}

/// Merge active managed mounts, discovered unmounted removable devices (MTP),
/// and saved network servers into a hardware/mount device listing.
pub(super) fn merge_vfs_devices(
    mut devices: Vec<DiskDevice>,
    mounts: &[spiral_vfs_common::MountInfo],
    discovered: &[spiral_vfs_common::DiscoveredEntry],
    saved_servers: &[String],
    use_network: bool,
    read_space: bool,
) -> Vec<DiskDevice> {
    let managed_paths: HashSet<PathBuf> = mounts
        .iter()
        .map(|mount| normalize_lexical(Path::new(&mount.mount_path)))
        .collect();
    let mounted_ids: HashSet<&str> = mounts.iter().map(|mount| mount.id.as_str()).collect();
    devices.retain(|dev| {
        (dev.group != DeviceGroup::Network || use_network)
            && dev
                .mount_point
                .as_deref()
                .is_none_or(|mp| !managed_paths.contains(&normalize_lexical(mp)))
    });
    for mount in mounts.iter().filter(|m| m.is_removable || use_network) {
        devices.push(managed_mount_device(mount, read_space));
    }
    for entry in discovered.iter().filter(|entry| entry.is_removable) {
        let already = spiral_vfs_common::RemoteUri::parse(&entry.uri)
            .is_ok_and(|uri| mounted_ids.contains(uri.mount_id().as_str()));
        if !already {
            devices.push(discovered_mtp_device(entry));
        }
    }
    if use_network {
        for uri in saved_servers
            .iter()
            .filter_map(|raw| spiral_vfs_common::RemoteUri::parse(raw).ok())
            .filter(|uri| {
                !uri.scheme().is_removable() && !mounted_ids.contains(uri.mount_id().as_str())
            })
        {
            devices.push(saved_server_device(&uri));
        }
    }
    devices.sort_by(|a, b| {
        b.is_system
            .cmp(&a.is_system)
            .then_with(|| b.is_mounted.cmp(&a.is_mounted))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    devices
}

/// Enumerate devices asynchronously, running VFS mount/discovery queries and
/// local hardware/mount enumeration concurrently without spawning `spiral-vfsd`
/// unless it is already running or an MTP USB device is attached.
pub async fn list_devices_async(read_remote_space: bool) -> Vec<DiskDevice> {
    let use_network = crate::prefs::use_network();
    let saved = crate::vfs::saved_servers();
    let (mounts_res, discovered_res, (local_devices, has_mtp)) = futures_util::future::join3(
        crate::vfs::list_mounts_if_running(),
        crate::vfs::list_discovered_if_running(),
        blocking::unblock(move || {
            (
                list_devices_with_remote_space(read_remote_space),
                has_connected_mtp_usb(),
            )
        }),
    )
    .await;
    let mounts = mounts_res.unwrap_or_else(|_| crate::vfs::cached_mounts());
    let discovered = match discovered_res {
        Ok(list) if !list.is_empty() || !has_mtp => list,
        Ok(_) => crate::vfs::list_discovered()
            .await
            .unwrap_or_else(|_| crate::vfs::cached_discovered()),
        Err(_) => crate::vfs::cached_discovered(),
    };
    if read_remote_space && !mounts.is_empty() {
        blocking::unblock(move || {
            merge_vfs_devices(
                local_devices,
                &mounts,
                &discovered,
                &saved,
                use_network,
                true,
            )
        })
        .await
    } else {
        merge_vfs_devices(
            local_devices,
            &mounts,
            &discovered,
            &saved,
            use_network,
            false,
        )
    }
}
