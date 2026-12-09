//! Mounted filesystems, disk space, UDisks2 block devices, and system summary.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::tr;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceGroup {
    Local,
    Removable,
    Network,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskDevice {
    /// Stable identifier: `uuid:UUID`, `device:/dev/...`, or `file://...`.
    pub id: String,
    /// UDisks2 object path when backed by a block device.
    pub object_path: Option<String>,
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
    pub protocol_tag: Option<String>,
    pub free_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub vfs_mount_id: Option<String>,
    pub remote_uri: Option<String>,
    pub is_saved_server: bool,
    pub subtitle: Option<String>,
}

impl DiskDevice {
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsSummary {
    pub logo: String,
    pub hostname: String,
    pub pretty_os: String,
}

pub fn os_summary() -> OsSummary {
    let os_release = fs::read_to_string("/etc/os-release")
        .or_else(|_| fs::read_to_string("/usr/lib/os-release"))
        .unwrap_or_default();
    let mut pretty_os = "Linux".to_owned();
    for line in os_release.lines() {
        if let Some(v) = line.strip_prefix("PRETTY_NAME=") {
            let trimmed = v.trim_matches('"').trim();
            if !trimmed.is_empty() {
                pretty_os = trimmed.to_owned();
            }
        }
    }
    let hostname = fs::read_to_string("/etc/machine-info")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("PRETTY_HOSTNAME="))
                .map(|v| v.trim_matches('"').trim().to_owned())
                .filter(|v| !v.is_empty())
        })
        .or_else(|| {
            fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| tr!("computer"));
    OsSummary {
        logo: system_logo(&os_release),
        hostname,
        pretty_os,
    }
}

/// The icon of the distribution's logo that `os_release` names, where an icon
/// theme has it, else a computer's. Never both names: the theme in use would
/// give its computer before the logo is looked for in the theme holding it.
fn system_logo(os_release: &str) -> String {
    static LOGO: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    LOGO.get_or_init(|| {
        os_release
            .lines()
            .find_map(|line| line.strip_prefix("LOGO="))
            .map(|logo| logo.trim_matches('"').trim())
            .filter(|logo| {
                !logo.is_empty() && crate::icon_themes::has_icon(logo, &crate::icon_themes::bases())
            })
            .unwrap_or("computer")
            .to_owned()
    })
    .clone()
}

/// Free and total bytes on the filesystem containing `path`.
pub fn space(path: &Path) -> Option<(u64, u64)> {
    let cpath = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: libc::statvfs fills our zeroed struct for a valid NUL-terminated path.
    unsafe {
        let mut st = std::mem::zeroed::<libc::statvfs>();
        if libc::statvfs(cpath.as_ptr(), &mut st) != 0 {
            return None;
        }
        let frsize = if st.f_frsize > 0 {
            st.f_frsize
        } else {
            st.f_bsize
        };
        let total = st.f_blocks.saturating_mul(frsize);
        let avail = st.f_bavail.saturating_mul(frsize);
        Some((avail, total))
    }
}

/// The disk tool a drive's facts offer to open it in, where it is installed.
pub const DISK_TOOL: &str = "gnome-disks";

/// A filesystem in the mount table: what is mounted, where, as what, and
/// with which options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub source: String,
    pub point: PathBuf,
    pub fstype: String,
    pub options: Vec<String>,
}

impl Mount {
    /// The value of the option `name=value`.
    pub fn option(&self, name: &str) -> Option<&str> {
        self.options
            .iter()
            .find_map(|option| option.strip_prefix(name)?.strip_prefix('='))
    }

    pub fn read_only(&self) -> bool {
        self.options.iter().any(|option| option == "ro")
    }
}

/// The mount `path` is under: the one mounted deepest of those it is in.
pub fn mount_of(path: &Path) -> Option<Mount> {
    mount_in(&fs::read_to_string("/proc/self/mounts").ok()?, path)
}

/// The mount `path` is under in the mount table `mounts`.
fn mount_in(mounts: &str, path: &Path) -> Option<Mount> {
    let normalized = normalize_lexical(path);
    mounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(' ');
            let source = unescape_mount(fields.next()?)
                .to_string_lossy()
                .into_owned();
            let point = unescape_mount(fields.next()?);
            let fstype = fields.next()?.to_owned();
            let options = fields.next()?.split(',').map(String::from).collect();
            normalized.starts_with(&point).then_some(Mount {
                source,
                point,
                fstype,
                options,
            })
        })
        .max_by_key(|mount| mount.point.as_os_str().len())
}

const MOBILE_FS: &[&str] = &[
    "fuse.spiral-mtp",
    "fuse.jmtpfs",
    "fuse.mtpfs",
    "fuse.simple-mtpfs",
    "fuse.aft-mtp-mount",
    "fuse.gphotofs",
    "fuse.ifuse",
];

const MAX_SYMLINK_HOPS: usize = 40;

pub(crate) fn normalize_lexical(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other),
        }
    }
    normalized
}

fn is_path_within(path: &Path, root: &Path) -> bool {
    spiral_vfs_common::is_remote_path(path, root)
}

pub(crate) fn managed_mount_root() -> Option<PathBuf> {
    spiral_vfs_common::mount_root().ok()
}

pub(crate) fn is_managed_fstype(fs_type: &str) -> bool {
    spiral_vfs_common::is_managed_fstype(fs_type)
}

pub(crate) fn is_mobile_fstype(fs_type: &str) -> bool {
    MOBILE_FS.contains(&fs_type)
}

pub(crate) fn is_managed_path_with(
    path: &Path,
    mounts: Option<&str>,
    managed_root: Option<&Path>,
) -> bool {
    if managed_root.is_some_and(|root| is_path_within(path, root)) {
        return true;
    }
    mounts
        .and_then(|table| mount_in(table, path))
        .is_some_and(|mount| is_managed_fstype(&mount.fstype))
}

pub(crate) fn is_managed_path(path: &Path) -> bool {
    let root = managed_mount_root();
    if root.as_deref().is_some_and(|r| is_path_within(path, r)) {
        return true;
    }
    let mounts = fs::read_to_string("/proc/self/mounts").ok();
    is_managed_path_with(path, mounts.as_deref(), None)
}

fn is_non_local_lexical(path: &Path, mounts: Option<&str>, managed_root: Option<&Path>) -> bool {
    if managed_root.is_some_and(|root| is_path_within(path, root)) {
        return true;
    }
    mounts
        .and_then(|table| mount_in(table, path))
        .is_some_and(|mount| {
            network_tag(&mount.fstype).is_some()
                || is_managed_fstype(&mount.fstype)
                || is_mobile_fstype(&mount.fstype)
        })
}

pub(crate) fn is_local_path_with(
    path: &Path,
    mounts: Option<&str>,
    managed_root: Option<&Path>,
) -> bool {
    !is_non_local_lexical(path, mounts, managed_root)
}

fn is_local_following_links<F>(
    path: &Path,
    mounts: Option<&str>,
    managed_root: Option<&Path>,
    mut read_link: F,
) -> bool
where
    F: FnMut(&Path) -> std::io::Result<PathBuf>,
{
    if is_non_local_lexical(path, mounts, managed_root) {
        return false;
    }
    let mut pending: std::collections::VecDeque<std::ffi::OsString> = path
        .components()
        .map(|component| component.as_os_str().to_os_string())
        .collect();
    let mut resolved = PathBuf::new();
    let mut hops = 0usize;
    while let Some(part) = pending.pop_front() {
        if part == "." {
            continue;
        }
        if part == ".." {
            resolved.pop();
            continue;
        }
        resolved.push(&part);
        // Stop before calling read_link once a step lands on a non-local mount.
        if is_non_local_lexical(&resolved, mounts, managed_root) {
            return false;
        }
        let Ok(target) = read_link(&resolved) else {
            continue;
        };
        hops += 1;
        if hops > MAX_SYMLINK_HOPS {
            return false;
        }
        if target.is_absolute() {
            resolved.clear();
        } else {
            resolved.pop();
        }
        for component in target.components().rev() {
            pending.push_front(component.as_os_str().to_os_string());
        }
    }
    !is_non_local_lexical(&resolved, mounts, managed_root)
}

/// Whether `path` resides on a native local mount rather than a network or managed VFS mount,
/// following local symlinks incrementally without touching non-local mounts.
pub(crate) fn is_local_path(path: &Path) -> bool {
    let root = managed_mount_root();
    if root.as_deref().is_some_and(|r| is_path_within(path, r)) {
        return false;
    }
    let abs = if path.is_absolute() {
        std::borrow::Cow::Borrowed(path)
    } else {
        match std::env::current_dir() {
            Ok(cwd) => std::borrow::Cow::Owned(cwd.join(path)),
            Err(_) => std::borrow::Cow::Borrowed(path),
        }
    };
    let mounts = fs::read_to_string("/proc/self/mounts").ok();
    is_local_following_links(&abs, mounts.as_deref(), root.as_deref(), |target| {
        fs::read_link(target)
    })
}

pub(crate) fn supports_xattrs(path: &Path) -> bool {
    if let Some(has_xattrs) = crate::vfs::has_xattrs_for_path(path) {
        return has_xattrs;
    }
    is_local_path(path)
}

pub(crate) fn should_empty_trash_on_unmount_with(
    device: &DiskDevice,
    mounts: Option<&str>,
    managed_root: Option<&Path>,
) -> bool {
    if device.group == DeviceGroup::Network
        || network_tag(&device.fs_type).is_some()
        || is_managed_fstype(&device.fs_type)
        || is_mobile_fstype(&device.fs_type)
    {
        return false;
    }
    device
        .mount_point
        .as_deref()
        .is_some_and(|mp| is_local_path_with(mp, mounts, managed_root))
}

fn should_empty_trash_on_unmount(device: &DiskDevice) -> bool {
    let root = managed_mount_root();
    let mounts = fs::read_to_string("/proc/self/mounts").ok();
    should_empty_trash_on_unmount_with(device, mounts.as_deref(), root.as_deref())
}

/// The disk a folder is on, as its Disk page tells it: how full it is, then
/// the facts of the volume and of the drive that holds it, each a title and
/// a value, and the drive's device.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiskFacts {
    pub used: u64,
    pub free: u64,
    pub size: u64,
    pub volume: Vec<(String, String)>,
    pub drive: Vec<(String, String)>,
    pub device: Option<String>,
}

/// What the Disk page of `dir` tells, from the filesystem, the mount table
/// and UDisks; `None` where the filesystem cannot say how big it is.
/// Blocking.
pub fn disk_facts(dir: &Path) -> Option<DiskFacts> {
    let (used, free, size) = usage(dir)?;
    let mount = mount_of(dir);
    let device = mount
        .as_ref()
        .map(|m| m.source.clone())
        .filter(|source| source.starts_with("/dev/"));
    let volume = device
        .as_deref()
        .and_then(|device| volume_of(device).ok().flatten())
        .unwrap_or_default();
    let mut facts = DiskFacts {
        used,
        free,
        size,
        ..DiskFacts::default()
    };
    let format = volume
        .format
        .clone()
        .or_else(|| mount.as_ref().map(|m| m.fstype.clone()));
    if let Some(format) = format {
        facts.volume.push((tr!("format"), format));
    }
    if let Some(label) = volume.label {
        facts.volume.push((tr!("label"), label));
    }
    if let Some(mount) = &mount {
        facts
            .volume
            .push((tr!("mounted-at"), mount.point.display().to_string()));
        if let Some(device) = &device {
            facts.volume.push((tr!("device"), device.clone()));
        }
        if let Some(subvolume) = mount.option("subvol") {
            facts.volume.push((tr!("subvolume"), subvolume.to_owned()));
        }
        if let Some(compression) = mount
            .option("compress")
            .or_else(|| mount.option("compress-force"))
        {
            facts
                .volume
                .push((tr!("compression"), compression.to_owned()));
        }
        if mount.read_only() {
            facts.volume.push((tr!("access"), tr!("read-only")));
        }
    }
    if let Some(encryption) = volume.encryption {
        facts.volume.push((tr!("encryption"), encryption));
    }
    if let Some(drive) = volume.drive {
        if !drive.model.is_empty() {
            facts.drive.push((tr!("model"), drive.model));
        }
        facts.drive.push((tr!("type"), drive.kind));
        if drive.size > 0 {
            facts
                .drive
                .push((tr!("size"), crate::prefs::size(drive.size)));
        }
        if let Some(table) = volume.table {
            facts.drive.push((tr!("partition-table"), table));
        }
        if let Some((number, name)) = volume.partition {
            let text = if name.is_empty() {
                number.to_string()
            } else {
                format!("{number} ({name})")
            };
            facts.drive.push((tr!("partition"), text));
        }
        facts.device = device;
    }
    Some(facts)
}

/// Used, free and whole bytes of the filesystem `path` is on, free being
/// what an unprivileged user may still write.
fn usage(path: &Path) -> Option<(u64, u64, u64)> {
    let cpath = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: libc::statvfs fills our zeroed struct for a valid NUL-terminated path.
    let st = unsafe {
        let mut st = std::mem::zeroed::<libc::statvfs>();
        if libc::statvfs(cpath.as_ptr(), &mut st) != 0 {
            return None;
        }
        st
    };
    let block = if st.f_frsize > 0 {
        st.f_frsize
    } else {
        st.f_bsize
    };
    let size = st.f_blocks.saturating_mul(block);
    let used = st.f_blocks.saturating_sub(st.f_bfree).saturating_mul(block);
    let free = st.f_bavail.saturating_mul(block);
    (size > 0).then_some((used, free, size))
}

/// The volume behind a device, as UDisks knows it.
#[derive(Debug, Default)]
struct Volume {
    /// "btrfs", "ext4", "FAT32" and the like.
    format: Option<String>,
    label: Option<String>,
    /// "LUKS2" for a volume that is an unlocked encrypted one.
    encryption: Option<String>,
    /// The number of the partition that holds it, and the name the table gives it.
    partition: Option<(u32, String)>,
    /// "GPT" or "MBR".
    table: Option<String>,
    drive: Option<Drive>,
}

#[derive(Debug)]
struct Drive {
    model: String,
    /// What kind of drive, in words: "NVMe", "HDD", "USB flash drive".
    kind: String,
    size: u64,
}

type Props = HashMap<String, OwnedValue>;

fn prop_string(props: &Props, key: &str) -> Option<String> {
    props
        .get(key)
        .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// An object path property that points at something.
fn prop_path(props: &Props, key: &str) -> Option<String> {
    props
        .get(key)
        .and_then(|v| OwnedObjectPath::try_from(v.try_clone().ok()?).ok())
        .map(|p| p.to_string())
        .filter(|p| p != "/")
}

/// A NUL-terminated byte string, as UDisks gives device names.
fn bytestring(bytes: &[u8]) -> Option<String> {
    let bytes = bytes.split(|&b| b == 0).next().unwrap_or_default();
    (!bytes.is_empty()).then(|| String::from_utf8_lossy(bytes).into_owned())
}

/// What UDisks knows of the volume `device` is: `None` for a device it does
/// not list, which is anything that is not a block device.
fn volume_of(device: &str) -> zbus::Result<Option<Volume>> {
    let conn = zbus::blocking::Connection::system()?;
    let reply = conn.call_method(
        Some("org.freedesktop.UDisks2"),
        "/org/freedesktop/UDisks2",
        Some("org.freedesktop.DBus.ObjectManager"),
        "GetManagedObjects",
        &(),
    )?;
    let objects: ManagedObjects = reply.body().deserialize()?;
    let objects: HashMap<String, &HashMap<String, Props>> = objects
        .iter()
        .map(|(path, ifaces)| (path.to_string(), ifaces))
        .collect();
    const BLOCK: &str = "org.freedesktop.UDisks2.Block";
    // The node the mount names is often a link, /dev/mapper/name to /dev/dm-2.
    let real = fs::canonicalize(device)
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    let names_it = |block: &Props| {
        let one = |key: &str| {
            block
                .get(key)
                .and_then(|v| Vec::<u8>::try_from(v.try_clone().ok()?).ok())
                .and_then(|b| bytestring(&b))
        };
        let links = block
            .get("Symlinks")
            .and_then(|v| Vec::<Vec<u8>>::try_from(v.try_clone().ok()?).ok())
            .unwrap_or_default();
        [one("Device"), one("PreferredDevice")]
            .into_iter()
            .flatten()
            .chain(links.iter().filter_map(|b| bytestring(b)))
            .any(|name| name == device || Some(&name) == real.as_ref())
    };
    let Some(ifaces) = objects
        .values()
        .find(|ifaces| ifaces.get(BLOCK).is_some_and(names_it))
    else {
        return Ok(None);
    };
    let block = &ifaces[BLOCK];
    let mut volume = Volume {
        format: format_of(block),
        label: prop_string(block, "IdLabel"),
        ..Volume::default()
    };
    // An unlocked encrypted volume sits on the one that holds it, which is
    // what is on a partition of a drive.
    let mut holder = *ifaces;
    if let Some(backing) = prop_path(block, "CryptoBackingDevice").and_then(|p| objects.get(&p))
        && let Some(backing_block) = backing.get(BLOCK)
    {
        volume.encryption = Some(match prop_string(backing_block, "IdVersion") {
            Some(version) => format!("LUKS{version}"),
            None => "LUKS".to_owned(),
        });
        holder = backing;
    }
    if let Some(partition) = holder.get("org.freedesktop.UDisks2.Partition") {
        let number = partition
            .get("Number")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        volume.partition = Some((number, prop_string(partition, "Name").unwrap_or_default()));
        volume.table = prop_path(partition, "Table")
            .and_then(|t| objects.get(&t))
            .and_then(|i| i.get("org.freedesktop.UDisks2.PartitionTable"))
            .and_then(|t| prop_string(t, "Type"))
            .map(|t| match t.as_str() {
                "dos" => "MBR".to_owned(),
                other => other.to_uppercase(),
            });
    }
    volume.drive = holder
        .get(BLOCK)
        .and_then(|b| prop_path(b, "Drive"))
        .and_then(|d| objects.get(&d))
        .and_then(|ifaces| drive_of(ifaces));
    Ok(Some(volume))
}

fn drive_of(ifaces: &HashMap<String, Props>) -> Option<Drive> {
    let d = ifaces.get("org.freedesktop.UDisks2.Drive")?;
    let model = [prop_string(d, "Vendor"), prop_string(d, "Model")]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    let media = prop_string(d, "Media").unwrap_or_default();
    let bus = prop_string(d, "ConnectionBus").unwrap_or_default();
    // Revolutions per minute, -1 for a disk that spins at a rate it does not
    // tell, 0 for one that does not spin.
    let rate = d
        .get("RotationRate")
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or(0);
    let kind = if ifaces.contains_key("org.freedesktop.UDisks2.NVMe.Controller") {
        tr!("nvme")
    } else if media.starts_with("optical") {
        tr!("optical-drive")
    } else if media.starts_with("flash_sd") || bus == "sdio" {
        tr!("sd-card")
    } else if bus == "usb" && media == "thumb" {
        tr!("usb-flash-drive")
    } else if bus == "usb" {
        tr!("usb-drive")
    } else if rate != 0 {
        tr!("hdd")
    } else {
        tr!("ssd")
    };
    let size = d
        .get("Size")
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(0);
    Some(Drive { model, kind, size })
}

/// The format of what is on a block: its filesystem, with the version where
/// that is the part people know it by (FAT32).
fn format_of(block: &Props) -> Option<String> {
    let kind = prop_string(block, "IdType")?;
    Some(match (kind.as_str(), prop_string(block, "IdVersion")) {
        ("vfat", Some(version)) => version,
        ("vfat", None) => "FAT".to_owned(),
        _ => kind,
    })
}

/// Discover mounted and unmounted disks from `/proc/self/mounts` and UDisks2.
pub fn list_devices() -> Vec<DiskDevice> {
    let mut devices = Vec::new();
    let mut seen_mounts = HashSet::new();
    let places = Places::read();

    if let Ok(udisks) = list_udisks2(&places) {
        for dev in udisks {
            if let Some(mp) = &dev.mount_point {
                seen_mounts.insert(mp.clone());
            }
            devices.push(dev);
        }
    }

    for m in parse_proc_mounts() {
        if seen_mounts.contains(&m.mount_point) {
            continue;
        }
        if m.mount_point != Path::new("/") && !places.shows(&m.mount_point, &m.fs_type, &m.options)
        {
            continue;
        }
        let is_system = m.mount_point == Path::new("/");
        let (group, protocol_tag) = classify_mount(&m);
        let can_eject = can_user_unmount(&m);
        let name = if is_system {
            tr!("system")
        } else {
            m.mount_point
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| m.mount_point.display().to_string())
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
        let (free_bytes, total_bytes) = space(&m.mount_point)
            .map(|(f, t)| (Some(f), Some(t)))
            .unwrap_or((None, None));
        let id = if m.source.starts_with("/dev/") {
            format!("device:{}", m.source)
        } else {
            meridian_desktop::exec::uri_of_path(&m.mount_point)
        };
        seen_mounts.insert(m.mount_point.clone());
        devices.push(DiskDevice {
            id,
            object_path: None,
            name,
            mount_point: Some(m.mount_point),
            device_path: m.source.starts_with("/dev/").then_some(m.source),
            fs_type: m.fs_type,
            icon_name,
            group,
            is_system,
            is_mounted: true,
            is_encrypted: false,
            can_eject,
            protocol_tag,
            free_bytes,
            total_bytes,
            vfs_mount_id: None,
            remote_uri: None,
            is_saved_server: false,
            subtitle: None,
        });
    }

    devices.sort_by(|a, b| {
        b.is_system
            .cmp(&a.is_system)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    devices
}

struct ProcMount {
    source: String,
    mount_point: PathBuf,
    fs_type: String,
    options: String,
}

fn parse_proc_mounts() -> Vec<ProcMount> {
    let Ok(text) = fs::read_to_string("/proc/self/mounts") else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let mut cols = line.split(' ');
            let source = cols.next()?.to_owned();
            let mp = unescape_mount(cols.next()?);
            let fs_type = cols.next()?.to_owned();
            let options = cols.next()?.to_owned();
            Some(ProcMount {
                source,
                mount_point: mp,
                fs_type,
                options,
            })
        })
        .collect()
}

fn unescape_mount(s: &str) -> PathBuf {
    let mut out = Vec::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..=i + 3]
                .iter()
                .all(|b| (b'0'..=b'7').contains(b))
        {
            let val = u16::from(bytes[i + 1] - b'0') * 64
                + u16::from(bytes[i + 2] - b'0') * 8
                + u16::from(bytes[i + 3] - b'0');
            if let Ok(byte) = u8::try_from(val) {
                out.push(byte);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    PathBuf::from(String::from_utf8_lossy(&out).into_owned())
}

const IGNORED_FS: &[&str] = &[
    "autofs",
    "binfmt_misc",
    "bpf",
    "cgroup",
    "cgroup2",
    "configfs",
    "debugfs",
    "devpts",
    "devtmpfs",
    "efivarfs",
    "fusectl",
    "hugetlbfs",
    "mqueue",
    "nfsd",
    "nsfs",
    "overlay",
    "proc",
    "pstore",
    "rootfs",
    "rpc_pipefs",
    "securityfs",
    "selinuxfs",
    "squashfs",
    "sysfs",
    "tmpfs",
    "tracefs",
    "fuse.portal",
    "fuse.gvfsd-fuse",
];

/// What decides which mounts are the user's to see: where their home is, who they are
/// and what the fstab marks.
struct Places {
    home: PathBuf,
    user: Option<String>,
    fstab: String,
}

impl Places {
    fn read() -> Self {
        Self {
            home: meridian_dirs::home(),
            user: user_name(),
            fstab: fs::read_to_string("/etc/fstab").unwrap_or_default(),
        }
    }

    /// The options the fstab gives what is mounted at `mount_point`.
    fn fstab_options(&self, mount_point: &Path) -> &str {
        self.fstab
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .find_map(|line| {
                let mut fields = line.split_whitespace().skip(1);
                let file = fields.next()?;
                let options = fields.nth(1).unwrap_or("defaults");
                (unescape_mount(file) == mount_point).then_some(options)
            })
            .unwrap_or("")
    }

    /// Whether the mount at `mount_point` is shown, and the user can open it.
    fn shows(&self, mount_point: &Path, fs_type: &str, options: &str) -> bool {
        let options = format!("{options},{}", self.fstab_options(mount_point));
        shown(
            mount_point,
            fs_type,
            &options,
            &self.home,
            self.user.as_deref(),
        ) && rustix::fs::access(
            mount_point,
            rustix::fs::Access::READ_OK | rustix::fs::Access::EXEC_OK,
        )
        .is_ok()
    }
}

/// The name of the user running this, as the system's user database has it.
fn user_name() -> Option<String> {
    let uid = rustix::process::getuid().as_raw();
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut found = std::ptr::null_mut();
    let mut buf = vec![0 as libc::c_char; 4096];
    // SAFETY: entry and buf outlive the call, buf.len() is the room getpwuid_r may use,
    // and pw_name is read only when it found an entry, pointing into buf.
    unsafe {
        let rc = libc::getpwuid_r(
            uid,
            entry.as_mut_ptr(),
            buf.as_mut_ptr(),
            buf.len(),
            &raw mut found,
        );
        if rc != 0 || found.is_null() {
            return std::env::var("USER").ok();
        }
        let name = std::ffi::CStr::from_ptr((*found).pw_name);
        Some(name.to_string_lossy().into_owned())
    }
}

/// Whether a mount is one the user sees among the drives, by the rules file managers
/// share: one of the system's own never, nor one in a hidden folder; one the fstab marks
/// `x-gvfs-hide` neither, and one it marks `x-gvfs-show` always; else what is mounted in
/// /media, in the user's own folder of /run/media, or in their home.
fn shown(
    mount_point: &Path,
    fs_type: &str,
    options: &str,
    home: &Path,
    user: Option<&str>,
) -> bool {
    if IGNORED_FS.contains(&fs_type) {
        return false;
    }
    if mount_point
        .components()
        .any(|c| c.as_os_str().as_bytes().starts_with(b"."))
    {
        return false;
    }
    let marked = |mark: &str| options.split(',').any(|o| o == mark);
    if marked("x-gvfs-hide") {
        return false;
    }
    if marked("x-gvfs-show") {
        return true;
    }
    let in_run_media = user.is_some_and(|user| {
        mount_point.starts_with(Path::new("/run/media").join(user))
            && mount_point.components().count() > 4
    });
    let in_media = mount_point.starts_with("/media") && mount_point != Path::new("/media");
    let in_home = mount_point.starts_with(home) && mount_point != home;
    in_run_media || in_media || in_home
}

pub(crate) fn network_tag(fs_type: &str) -> Option<&'static str> {
    if fs_type != spiral_vfs_common::FSTYPE_MTP
        && let Some(tag) = spiral_vfs_common::tag_from_fstype(fs_type)
    {
        return Some(tag);
    }
    match fs_type {
        "cifs" | "smb3" => Some("SMB"),
        "nfs" | "nfs4" => Some("NFS"),
        "fuse.sshfs" => Some("SFTP"),
        "fuse.rclone" => Some("rclone"),
        "fuse.davfs" | "davfs" => Some("DAV"),
        _ => None,
    }
}

fn classify_mount(m: &ProcMount) -> (DeviceGroup, Option<String>) {
    if let Some(tag) = network_tag(&m.fs_type) {
        return (DeviceGroup::Network, Some(tag.to_owned()));
    }
    if is_mobile_fstype(&m.fs_type) {
        return (DeviceGroup::Removable, None);
    }
    let s = m.mount_point.to_string_lossy();
    if s.starts_with("/run/media/") || s.starts_with("/media/") {
        return (DeviceGroup::Removable, None);
    }
    (DeviceGroup::Local, None)
}

fn can_user_unmount(m: &ProcMount) -> bool {
    let s = m.mount_point.to_string_lossy();
    s.starts_with("/run/media/")
        || s.starts_with("/media/")
        || m.fs_type.starts_with("fuse.")
        || m.options.split(',').any(|o| o == "user" || o == "users")
}

type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;

/// Whether a block is an encrypted container already unlocked: its
/// cleartext block is the one listed, mounted or not.
fn unlocked(ifaces: &HashMap<String, HashMap<String, OwnedValue>>) -> bool {
    ifaces
        .get("org.freedesktop.UDisks2.Encrypted")
        .and_then(|encrypted| encrypted.get("CleartextDevice"))
        .and_then(|v| OwnedObjectPath::try_from(v.try_clone().ok()?).ok())
        .is_some_and(|cleartext| cleartext.as_str() != "/")
}

fn list_udisks2(places: &Places) -> zbus::Result<Vec<DiskDevice>> {
    let conn = zbus::blocking::Connection::system()?;
    let reply = conn.call_method(
        Some("org.freedesktop.UDisks2"),
        "/org/freedesktop/UDisks2",
        Some("org.freedesktop.DBus.ObjectManager"),
        "GetManagedObjects",
        &(),
    )?;
    let objects: ManagedObjects = reply.body().deserialize()?;

    let mut drives: HashMap<String, (bool, String)> = HashMap::new();
    for (path, ifaces) in &objects {
        if let Some(drive) = ifaces.get("org.freedesktop.UDisks2.Drive") {
            let removable = drive
                .get("Removable")
                .and_then(|v| bool::try_from(v).ok())
                .unwrap_or(false)
                || drive
                    .get("Ejectable")
                    .and_then(|v| bool::try_from(v).ok())
                    .unwrap_or(false);
            let model = drive
                .get("Model")
                .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
                .unwrap_or_default();
            drives.insert(path.to_string(), (removable, model));
        }
    }

    let mut out = Vec::new();
    for (path, ifaces) in &objects {
        let Some(block) = ifaces.get("org.freedesktop.UDisks2.Block") else {
            continue;
        };
        let hint_ignore = block
            .get("HintIgnore")
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(false);
        if hint_ignore {
            continue;
        }
        let is_fs = ifaces.contains_key("org.freedesktop.UDisks2.Filesystem");
        let is_encrypted = ifaces.contains_key("org.freedesktop.UDisks2.Encrypted");
        if !is_fs && !is_encrypted || unlocked(ifaces) {
            continue;
        }
        let device_path = block
            .get("Device")
            .and_then(|v| Vec::<u8>::try_from(v.try_clone().ok()?).ok())
            .map(|b| {
                String::from_utf8_lossy(b.split(|&x| x == 0).next().unwrap_or(&[])).into_owned()
            })
            .filter(|s| !s.is_empty());
        let uuid = block
            .get("IdUUID")
            .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
            .filter(|s| !s.is_empty());
        let label = block
            .get("IdLabel")
            .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
            .filter(|s| !s.is_empty());
        let fs_type = block
            .get("IdType")
            .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
            .unwrap_or_default();
        let size = block
            .get("Size")
            .and_then(|v| u64::try_from(v).ok())
            .filter(|&s| s > 0);
        let drive_path = block
            .get("Drive")
            .and_then(|v| OwnedObjectPath::try_from(v.try_clone().ok()?).ok())
            .map(|p| p.to_string());
        let (removable, model) = drive_path
            .as_ref()
            .and_then(|p| drives.get(p))
            .cloned()
            .unwrap_or((false, String::new()));

        let mount_point = ifaces
            .get("org.freedesktop.UDisks2.Filesystem")
            .and_then(|fs| fs.get("MountPoints"))
            .and_then(|v| Vec::<Vec<u8>>::try_from(v.try_clone().ok()?).ok())
            .and_then(|mps| mps.into_iter().next())
            .map(|b| {
                let slice = b.split(|&x| x == 0).next().unwrap_or(&[]);
                PathBuf::from(String::from_utf8_lossy(slice).into_owned())
            });

        let is_system = mount_point.as_deref() == Some(Path::new("/"));
        let is_mounted = mount_point.is_some();
        if let Some(mp) = &mount_point
            && !is_system
            && !places.shows(mp, &fs_type, "")
        {
            continue;
        }
        let id = uuid
            .map(|u| format!("uuid:{u}"))
            .or_else(|| device_path.as_ref().map(|d| format!("device:{d}")))
            .unwrap_or_else(|| path.to_string());
        let name = if is_system {
            tr!("system")
        } else if let Some(l) = label {
            l
        } else if !model.is_empty() {
            model
        } else if let Some(mp) = &mount_point {
            mp.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| mp.display().to_string())
        } else if let Some(s) = size {
            tr!("size-volume", size = crate::prefs::size(s))
        } else {
            tr!("volume")
        };

        let group = if removable {
            DeviceGroup::Removable
        } else {
            DeviceGroup::Local
        };
        let icon_name = if is_encrypted && !is_mounted {
            "drive-harddisk-encrypted".to_owned()
        } else if removable {
            "drive-removable-media".to_owned()
        } else {
            "drive-harddisk".to_owned()
        };
        let (free_bytes, total_bytes) = mount_point
            .as_deref()
            .and_then(space)
            .map(|(f, t)| (Some(f), Some(t)))
            .unwrap_or((None, size));
        let can_eject = !is_system
            && (removable
                || mount_point
                    .as_deref()
                    .is_some_and(|p| p.starts_with("/run/media") || p.starts_with("/media")));

        out.push(DiskDevice {
            id,
            object_path: Some(path.to_string()),
            name,
            mount_point,
            device_path,
            fs_type,
            icon_name,
            group,
            is_system,
            is_mounted,
            is_encrypted,
            can_eject,
            protocol_tag: None,
            free_bytes,
            total_bytes,
            vfs_mount_id: None,
            remote_uri: None,
            is_saved_server: false,
            subtitle: None,
        });
    }
    Ok(out)
}

fn managed_mount_device(mount: &spiral_vfs_common::MountInfo, read_space: bool) -> DiskDevice {
    let mp = PathBuf::from(&mount.mount_path);
    let parsed = spiral_vfs_common::RemoteUri::parse(&mount.uri).ok();
    let (free_bytes, total_bytes) = if read_space {
        space(&mp)
            .map(|(free, total)| (Some(free), Some(total)))
            .unwrap_or((None, None))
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
pub(crate) fn merge_vfs_devices(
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
            .ok()
            .is_some_and(|uri| mounted_ids.contains(uri.mount_id().as_str()));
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

/// Enumerate devices asynchronously on a blocking pool thread, including VFS mounts,
/// discovered unmounted removable MTP devices, and saved network servers.
pub async fn list_devices_async() -> Vec<DiskDevice> {
    let use_network = crate::prefs::use_network();
    let saved = crate::vfs::saved_servers();
    let mounts = crate::vfs::list_mounts()
        .await
        .unwrap_or_else(|_| crate::vfs::cached_mounts());
    let discovered = crate::vfs::list_discovered()
        .await
        .unwrap_or_else(|_| crate::vfs::cached_discovered());
    blocking::unblock(move || {
        merge_vfs_devices(
            list_devices(),
            &mounts,
            &discovered,
            &saved,
            use_network,
            true,
        )
    })
    .await
}

/// Mount a UDisks2 filesystem object, returning its mount point.
pub async fn mount_device(object_path: &str) -> Result<PathBuf, String> {
    let conn = zbus::Connection::system()
        .await
        .map_err(|e| e.to_string())?;
    let opts: HashMap<&str, Value<'_>> = HashMap::new();
    let reply = conn
        .call_method(
            Some("org.freedesktop.UDisks2"),
            object_path,
            Some("org.freedesktop.UDisks2.Filesystem"),
            "Mount",
            &(opts,),
        )
        .await
        .map_err(|e| e.to_string())?;
    let mp: String = reply.body().deserialize().map_err(|e| e.to_string())?;
    Ok(PathBuf::from(mp))
}

fn managed_unmount_target(device: &DiskDevice) -> Option<Result<String, String>> {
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
            .ok_or_else(|| tr!("vfs-service-unavailable")),
    )
}

/// Unmount a managed VFS mount, UDisks2 filesystem object, or fallback FUSE/user mount.
pub async fn unmount_device(device: &DiskDevice) -> Result<(), String> {
    if let Some(target) = managed_unmount_target(device) {
        return crate::vfs::unmount(&target?, false).await;
    }
    if let Some(mp) = device.mount_point.clone() {
        let dev_snapshot = device.clone();
        blocking::unblock(move || {
            if should_empty_trash_on_unmount(&dev_snapshot) {
                crate::trash::empty_drive(&mp);
            }
        })
        .await;
    }
    if let Some(obj) = &device.object_path {
        let conn = zbus::Connection::system()
            .await
            .map_err(|e| e.to_string())?;
        let opts: HashMap<&str, Value<'_>> = HashMap::new();
        conn.call_method(
            Some("org.freedesktop.UDisks2"),
            obj.as_str(),
            Some("org.freedesktop.UDisks2.Filesystem"),
            "Unmount",
            &(opts,),
        )
        .await
        .map_err(|e| e.to_string())?;
        return Ok(());
    }
    if let Some(mp) = &device.mount_point {
        let mp = mp.clone();
        let is_fuse = device.fs_type.starts_with("fuse.");
        blocking::unblock(move || {
            let fuse_ok = is_fuse
                && std::process::Command::new("fusermount3")
                    .arg("-u")
                    .arg(&mp)
                    .status()
                    .is_ok_and(|s| s.success());
            if fuse_ok {
                return Ok(());
            }
            let status = std::process::Command::new("umount")
                .arg(&mp)
                .status()
                .map_err(|e| e.to_string())?;
            if status.success() {
                Ok(())
            } else {
                Err(format!("unmount exited with {status}"))
            }
        })
        .await
    } else {
        Err(tr!("device-is-not-mounted"))
    }
}

/// Unlock an encrypted LUKS device with `passphrase`, returning the cleartext UDisks2 object path.
pub async fn unlock_device(object_path: &str, passphrase: &str) -> Result<String, String> {
    let conn = zbus::Connection::system()
        .await
        .map_err(|e| e.to_string())?;
    let opts: HashMap<&str, Value<'_>> = HashMap::new();
    let reply = conn
        .call_method(
            Some("org.freedesktop.UDisks2"),
            object_path,
            Some("org.freedesktop.UDisks2.Encrypted"),
            "Unlock",
            &(passphrase, opts),
        )
        .await
        .map_err(|e| e.to_string())?;
    let cleartext: OwnedObjectPath = reply.body().deserialize().map_err(|e| e.to_string())?;
    Ok(cleartext.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_s_disk_says_how_full_it_is_and_where_it_is_mounted() {
        let dir = tempfile::tempdir().unwrap();
        let facts = disk_facts(dir.path()).expect("the filesystem's size");
        assert!(facts.size > 0 && facts.used <= facts.size && facts.free <= facts.size);
        let mount = mount_of(dir.path()).expect("a mount over every folder");
        assert!(dir.path().starts_with(&mount.point));
        assert!(
            facts
                .volume
                .contains(&(tr!("mounted-at"), mount.point.display().to_string())),
            "{:?}",
            facts.volume
        );
    }

    #[test]
    fn a_path_is_under_the_mount_deepest_in_it() {
        let table = "/dev/a / btrfs rw 0 0\n/dev/b /home ext4 rw 0 0\n\
                     tmpfs /home/x\\040y tmpfs ro,size=1k 0 0\n";
        let mount = mount_in(table, Path::new("/home/x y/z")).unwrap();
        assert_eq!(mount.point, Path::new("/home/x y"));
        assert_eq!(mount.fstype, "tmpfs");
        assert_eq!(mount.option("size"), Some("1k"));
        let mount = mount_in(table, Path::new("/home/xy")).unwrap();
        assert_eq!(mount.source, "/dev/b");
        assert_eq!(
            mount_in(table, Path::new("/usr")).unwrap().point,
            Path::new("/")
        );
    }

    #[test]
    fn a_mount_s_options_are_read_by_name() {
        let mount = Mount {
            source: "/dev/sda1".to_owned(),
            point: PathBuf::from("/"),
            fstype: "btrfs".to_owned(),
            options: vec![
                "ro".to_owned(),
                "compress=zstd:1".to_owned(),
                "subvol=/root".to_owned(),
            ],
        };
        assert_eq!(mount.option("compress"), Some("zstd:1"));
        assert_eq!(mount.option("subvol"), Some("/root"));
        assert_eq!(mount.option("sub"), None);
        assert!(mount.read_only());
    }

    #[test]
    fn an_encrypted_container_is_unlocked_once_it_has_a_cleartext_block() {
        let container = |cleartext: &str| {
            let path = zbus::zvariant::ObjectPath::try_from(cleartext).unwrap();
            let encrypted = HashMap::from([(
                "CleartextDevice".to_owned(),
                OwnedValue::try_from(Value::from(path)).unwrap(),
            )]);
            HashMap::from([("org.freedesktop.UDisks2.Encrypted".to_owned(), encrypted)])
        };
        assert!(unlocked(&container(
            "/org/freedesktop/UDisks2/block_devices/dm_2d0"
        )));
        assert!(!unlocked(&container("/")));
        assert!(!unlocked(&HashMap::new()));
    }

    #[test]
    fn a_mount_shows_in_media_the_user_s_run_media_and_home_or_when_marked() {
        let home = Path::new("/home/ada");
        let shows =
            |at: &str, options: &str| shown(Path::new(at), "ext4", options, home, Some("ada"));
        assert!(shows("/media/usb", ""));
        assert!(shows("/run/media/ada/STICK", ""));
        assert!(shows("/home/ada/remote", ""));
        assert!(!shows("/run/media/bob/STICK", ""));
        assert!(!shows("/mnt/data", ""));
        assert!(!shows("/home/ada", ""));
        assert!(!shows("/home/ada/.cache/fuse", ""));
        assert!(shows("/mnt/data", "rw,x-gvfs-show"));
        assert!(!shows("/media/usb", "x-gvfs-hide"));
        assert!(!shown(
            Path::new("/media/ram"),
            "tmpfs",
            "",
            home,
            Some("ada")
        ));
    }

    #[test]
    fn the_user_running_this_is_named() {
        assert!(user_name().is_some_and(|name| !name.is_empty()));
    }

    #[test]
    fn fstab_options_are_found_by_the_mount_point() {
        let places = Places {
            home: PathBuf::from("/home/ada"),
            user: Some("ada".into()),
            fstab: "# comment\nUUID=1 /mnt/my\\040data ext4 defaults,x-gvfs-show 0 2\n".into(),
        };
        assert_eq!(
            places.fstab_options(Path::new("/mnt/my data")),
            "defaults,x-gvfs-show"
        );
        assert_eq!(places.fstab_options(Path::new("/mnt/other")), "");
    }

    #[test]
    fn locality_excludes_network_managed_and_mobile_mounts() {
        let root = Path::new("/run/user/1000/spiral-vfs");
        let table = "\
/dev/nvme0n1p2 / btrfs rw 0 0
//nas/media /mnt/smb cifs rw 0 0
//nas/work /mnt/smb3 smb3 rw 0 0
nas:/srv /mnt/nfs nfs rw 0 0
nas:/srv4 /mnt/nfs4 nfs4 rw 0 0
user@host:/ /mnt/sshfs fuse.sshfs rw 0 0
remote: /mnt/rclone fuse.rclone rw 0 0
https://dav.example /mnt/davfs fuse.davfs rw 0 0
https://dav.example /mnt/dav davfs rw 0 0
spiral-smb /tmp/m-smb fuse.spiral-smb rw 0 0
spiral-sftp /tmp/m-sftp fuse.spiral-sftp rw 0 0
spiral-dav /tmp/m-dav fuse.spiral-dav rw 0 0
spiral-davs /tmp/m-davs fuse.spiral-davs rw 0 0
spiral-nfs /tmp/m-nfs fuse.spiral-nfs rw 0 0
spiral-mtp /tmp/m-mtp fuse.spiral-mtp rw 0 0
";
        assert!(is_local_path_with(
            Path::new("/home/ada/file"),
            Some(table),
            Some(root)
        ));
        assert!(!is_local_path_with(
            Path::new("/run/user/1000/spiral-vfs/smb-nas-1234/movie.mkv"),
            Some(table),
            Some(root)
        ));
        assert!(!is_local_path_with(
            Path::new("/tmp/../run/user/1000/spiral-vfs/mtp-phone-99/app"),
            Some(table),
            Some(root)
        ));
        assert!(is_local_path_with(
            Path::new("/run/user/1000/spiral-vfs-other/file"),
            Some(table),
            Some(root)
        ));
        for remote in [
            "/mnt/smb/a",
            "/mnt/smb3/a",
            "/mnt/nfs/a",
            "/mnt/nfs4/a",
            "/mnt/sshfs/a",
            "/mnt/rclone/a",
            "/mnt/davfs/a",
            "/mnt/dav/a",
            "/tmp/m-smb/a",
            "/tmp/m-sftp/a",
            "/tmp/m-dav/a",
            "/tmp/m-davs/a",
            "/tmp/m-nfs/a",
            "/tmp/m-mtp/a",
        ] {
            assert!(
                !is_local_path_with(Path::new(remote), Some(table), Some(root)),
                "{remote} must not be treated as local"
            );
        }
    }

    #[test]
    fn unmount_skips_emptying_trash_for_network_and_mobile_mounts() {
        let root = Path::new("/run/user/1000/spiral-vfs");
        let table = "/dev/sda1 /run/media/ada/USB vfat rw 0 0\n";
        let make = |group: DeviceGroup, fs_type: &str, mp: &str| DiskDevice {
            id: mp.to_owned(),
            object_path: None,
            name: "dev".to_owned(),
            mount_point: Some(PathBuf::from(mp)),
            device_path: None,
            fs_type: fs_type.to_owned(),
            icon_name: String::new(),
            group,
            is_system: false,
            is_mounted: true,
            is_encrypted: false,
            can_eject: true,
            protocol_tag: None,
            free_bytes: None,
            total_bytes: None,
            vfs_mount_id: None,
            remote_uri: None,
            is_saved_server: false,
            subtitle: None,
        };
        let usb = make(DeviceGroup::Removable, "vfat", "/run/media/ada/USB");
        let smb = make(DeviceGroup::Network, "cifs", "/mnt/share");
        let managed_smb = make(
            DeviceGroup::Network,
            "fuse.spiral-smb",
            "/run/user/1000/spiral-vfs/smb-nas-1",
        );
        let mtp = make(
            DeviceGroup::Removable,
            "fuse.spiral-mtp",
            "/run/user/1000/spiral-vfs/mtp-phone-1",
        );
        let jmtp = make(
            DeviceGroup::Removable,
            "fuse.jmtpfs",
            "/run/media/ada/Phone",
        );
        assert!(should_empty_trash_on_unmount_with(
            &usb,
            Some(table),
            Some(root)
        ));
        assert!(!should_empty_trash_on_unmount_with(
            &smb,
            Some(table),
            Some(root)
        ));
        assert!(!should_empty_trash_on_unmount_with(
            &managed_smb,
            Some(table),
            Some(root)
        ));
        assert!(!should_empty_trash_on_unmount_with(
            &mtp,
            Some(table),
            Some(root)
        ));
        assert!(!should_empty_trash_on_unmount_with(
            &jmtp,
            Some(table),
            Some(root)
        ));
    }

    #[test]
    fn merge_vfs_devices_classifies_managed_mounts_mtp_and_saved_servers() {
        let smb_uri = spiral_vfs_common::RemoteUri::parse("smb://nas.local/media").unwrap();
        let other_uri = spiral_vfs_common::RemoteUri::parse("sftp://ada@box.local/srv").unwrap();
        let mounts = vec![spiral_vfs_common::MountInfo {
            id: smb_uri.mount_id(),
            uri: smb_uri.as_str().to_owned(),
            mount_path: "/run/user/1000/spiral-vfs/smb-nas-media-1".into(),
            display_name: "media on nas.local".into(),
            icon_name: "folder-remote-symbolic".into(),
            protocol_tag: "SMB".into(),
            is_removable: false,
            can_copy_range: true,
            has_random_write: true,
            has_xattrs: false,
        }];
        let discovered = vec![spiral_vfs_common::DiscoveredEntry {
            id: "usb-1-2".into(),
            uri: "mtp://usb-001-002/".into(),
            display_name: "Handset".into(),
            icon_name: "phone-symbolic".into(),
            protocol_tag: "MTP".into(),
            is_removable: true,
            bus_device: "1:002".into(),
        }];
        let saved = vec![smb_uri.as_str().to_owned(), other_uri.as_str().to_owned()];

        let merged = merge_vfs_devices(Vec::new(), &mounts, &discovered, &saved, true, false);
        assert_eq!(merged.len(), 3);
        let mounted = merged
            .iter()
            .find(|d| d.vfs_mount_id.as_deref() == Some(smb_uri.mount_id().as_str()))
            .expect("mounted smb");
        assert_eq!(mounted.group, DeviceGroup::Network);
        assert_eq!(mounted.protocol_tag.as_deref(), Some("SMB"));
        assert_eq!(mounted.tooltip(), "smb://nas.local/media");
        assert!(!mounted.is_saved_server);

        let phone = merged
            .iter()
            .find(|d| d.name == "Handset")
            .expect("mtp phone");
        assert_eq!(phone.group, DeviceGroup::Removable);
        assert!(!phone.is_mounted);
        assert_eq!(phone.protocol_tag, None);

        let saved_dev = merged
            .iter()
            .find(|d| d.is_saved_server)
            .expect("saved sftp");
        assert_eq!(saved_dev.group, DeviceGroup::Network);
        assert_eq!(saved_dev.protocol_tag.as_deref(), Some("SFTP"));
        assert_eq!(saved_dev.tooltip(), "sftp://ada@box.local/srv");

        let no_net = merge_vfs_devices(Vec::new(), &mounts, &discovered, &saved, false, false);
        assert_eq!(no_net.len(), 1);
        assert_eq!(no_net[0].name, "Handset");
    }

    #[test]
    fn is_local_following_links_stops_at_non_local_mounts_and_loops() {
        let root = Path::new("/run/user/1000/spiral-vfs");
        let table = "/dev/nvme0n1p2 / btrfs rw 0 0\n//nas/share /mnt/cifs cifs rw 0 0\n";
        let links = HashMap::from([
            (
                PathBuf::from("/home/ada/evil.desktop"),
                PathBuf::from("/run/user/1000/spiral-vfs/smb-nas-1/evil.desktop"),
            ),
            (
                PathBuf::from("/home/ada/remote-dir"),
                PathBuf::from("/mnt/cifs"),
            ),
            (
                PathBuf::from("/home/ada/rel-link"),
                PathBuf::from("../../mnt/cifs/app"),
            ),
            (PathBuf::from("/home/ada/loop-a"), PathBuf::from("loop-b")),
            (PathBuf::from("/home/ada/loop-b"), PathBuf::from("loop-a")),
            (
                PathBuf::from("/home/ada/ok-link"),
                PathBuf::from("/home/ada/bin/tool"),
            ),
        ]);
        let probe = |path: &str| {
            is_local_following_links(Path::new(path), Some(table), Some(root), |candidate| {
                assert!(
                    !candidate.starts_with("/mnt/cifs")
                        && !candidate.starts_with("/run/user/1000/spiral-vfs/smb-nas-1"),
                    "must not probe inside non-local mount: {}",
                    candidate.display()
                );
                links
                    .get(candidate)
                    .cloned()
                    .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))
            })
        };
        assert!(!probe("/home/ada/evil.desktop"));
        assert!(!probe("/home/ada/remote-dir/sub/app"));
        assert!(!probe("/home/ada/rel-link"));
        assert!(!probe("/home/ada/loop-a"));
        assert!(probe("/home/ada/ok-link"));
    }

    #[test]
    fn unescape_mount_handles_valid_and_out_of_range_octal_escapes() {
        assert_eq!(
            unescape_mount("/mnt/my\\040drive"),
            PathBuf::from("/mnt/my drive")
        );
        assert_eq!(
            unescape_mount("/mnt/bad\\777esc"),
            PathBuf::from("/mnt/bad\\777esc")
        );
    }
}
