//! Mounted filesystems, disk space, UDisks2 block devices, and system summary.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use crate::tr;
use futures_util::StreamExt;
use meridian_drives::{
    DriveError, LockOutcome, RemoveOutcome, Volume as ExternalVolume, VolumeState,
};
use meridian_loop::bus::Objects;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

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
                trimmed.clone_into(&mut pretty_os);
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
    #[expect(unsafe_code, reason = "statvfs is only reached through libc")]
    // SAFETY: libc::statvfs fills our zeroed struct for a valid NUL-terminated path.
    unsafe {
        let mut st = std::mem::zeroed::<libc::statvfs>();
        if libc::statvfs(cpath.as_ptr(), &raw mut st) != 0 {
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

/// Caches mount-table lookups across a directory walk so repeated per-folder
/// xattr checks do not reread `/proc/self/mounts`.
pub(crate) struct XattrScope {
    mounts: Option<String>,
    managed_root: Option<PathBuf>,
    cwd: Option<PathBuf>,
    by_dev: HashMap<u64, bool>,
}

impl XattrScope {
    pub(crate) fn new() -> Self {
        Self {
            mounts: fs::read_to_string("/proc/self/mounts").ok(),
            managed_root: managed_mount_root(),
            cwd: std::env::current_dir().ok(),
            by_dev: HashMap::new(),
        }
    }

    pub(crate) fn supports_xattrs(&mut self, dir: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        let dev = fs::metadata(dir).ok().map(|meta| meta.dev());
        self.supports_xattrs_with_dev(dir, dev)
    }

    pub(crate) fn supports_xattrs_with_dev(&mut self, dir: &Path, dev: Option<u64>) -> bool {
        if let Some(has_xattrs) = crate::vfs::has_xattrs_for_path(dir) {
            return has_xattrs;
        }
        if self
            .managed_root
            .as_deref()
            .is_some_and(|root| is_path_within(dir, root))
        {
            return false;
        }
        if let Some(dev_id) = dev
            && let Some(&cached) = self.by_dev.get(&dev_id)
        {
            return cached;
        }
        let abs = if dir.is_absolute() {
            std::borrow::Cow::Borrowed(dir)
        } else if let Some(cwd) = &self.cwd {
            std::borrow::Cow::Owned(cwd.join(dir))
        } else {
            std::borrow::Cow::Borrowed(dir)
        };
        let local = is_local_following_links(
            &abs,
            self.mounts.as_deref(),
            self.managed_root.as_deref(),
            |target| fs::read_link(target),
        );
        if let Some(dev_id) = dev {
            self.by_dev.insert(dev_id, local);
        }
        local
    }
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
    #[expect(unsafe_code, reason = "statvfs is only reached through libc")]
    // SAFETY: libc::statvfs fills our zeroed struct for a valid NUL-terminated path.
    let st = unsafe {
        let mut st = std::mem::zeroed::<libc::statvfs>();
        if libc::statvfs(cpath.as_ptr(), &raw mut st) != 0 {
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
    const BLOCK: &str = "org.freedesktop.UDisks2.Block";
    let conn = zbus::blocking::Connection::system()?;
    let reply = conn.call_method(
        Some("org.freedesktop.UDisks2"),
        "/org/freedesktop/UDisks2",
        Some("org.freedesktop.DBus.ObjectManager"),
        "GetManagedObjects",
        &(),
    )?;
    let objects: Objects = reply.body().deserialize()?;
    let objects: HashMap<String, &HashMap<String, Props>> = objects
        .iter()
        .map(|(path, ifaces)| (path.to_string(), ifaces))
        .collect();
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

/// Last successful UDisks2 managed-object snapshot and parsed devices, kept so
/// transient bus errors never wipe unmounted drives from the list.
static LAST_OBJECTS: Mutex<Option<Objects>> = Mutex::new(None);
static LAST_UDISKS: Mutex<Option<(Vec<DiskDevice>, HashSet<PathBuf>)>> = Mutex::new(None);

const WATCH_COALESCE: Duration = Duration::from_millis(80);
const UDEV_UEVENT_MAGIC: &[u8; 12] = b"libudev\0\xfe\xed\xca\xfe";
const UDEV_MULTICAST_GROUP: u32 = 1 << 1;
/// Matches the kernel/udev netlink uevent datagram buffer cap.
const UEVENT_PACKET_LIMIT: usize = 8192;
/// Bounds main-loop draining per readable wakeup if uevents burst.
const MAX_UEVENTS_PER_WAKE: usize = 64;

/// Keeps UDisks2, `/proc/self/mounts`, and USB hotplug watchers alive while held.
pub struct DeviceWatch {
    _udisks_task: meridian_loop::Task,
    _coalesce_task: meridian_loop::Task,
    _mounts: Option<meridian_loop::Source>,
    _usb_hotplug: Option<meridian_loop::Source>,
}

/// Watches UDisks2 `ObjectManager` (activating `udisksd` on demand),
/// `/proc/self/mounts`, and udev USB hotplug uevents so MTP phones are
/// discovered on arrival even while `spiral-vfsd` is stopped.
pub fn watch_devices(on_change: impl Fn() + 'static) -> DeviceWatch {
    let (tx, rx) = async_channel::bounded::<()>(1);
    let udisks_tx = tx.clone();
    let udisks_task = meridian_loop::Task::start(async move {
        let watched = match meridian_loop::bus::system().await {
            Ok(system) => {
                meridian_loop::bus::watch_objects(
                    &system,
                    meridian_drives::UDISKS_SERVICE,
                    meridian_drives::UDISKS_ROOT,
                    true,
                )
                .await
            }
            Err(err) => Err(err),
        };
        let mut changes = match watched {
            Ok(changes) => Box::pin(changes),
            Err(err) => {
                tracing::debug!("UDisks2 device watcher stopped: {err}");
                return;
            }
        };
        while let Some(objects) = changes.next().await {
            if let Ok(mut guard) = LAST_OBJECTS.lock() {
                *guard = Some(objects);
            }
            let _ = udisks_tx.try_send(());
        }
    });
    let usb_tx = tx.clone();
    let usb_hotplug = open_usb_uevent_socket()
        .and_then(|sock| watch_usb_uevent_fd(sock, true, usb_tx))
        .inspect_err(|err| tracing::debug!("USB hotplug watch unavailable: {err}"))
        .ok();
    let mount_tx = tx;
    let mounts = meridian_files::trash::MountTable::open()
        .and_then(|table| {
            meridian_loop::flagged(table.into(), move || {
                let _ = mount_tx.try_send(());
                true
            })
        })
        .inspect_err(|err| tracing::debug!("mount table watch unavailable: {err}"))
        .ok();
    let coalesce_task = meridian_loop::Task::start(async move {
        while rx.recv().await.is_ok() {
            meridian_loop::sleep(WATCH_COALESCE).await;
            while rx.try_recv().is_ok() {}
            on_change();
        }
    });
    DeviceWatch {
        _udisks_task: udisks_task,
        _coalesce_task: coalesce_task,
        _mounts: mounts,
        _usb_hotplug: usb_hotplug,
    }
}

#[expect(
    unsafe_code,
    reason = "netlink kobject uevent socket setup is only reached through libc"
)]
fn open_usb_uevent_socket() -> std::io::Result<OwnedFd> {
    // SAFETY: fixed netlink socket parameters; negative return turns into an error before wrapping.
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            libc::NETLINK_KOBJECT_UEVENT,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: fd is a freshly created, valid, non-negative file descriptor.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: sockaddr_nl is a C POD struct whose all-zero bit pattern is valid.
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    addr.nl_groups = UDEV_MULTICAST_GROUP;
    // SAFETY: addr is initialized and lives for the duration of bind(2).
    let rc = unsafe {
        libc::bind(
            owned.as_raw_fd(),
            (&raw const addr).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if rc < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(owned)
}

fn watch_usb_uevent_fd(
    sock: OwnedFd,
    require_udev_multicast: bool,
    notify: async_channel::Sender<()>,
) -> std::io::Result<meridian_loop::Source> {
    let read_fd = sock.try_clone()?;
    meridian_loop::readable(sock, move || {
        if drain_usb_uevents(read_fd.as_fd(), require_udev_multicast) {
            let _ = notify.try_send(());
        }
        true
    })
    .map_err(|err| std::io::Error::other(err.to_string()))
}

#[expect(
    unsafe_code,
    reason = "netlink recvfrom for uevent packets is only reached through libc"
)]
fn drain_usb_uevents(fd: BorrowedFd<'_>, require_udev_multicast: bool) -> bool {
    let mut buf = [0u8; UEVENT_PACKET_LIMIT];
    let mut saw_usb = false;
    for _ in 0..MAX_UEVENTS_PER_WAKE {
        // SAFETY: sockaddr_nl is a C POD struct whose all-zero bit pattern is valid.
        let mut src: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        let mut src_len = std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t;
        // SAFETY: buf and src are valid writable buffers matching the passed lengths.
        let rc = unsafe {
            libc::recvfrom(
                fd.as_raw_fd(),
                buf.as_mut_ptr().cast::<libc::c_void>(),
                buf.len(),
                libc::MSG_DONTWAIT,
                (&raw mut src).cast::<libc::sockaddr>(),
                &raw mut src_len,
            )
        };
        if rc < 0 {
            match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::ENOBUFS) => {
                    saw_usb = true;
                    break;
                }
                _ => break,
            }
        }
        if require_udev_multicast
            && (usize::try_from(src_len).unwrap_or(0) < std::mem::size_of::<libc::sockaddr_nl>()
                || src.nl_groups != UDEV_MULTICAST_GROUP)
        {
            continue;
        }
        let len = usize::try_from(rc).unwrap_or(0).min(buf.len());
        if parse_usb_hotplug_uevent(&buf[..len]) {
            saw_usb = true;
        }
    }
    saw_usb
}

fn parse_usb_hotplug_uevent(packet: &[u8]) -> bool {
    if packet.len() < 24 || !packet.starts_with(UDEV_UEVENT_MAGIC) {
        return false;
    }
    let properties_off =
        u32::from_ne_bytes([packet[16], packet[17], packet[18], packet[19]]) as usize;
    let properties_len =
        u32::from_ne_bytes([packet[20], packet[21], packet[22], packet[23]]) as usize;
    let Some(end) = properties_off.checked_add(properties_len) else {
        return false;
    };
    let Some(props) = packet.get(properties_off..end) else {
        return false;
    };
    let mut is_usb = false;
    let mut is_hotplug_action = false;
    for entry in props.split(|&b| b == 0) {
        let Ok(text) = std::str::from_utf8(entry) else {
            continue;
        };
        let Some((key, value)) = text.split_once('=') else {
            continue;
        };
        match key {
            "SUBSYSTEM" => is_usb = value == "usb",
            "ACTION" => is_hotplug_action = matches!(value, "add" | "change" | "bind" | "remove"),
            _ => {}
        }
    }
    is_usb && is_hotplug_action
}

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
fn list_devices_from(
    fetched: zbus::Result<Objects>,
    proc_mounts: &[ProcMount],
    places: &Places,
    cache: &Mutex<Option<(Vec<DiskDevice>, HashSet<PathBuf>)>>,
) -> Vec<DiskDevice> {
    list_devices_from_with_space(fetched, proc_mounts, places, cache, true)
}

fn list_devices_from_with_space(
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
    #[expect(unsafe_code, reason = "getpwuid_r is only reached through libc")]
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

static SYSTEM_CONN: Mutex<Option<zbus::blocking::Connection>> = Mutex::new(None);

fn system_blocking_connection() -> zbus::Result<zbus::blocking::Connection> {
    let mut guard = SYSTEM_CONN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(conn) = guard.as_ref()
        && !conn.inner().is_closed()
    {
        return Ok(conn.clone());
    }
    let fresh = zbus::blocking::Connection::system()?;
    *guard = Some(fresh.clone());
    Ok(fresh)
}

fn drop_system_blocking_connection() {
    let mut guard = SYSTEM_CONN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = None;
}

fn fetch_udisks2_objects() -> zbus::Result<Objects> {
    let call = |conn: &zbus::blocking::Connection| -> zbus::Result<Objects> {
        let reply = conn.call_method(
            Some(meridian_drives::UDISKS_SERVICE),
            meridian_drives::UDISKS_ROOT,
            Some("org.freedesktop.DBus.ObjectManager"),
            "GetManagedObjects",
            &(),
        )?;
        reply.body().deserialize()
    };
    let conn = system_blocking_connection()?;
    if let Ok(objects) = call(&conn) {
        Ok(objects)
    } else {
        drop_system_blocking_connection();
        let fresh = system_blocking_connection()?;
        call(&fresh)
    }
}

fn has_connected_mtp_usb() -> bool {
    has_connected_mtp_usb_in(Path::new("/sys/bus/usb/devices"))
}

fn has_connected_mtp_usb_in(root: &Path) -> bool {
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

fn is_probable_mtp_sysfs_interface(path: &Path) -> bool {
    let Ok(class_raw) = fs::read_to_string(path.join("bInterfaceClass")) else {
        return false;
    };
    let Ok(class) = u8::from_str_radix(class_raw.trim(), 16) else {
        return false;
    };
    if class == 0x06 {
        let sub = fs::read_to_string(path.join("bInterfaceSubClass"))
            .ok()
            .and_then(|s| u8::from_str_radix(s.trim(), 16).ok());
        let proto = fs::read_to_string(path.join("bInterfaceProtocol"))
            .ok()
            .and_then(|s| u8::from_str_radix(s.trim(), 16).ok());
        if sub == Some(0x01) && proto == Some(0x01) {
            return true;
        }
    }
    matches!(class, 0x06 | 0xff)
        && fs::read_to_string(path.join("interface"))
            .is_ok_and(|label| label.to_ascii_lowercase().contains("mtp"))
}

fn proc_options<'a>(mount_point: &Path, proc_mounts: &'a [ProcMount]) -> &'a str {
    proc_mounts
        .iter()
        .find(|mount| mount.mount_point == mount_point)
        .map_or("", |mount| mount.options.as_str())
}

fn is_gvfs_hidden(mount_point: &Path, proc_mounts: &[ProcMount], places: &Places) -> bool {
    let live = proc_options(mount_point, proc_mounts);
    let fstab = places.fstab_options(mount_point);
    live.split(',')
        .chain(fstab.split(','))
        .any(|opt| opt == "x-gvfs-hide")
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

fn device_from_volume(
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

fn resolve_holder_names(pids: Vec<u32>) -> Vec<String> {
    let own = std::process::id();
    let mut names = Vec::new();
    for pid in pids {
        let name = if pid == own {
            "Spiral".to_owned()
        } else {
            let Ok(raw) = fs::read_to_string(format!("/proc/{pid}/comm")) else {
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

fn sync_before_unmount(mount_point: &Path, force: bool) {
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

async fn unmount_fallback(device: &DiskDevice) -> Result<UnmountOutcome, UnmountError> {
    let Some(mp) = device.mount_point.clone() else {
        return Err(UnmountError::Failed(tr!("device-is-not-mounted")));
    };
    let is_fuse = device.fs_type.starts_with("fuse.");
    blocking::unblock(move || {
        let fuse_ok = is_fuse
            && std::process::Command::new("fusermount3")
                .arg("-u")
                .arg(&mp)
                .status()
                .is_ok_and(|s| s.success());
        if fuse_ok {
            return Ok(UnmountOutcome::Unmounted);
        }
        let status = std::process::Command::new("umount")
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

#[cfg(test)]
mod tests {
    use zbus::zvariant::Value;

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
            drive_path: None,
            encrypted_path: None,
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

    fn obj_path(path: &str) -> OwnedObjectPath {
        OwnedObjectPath::try_from(path.to_owned()).unwrap()
    }

    fn bytes_nul(text: &str) -> Vec<u8> {
        let mut out = text.as_bytes().to_vec();
        out.push(0);
        out
    }

    fn val<T: Into<Value<'static>>>(v: T) -> OwnedValue {
        OwnedValue::try_from(v.into()).unwrap()
    }

    fn sample_usb_ssd_objects() -> Objects {
        let mut objects: Objects = HashMap::new();
        let usb_drive = obj_path("/org/freedesktop/UDisks2/drives/usb_ssd");
        objects.insert(
            usb_drive.clone(),
            HashMap::from([(
                meridian_drives::DRIVE_IFACE.to_owned(),
                HashMap::from([
                    ("ConnectionBus".to_owned(), val("usb")),
                    ("CanPowerOff".to_owned(), val(true)),
                    ("Removable".to_owned(), val(false)),
                    ("Ejectable".to_owned(), val(false)),
                    ("Model".to_owned(), val("Portable SSD")),
                ]),
            )]),
        );
        // Partition 1: mounted at /mnt/backup with HintSystem=true (must NOT vanish on mount!)
        let part1 = obj_path("/org/freedesktop/UDisks2/block_devices/sdb1");
        objects.insert(
            part1,
            HashMap::from([
                (
                    meridian_drives::BLOCK_IFACE.to_owned(),
                    HashMap::from([
                        ("Device".to_owned(), val(bytes_nul("/dev/sdb1"))),
                        ("IdUUID".to_owned(), val("uuid-p1")),
                        ("IdLabel".to_owned(), val("Backup")),
                        ("IdType".to_owned(), val("ext4")),
                        ("HintSystem".to_owned(), val(true)),
                        ("Drive".to_owned(), val(usb_drive.clone())),
                    ]),
                ),
                (
                    meridian_drives::FILESYSTEM_IFACE.to_owned(),
                    HashMap::from([(
                        "MountPoints".to_owned(),
                        val(vec![bytes_nul("/mnt/backup")]),
                    )]),
                ),
            ]),
        );
        // Partition 2: unlocked LUKS backing block + cleartext block on the same drive
        let part2_enc = obj_path("/org/freedesktop/UDisks2/block_devices/sdb2");
        let part2_clear = obj_path("/org/freedesktop/UDisks2/block_devices/dm_0");
        objects.insert(
            part2_enc.clone(),
            HashMap::from([
                (
                    meridian_drives::BLOCK_IFACE.to_owned(),
                    HashMap::from([
                        ("Device".to_owned(), val(bytes_nul("/dev/sdb2"))),
                        ("Drive".to_owned(), val(usb_drive)),
                    ]),
                ),
                (
                    meridian_drives::ENCRYPTED_IFACE.to_owned(),
                    HashMap::from([("CleartextDevice".to_owned(), val(part2_clear.clone()))]),
                ),
            ]),
        );
        objects.insert(
            part2_clear,
            HashMap::from([
                (
                    meridian_drives::BLOCK_IFACE.to_owned(),
                    HashMap::from([
                        ("Device".to_owned(), val(bytes_nul("/dev/dm-0"))),
                        ("IdUUID".to_owned(), val("uuid-secret")),
                        ("IdLabel".to_owned(), val("Vault")),
                        ("IdType".to_owned(), val("ext4")),
                        ("Drive".to_owned(), val(obj_path("/"))),
                        ("CryptoBackingDevice".to_owned(), val(part2_enc)),
                    ]),
                ),
                (
                    meridian_drives::FILESYSTEM_IFACE.to_owned(),
                    HashMap::from([(
                        "MountPoints".to_owned(),
                        val(vec![bytes_nul("/run/media/ada/Vault")]),
                    )]),
                ),
            ]),
        );
        objects
    }

    fn append_nvme_objects(objects: &mut Objects) {
        // Unmounted EFI System Partition must be filtered out while an unmounted
        // internal data partition with HintSystem=true stays visible, and a
        // plain /mnt mount without x-gvfs-show stays hidden.
        let nvme_drive = obj_path("/org/freedesktop/UDisks2/drives/nvme0");
        objects.insert(
            nvme_drive.clone(),
            HashMap::from([(
                meridian_drives::DRIVE_IFACE.to_owned(),
                HashMap::from([
                    ("ConnectionBus".to_owned(), val("pci")),
                    ("Removable".to_owned(), val(false)),
                    ("Ejectable".to_owned(), val(false)),
                    ("CanPowerOff".to_owned(), val(false)),
                ]),
            )]),
        );
        let efi = obj_path("/org/freedesktop/UDisks2/block_devices/nvme0n1p1");
        objects.insert(
            efi,
            HashMap::from([
                (
                    meridian_drives::BLOCK_IFACE.to_owned(),
                    HashMap::from([
                        ("Device".to_owned(), val(bytes_nul("/dev/nvme0n1p1"))),
                        ("IdLabel".to_owned(), val("EFI")),
                        ("IdType".to_owned(), val("vfat")),
                        ("HintSystem".to_owned(), val(true)),
                        ("Drive".to_owned(), val(nvme_drive.clone())),
                    ]),
                ),
                (
                    meridian_drives::PARTITION_IFACE.to_owned(),
                    HashMap::from([(
                        "Type".to_owned(),
                        val("c12a7328-f81f-11d2-ba4b-00a0c93ec93b"),
                    )]),
                ),
                (
                    meridian_drives::FILESYSTEM_IFACE.to_owned(),
                    HashMap::from([("MountPoints".to_owned(), val(Vec::<Vec<u8>>::new()))]),
                ),
            ]),
        );
        let internal_data = obj_path("/org/freedesktop/UDisks2/block_devices/nvme0n1p4");
        objects.insert(
            internal_data,
            HashMap::from([
                (
                    meridian_drives::BLOCK_IFACE.to_owned(),
                    HashMap::from([
                        ("Device".to_owned(), val(bytes_nul("/dev/nvme0n1p4"))),
                        ("IdUUID".to_owned(), val("uuid-win")),
                        ("IdLabel".to_owned(), val("Windows")),
                        ("IdType".to_owned(), val("ntfs")),
                        ("HintSystem".to_owned(), val(true)),
                        ("Drive".to_owned(), val(nvme_drive.clone())),
                    ]),
                ),
                (
                    meridian_drives::FILESYSTEM_IFACE.to_owned(),
                    HashMap::from([("MountPoints".to_owned(), val(Vec::<Vec<u8>>::new()))]),
                ),
            ]),
        );
        let mnt_data = obj_path("/org/freedesktop/UDisks2/block_devices/nvme0n1p5");
        objects.insert(
            mnt_data,
            HashMap::from([
                (
                    meridian_drives::BLOCK_IFACE.to_owned(),
                    HashMap::from([
                        ("Device".to_owned(), val(bytes_nul("/dev/nvme0n1p5"))),
                        ("IdUUID".to_owned(), val("uuid-mnt")),
                        ("IdLabel".to_owned(), val("Archive")),
                        ("IdType".to_owned(), val("btrfs")),
                        ("HintSystem".to_owned(), val(true)),
                        ("Drive".to_owned(), val(nvme_drive)),
                    ]),
                ),
                (
                    meridian_drives::FILESYSTEM_IFACE.to_owned(),
                    HashMap::from([(
                        "MountPoints".to_owned(),
                        val(vec![bytes_nul("/mnt/archive")]),
                    )]),
                ),
            ]),
        );
    }

    #[test]
    fn external_usb_ssd_luks_siblings_and_transient_error_cache() {
        let mut objects = sample_usb_ssd_objects();
        append_nvme_objects(&mut objects);

        let places = Places {
            home: PathBuf::from("/home/ada"),
            user: Some("ada".to_owned()),
            fstab: String::new(),
        };
        let cache = Mutex::new(None);
        let devices = list_devices_from(Ok(objects), &[], &places, &cache);
        assert_eq!(
            devices.len(),
            3,
            "EFI and /mnt hidden, outer LUKS hidden, unmounted internal kept: {devices:?}"
        );
        let windows = devices
            .iter()
            .find(|d| d.name == "Windows")
            .expect("unmounted internal Windows partition");
        assert_eq!(windows.group, DeviceGroup::Local);
        assert!(!windows.is_mounted);
        assert!(!windows.is_external());

        let backup = devices.iter().find(|d| d.name == "Backup").expect("Backup");
        assert_eq!(backup.group, DeviceGroup::Removable);
        assert!(backup.can_power_off);
        assert!(backup.has_active_siblings);
        assert_eq!(
            backup.mount_point.as_deref(),
            Some(Path::new("/mnt/backup"))
        );

        let vault = devices.iter().find(|d| d.name == "Vault").expect("Vault");
        assert_eq!(vault.group, DeviceGroup::Removable);
        assert!(!vault.is_encrypted);
        assert_eq!(
            vault.encrypted_path.as_deref(),
            Some("/org/freedesktop/UDisks2/block_devices/sdb2")
        );
        assert_eq!(
            vault.drive_path.as_deref(),
            Some("/org/freedesktop/UDisks2/drives/usb_ssd")
        );
        assert!(vault.has_active_siblings);
        let vol = vault.to_volume().expect("round-trip volume");
        assert_eq!(
            vol.encrypted.as_ref().map(|p| p.as_str()),
            Some("/org/freedesktop/UDisks2/block_devices/sdb2")
        );

        let cached = list_devices_from(
            Err(zbus::Error::Failure("bus temporarily unavailable".into())),
            &[],
            &places,
            &cache,
        );
        assert_eq!(cached.len(), 3);
        assert!(cached.iter().any(|d| d.name == "Backup"));
        assert!(cached.iter().any(|d| d.name == "Vault"));
        assert!(cached.iter().any(|d| d.name == "Windows"));
    }

    #[test]
    fn to_volume_omits_drive_when_device_cannot_safely_remove() {
        let mut dev = DiskDevice {
            id: "uuid:internal-data".into(),
            object_path: Some("/org/freedesktop/UDisks2/block_devices/nvme0n1p3".into()),
            drive_path: Some("/org/freedesktop/UDisks2/drives/nvme0".into()),
            encrypted_path: None,
            name: "Data".into(),
            mount_point: Some(PathBuf::from("/media/Data")),
            device_path: Some("/dev/nvme0n1p3".into()),
            fs_type: "ext4".into(),
            icon_name: "drive-harddisk".into(),
            group: DeviceGroup::Local,
            is_system: false,
            is_mounted: true,
            is_encrypted: false,
            can_eject: true,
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
        };
        assert_eq!(dev.to_volume().unwrap().drive, None);

        dev.can_power_off = true;
        assert_eq!(
            dev.to_volume().unwrap().drive.as_ref().map(|p| p.as_str()),
            Some("/org/freedesktop/UDisks2/drives/nvme0")
        );
    }

    #[test]
    fn device_op_shows_spinner_for_ejecting_and_locking_and_holders_keep_own_pid() {
        assert!(DeviceOp::Ejecting.shows_spinner());
        assert!(DeviceOp::Locking.shows_spinner());
        assert!(DeviceOp::WaitingForTransfers.shows_spinner());
        assert_eq!(
            DeviceOp::Ejecting.status_label(),
            Some(crate::tr!("drive-op-ejecting"))
        );
        assert_eq!(
            DeviceOp::Locking.status_label(),
            Some(crate::tr!("drive-op-locking"))
        );
        assert_eq!(
            DeviceOp::WaitingForTransfers.status_label(),
            Some(crate::tr!("drive-op-waiting-transfers"))
        );
        let own_holders = resolve_holder_names(vec![std::process::id()]);
        assert!(
            !own_holders.is_empty(),
            "Spiral holding a non-transfer fd must appear in holder names"
        );

        let dir = tempfile::tempdir().unwrap();
        let dev = DiskDevice {
            id: "uuid:usb".into(),
            object_path: Some("/org/freedesktop/UDisks2/block_devices/sdb1".into()),
            drive_path: None,
            encrypted_path: None,
            name: "USB".into(),
            mount_point: Some(dir.path().to_path_buf()),
            device_path: Some("/dev/sdb1".into()),
            fs_type: "vfat".into(),
            icon_name: "drive-removable-media".into(),
            group: DeviceGroup::Removable,
            is_system: false,
            is_mounted: true,
            is_encrypted: false,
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
        };
        assert!(
            dev.tooltip_with_op(Some(DeviceOp::Ejecting))
                .contains(&crate::tr!("drive-op-ejecting"))
        );
        sync_before_unmount(dir.path(), true);
    }

    fn insert_internal_drive(objects: &mut Objects, name: &str) -> OwnedObjectPath {
        let path = obj_path(&format!("/org/freedesktop/UDisks2/drives/{name}"));
        objects.insert(
            path.clone(),
            HashMap::from([(
                meridian_drives::DRIVE_IFACE.to_owned(),
                HashMap::from([
                    ("ConnectionBus".to_owned(), val("pci")),
                    ("Removable".to_owned(), val(false)),
                    ("Ejectable".to_owned(), val(false)),
                    ("CanPowerOff".to_owned(), val(false)),
                ]),
            )]),
        );
        path
    }

    fn insert_fs_block(
        objects: &mut Objects,
        object: &str,
        block_props: Vec<(&str, OwnedValue)>,
        mounts: &[&str],
    ) {
        let block = block_props
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect();
        let mount_points: Vec<Vec<u8>> = mounts.iter().map(|m| bytes_nul(m)).collect();
        objects.insert(
            obj_path(object),
            HashMap::from([
                (meridian_drives::BLOCK_IFACE.to_owned(), block),
                (
                    meridian_drives::FILESYSTEM_IFACE.to_owned(),
                    HashMap::from([("MountPoints".to_owned(), val(mount_points))]),
                ),
            ]),
        );
    }

    fn insert_luks_block(
        objects: &mut Objects,
        object: &str,
        block_props: Vec<(&str, OwnedValue)>,
        cleartext: Option<&OwnedObjectPath>,
    ) -> OwnedObjectPath {
        let path = obj_path(object);
        let block = block_props
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect();
        let cleartext_val = cleartext.cloned().unwrap_or_else(|| obj_path("/"));
        objects.insert(
            path.clone(),
            HashMap::from([
                (meridian_drives::BLOCK_IFACE.to_owned(), block),
                (
                    meridian_drives::ENCRYPTED_IFACE.to_owned(),
                    HashMap::from([("CleartextDevice".to_owned(), val(cleartext_val))]),
                ),
            ]),
        );
        path
    }

    fn proc_mount(
        source: &str,
        mount_point: impl Into<PathBuf>,
        fs_type: &str,
        options: &str,
    ) -> ProcMount {
        ProcMount {
            source: source.to_owned(),
            mount_point: mount_point.into(),
            fs_type: fs_type.to_owned(),
            options: options.to_owned(),
        }
    }

    fn sample_volume(mount_point: Option<&str>, name: &str, size: u64) -> ExternalVolume {
        let state = match mount_point {
            Some(mp) => VolumeState::Mounted {
                mount_point: PathBuf::from(mp),
                mount_points: vec![PathBuf::from(mp)],
            },
            None => VolumeState::Unmounted,
        };
        ExternalVolume {
            object_path: obj_path("/org/freedesktop/UDisks2/block_devices/nvme0n1p9"),
            device: PathBuf::from("/dev/nvme0n1p9"),
            uuid: "uuid-sample".to_owned(),
            label: name.to_owned(),
            fs_type: "ext4".to_owned(),
            size,
            name: name.to_owned(),
            icon: "drive-harddisk".to_owned(),
            state,
            drive: Some(obj_path("/org/freedesktop/UDisks2/drives/nvme0")),
            encrypted: None,
            removable: false,
            ejectable: false,
            can_power_off: false,
            read_only: false,
        }
    }

    fn default_places() -> Places {
        Places {
            home: PathBuf::from("/home/ada"),
            user: Some("ada".to_owned()),
            fstab: String::new(),
        }
    }

    #[test]
    fn internal_btrfs_root_deduplicates_multi_mount_proc_entries() {
        let mut objects: Objects = HashMap::new();
        let nvme = insert_internal_drive(&mut objects, "nvme0");
        insert_fs_block(
            &mut objects,
            "/org/freedesktop/UDisks2/block_devices/nvme0n1p2",
            vec![
                ("Device", val(bytes_nul("/dev/nvme0n1p2"))),
                ("IdUUID", val("uuid-root")),
                ("IdLabel", val("fedora")),
                ("IdType", val("btrfs")),
                ("HintSystem", val(true)),
                ("Drive", val(nvme)),
            ],
            &["/home", "/"],
        );
        let proc_mounts = vec![
            proc_mount("/dev/nvme0n1p2", "/", "btrfs", "rw,subvol=/root"),
            proc_mount("/dev/nvme0n1p2", "/home", "btrfs", "rw,subvol=/home"),
        ];
        let devices = list_devices_from(
            Ok(objects),
            &proc_mounts,
            &default_places(),
            &Mutex::new(None),
        );
        assert_eq!(devices.len(), 1, "root must not duplicate: {devices:?}");
        let root = &devices[0];
        assert_eq!(root.group, DeviceGroup::Local);
        assert!(root.is_system);
        assert_eq!(root.name, tr!("system"));
        assert_eq!(root.mount_point.as_deref(), Some(Path::new("/")));
        assert!(!root.can_eject);
        assert!(!root.can_lock());
    }

    #[test]
    fn internal_locked_luks_volume_preserves_local_metadata() {
        let mut objects: Objects = HashMap::new();
        let nvme = insert_internal_drive(&mut objects, "nvme0");
        insert_luks_block(
            &mut objects,
            "/org/freedesktop/UDisks2/block_devices/nvme0n1p3",
            vec![
                ("Device", val(bytes_nul("/dev/nvme0n1p3"))),
                ("IdUUID", val("uuid-safe")),
                ("IdLabel", val("Safe")),
                ("HintSystem", val(true)),
                ("Drive", val(nvme)),
            ],
            None,
        );
        let devices = list_devices_from(Ok(objects), &[], &default_places(), &Mutex::new(None));
        assert_eq!(
            devices.len(),
            1,
            "locked internal LUKS visible: {devices:?}"
        );

        let safe = &devices[0];
        assert_eq!(safe.group, DeviceGroup::Local);
        assert!(safe.is_encrypted);
        assert_eq!(
            safe.encrypted_path.as_deref(),
            Some("/org/freedesktop/UDisks2/block_devices/nvme0n1p3")
        );
        assert_eq!(
            safe.drive_path.as_deref(),
            Some("/org/freedesktop/UDisks2/drives/nvme0")
        );
        assert!(!safe.can_lock() && !safe.can_eject);
        let safe_vol = safe.to_volume().expect("safe volume");
        assert_eq!(safe_vol.drive, None);
        assert_eq!(
            safe_vol.encrypted.as_ref().map(|p| p.as_str()),
            Some("/org/freedesktop/UDisks2/block_devices/nvme0n1p3")
        );
    }

    #[test]
    fn internal_unlocked_luks_volume_hides_outer_block_and_can_lock() {
        let mut objects: Objects = HashMap::new();
        let nvme = insert_internal_drive(&mut objects, "nvme0");
        let clear_path = obj_path("/org/freedesktop/UDisks2/block_devices/dm_1");
        let backing_path = insert_luks_block(
            &mut objects,
            "/org/freedesktop/UDisks2/block_devices/nvme0n1p4",
            vec![
                ("Device", val(bytes_nul("/dev/nvme0n1p4"))),
                ("HintSystem", val(true)),
                ("Drive", val(nvme)),
            ],
            Some(&clear_path),
        );
        insert_fs_block(
            &mut objects,
            clear_path.as_str(),
            vec![
                ("Device", val(bytes_nul("/dev/dm-1"))),
                ("IdUUID", val("uuid-secret")),
                ("IdLabel", val("Secret")),
                ("IdType", val("ext4")),
                ("HintSystem", val(true)),
                ("Drive", val(obj_path("/"))),
                ("CryptoBackingDevice", val(backing_path.clone())),
            ],
            &[],
        );
        let devices = list_devices_from(Ok(objects), &[], &default_places(), &Mutex::new(None));
        assert_eq!(devices.len(), 1, "outer unlocked block hidden: {devices:?}");

        let secret = &devices[0];
        assert_eq!(secret.group, DeviceGroup::Local);
        assert!(!secret.is_encrypted && secret.can_lock() && !secret.can_eject);
        assert_eq!(
            secret.encrypted_path.as_deref(),
            Some(backing_path.as_str())
        );
        assert_eq!(
            secret.drive_path.as_deref(),
            Some("/org/freedesktop/UDisks2/drives/nvme0")
        );
        let secret_vol = secret.to_volume().expect("secret volume");
        assert_eq!(secret_vol.drive, None);
        assert_eq!(secret_vol.encrypted.as_ref(), Some(&backing_path));
    }

    fn insert_internal_ext4(
        objects: &mut Objects,
        nvme: &OwnedObjectPath,
        part: usize,
        label: &str,
        mount_point: &Path,
    ) {
        let dev = format!("/dev/nvme0n1p{part}");
        insert_fs_block(
            objects,
            &format!("/org/freedesktop/UDisks2/block_devices/nvme0n1p{part}"),
            vec![
                ("Device", val(bytes_nul(&dev))),
                ("IdUUID", val(format!("uuid-{part}"))),
                ("IdLabel", val(label.to_owned())),
                ("IdType", val("ext4")),
                ("HintSystem", val(true)),
                ("Drive", val(nvme.clone())),
            ],
            &[mount_point.to_str().unwrap()],
        );
    }

    #[test]
    fn internal_mounted_visibility_and_proc_mount_deduplication() {
        let dir = tempfile::Builder::new()
            .prefix("spiral-disks-")
            .tempdir()
            .unwrap();
        let home_dir = dir.path().join("home");
        let in_home = home_dir.join("projects");
        let fstab_dir = dir.path().join("archive");
        let hidden_mnt = dir.path().join("mnt_hidden");
        for path in [&in_home, &fstab_dir, &hidden_mnt] {
            fs::create_dir_all(path).unwrap();
        }
        let mut objects: Objects = HashMap::new();
        let nvme = insert_internal_drive(&mut objects, "nvme0");
        insert_internal_ext4(&mut objects, &nvme, 5, "Projects", &in_home);
        insert_internal_ext4(&mut objects, &nvme, 6, "Archive", &fstab_dir);
        insert_internal_ext4(&mut objects, &nvme, 7, "Hidden", &hidden_mnt);
        let proc_mounts = vec![
            proc_mount("/dev/nvme0n1p5", &in_home, "ext4", "rw"),
            proc_mount("/dev/nvme0n1p6", &fstab_dir, "ext4", "rw"),
            proc_mount("/dev/nvme0n1p7", &hidden_mnt, "ext4", "rw"),
        ];
        let places = Places {
            home: home_dir,
            user: Some("ada".to_owned()),
            fstab: format!(
                "/dev/nvme0n1p6 {} ext4 defaults,x-gvfs-show 0 2\n",
                fstab_dir.display()
            ),
        };
        let devices = list_devices_from(Ok(objects), &proc_mounts, &places, &Mutex::new(None));
        assert_eq!(
            devices.len(),
            2,
            "hidden mount excluded, shown deduped: {devices:?}"
        );
        for expected in ["Projects", "Archive"] {
            let dev = devices.iter().find(|d| d.name == expected).expect(expected);
            assert_eq!(dev.group, DeviceGroup::Local);
            assert!(dev.is_mounted && !dev.can_eject);
        }
    }

    #[test]
    fn device_from_volume_sets_local_can_eject_and_fallback_names() {
        let run_media = device_from_volume(
            sample_volume(Some("/run/media/ada/Data"), "Data", 1024),
            DeviceGroup::Local,
            false,
        );
        assert!(run_media.can_eject);

        let media = device_from_volume(
            sample_volume(Some("/media/Data"), "Data", 1024),
            DeviceGroup::Local,
            false,
        );
        assert!(media.can_eject);

        let root = device_from_volume(
            sample_volume(Some("/"), "fedora", 1024),
            DeviceGroup::Local,
            false,
        );
        assert!(root.is_system);
        assert!(!root.can_eject);
        assert_eq!(root.name, tr!("system"));

        let in_home = device_from_volume(
            sample_volume(Some("/home/ada/Data"), "Data", 1024),
            DeviceGroup::Local,
            false,
        );
        assert!(!in_home.can_eject);

        let sized = device_from_volume(
            sample_volume(None, "", 2_000_000_000),
            DeviceGroup::Local,
            false,
        );
        assert!(!sized.can_eject);
        assert_eq!(
            sized.name,
            tr!("size-volume", size = crate::prefs::size(2_000_000_000))
        );

        let unnamed = device_from_volume(sample_volume(None, "", 0), DeviceGroup::Local, false);
        assert!(!unnamed.can_eject);
        assert_eq!(unnamed.name, tr!("volume"));
    }

    #[test]
    fn bind_mounts_sharing_block_device_receive_unique_ids() {
        let dir = tempfile::Builder::new()
            .prefix("spiral-bind-mounts-")
            .tempdir()
            .unwrap();
        let home_dir = dir.path().join("home");
        let temp_mp = home_dir.join("TEMP");
        let pics_mp = home_dir.join("Pictures");
        let solo_mp = home_dir.join("Solo");
        for path in [&temp_mp, &pics_mp, &solo_mp] {
            fs::create_dir_all(path).unwrap();
        }
        let proc_mounts = vec![
            proc_mount("/dev/mapper/cryptroot", "/", "btrfs", "rw,subvol=/@"),
            proc_mount(
                "/dev/mapper/cryptroot",
                &temp_mp,
                "btrfs",
                "rw,subvol=/@home",
            ),
            proc_mount(
                "/dev/mapper/cryptroot",
                &pics_mp,
                "btrfs",
                "rw,subvol=/@home",
            ),
            proc_mount("/dev/sdb1", &solo_mp, "ext4", "rw"),
        ];
        let places = Places {
            home: home_dir,
            user: Some("ada".to_owned()),
            fstab: String::new(),
        };
        let devices = list_devices_from(
            Err(zbus::Error::Failure("no udisks".into())),
            &proc_mounts,
            &places,
            &Mutex::new(None),
        );
        assert_eq!(
            devices.len(),
            4,
            "expected root + 2 binds + solo: {devices:?}"
        );
        let unique_ids: HashSet<&str> = devices.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(
            unique_ids.len(),
            devices.len(),
            "bind mounts sharing a backing device must have distinct ids: {devices:?}"
        );
        let root = devices.iter().find(|d| d.is_system).expect("root");
        assert_eq!(root.id, "device:/dev/mapper/cryptroot");
        let solo = devices.iter().find(|d| d.name == "Solo").expect("solo");
        assert_eq!(solo.id, "device:/dev/sdb1");
    }

    #[test]
    fn has_connected_mtp_usb_matches_still_image_and_vendor_mtp_interfaces() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!has_connected_mtp_usb_in(dir.path()));

        let storage = dir.path().join("1-1:1.0");
        fs::create_dir_all(&storage).unwrap();
        fs::write(storage.join("bInterfaceClass"), "08\n").unwrap();
        fs::write(storage.join("bInterfaceSubClass"), "06\n").unwrap();
        fs::write(storage.join("bInterfaceProtocol"), "50\n").unwrap();
        fs::write(storage.join("interface"), "MTP\n").unwrap();
        assert!(!has_connected_mtp_usb_in(dir.path()));

        let vendor_other = dir.path().join("1-1:1.1");
        fs::create_dir_all(&vendor_other).unwrap();
        fs::write(vendor_other.join("bInterfaceClass"), "ff\n").unwrap();
        fs::write(vendor_other.join("bInterfaceSubClass"), "42\n").unwrap();
        fs::write(vendor_other.join("bInterfaceProtocol"), "01\n").unwrap();
        fs::write(vendor_other.join("interface"), "ADB Interface\n").unwrap();
        assert!(!has_connected_mtp_usb_in(dir.path()));

        let vendor_mtp = tempfile::tempdir().unwrap();
        let iface = vendor_mtp.path().join("1-2:1.0");
        fs::create_dir_all(&iface).unwrap();
        fs::write(iface.join("bInterfaceClass"), "ff\n").unwrap();
        fs::write(iface.join("bInterfaceSubClass"), "ff\n").unwrap();
        fs::write(iface.join("bInterfaceProtocol"), "00\n").unwrap();
        fs::write(iface.join("interface"), "MTP\n").unwrap();
        assert!(has_connected_mtp_usb_in(vendor_mtp.path()));

        let imaging_named = tempfile::tempdir().unwrap();
        let iface = imaging_named.path().join("1-3:1.0");
        fs::create_dir_all(&iface).unwrap();
        fs::write(iface.join("bInterfaceClass"), "06\n").unwrap();
        fs::write(iface.join("bInterfaceSubClass"), "00\n").unwrap();
        fs::write(iface.join("bInterfaceProtocol"), "00\n").unwrap();
        fs::write(iface.join("interface"), "Android MTP\n").unwrap();
        assert!(has_connected_mtp_usb_in(imaging_named.path()));

        let mtp = dir.path().join("1-4:1.0");
        fs::create_dir_all(&mtp).unwrap();
        fs::write(mtp.join("bInterfaceClass"), "06\n").unwrap();
        fs::write(mtp.join("bInterfaceSubClass"), "01\n").unwrap();
        fs::write(mtp.join("bInterfaceProtocol"), "01\n").unwrap();
        assert!(has_connected_mtp_usb_in(dir.path()));
    }

    fn udev_test_packet(props: &[&str]) -> Vec<u8> {
        let mut payload = Vec::new();
        for prop in props {
            payload.extend_from_slice(prop.as_bytes());
            payload.push(0);
        }
        let mut packet = Vec::with_capacity(24 + payload.len());
        packet.extend_from_slice(UDEV_UEVENT_MAGIC);
        packet.extend_from_slice(&24u32.to_ne_bytes());
        packet.extend_from_slice(&24u32.to_ne_bytes());
        packet.extend_from_slice(&(payload.len() as u32).to_ne_bytes());
        packet.extend_from_slice(&payload);
        packet
    }

    #[test]
    fn parse_usb_hotplug_uevent_accepts_only_valid_usb_hotplug_packets() {
        assert!(parse_usb_hotplug_uevent(&udev_test_packet(&[
            "ACTION=add",
            "SUBSYSTEM=usb",
            "DEVTYPE=usb_interface",
        ])));
        assert!(parse_usb_hotplug_uevent(&udev_test_packet(&[
            "ACTION=bind",
            "SUBSYSTEM=usb",
        ])));
        assert!(!parse_usb_hotplug_uevent(&udev_test_packet(&[
            "ACTION=add",
            "SUBSYSTEM=power_supply",
        ])));
        assert!(!parse_usb_hotplug_uevent(b"not-a-udev-packet"));

        let mut overflow = udev_test_packet(&["ACTION=add", "SUBSYSTEM=usb"]);
        overflow[16..20].copy_from_slice(&u32::MAX.to_ne_bytes());
        assert!(!parse_usb_hotplug_uevent(&overflow));
    }

    #[test]
    fn usb_hotplug_watch_triggers_on_usb_uevent_and_ignores_non_usb() {
        use std::os::unix::net::UnixDatagram;

        let mut looping = meridian_loop::Loop::new().unwrap();
        let (rx_sock, tx_sock) = UnixDatagram::pair().unwrap();
        rx_sock.set_nonblocking(true).unwrap();
        let (tx, rx) = async_channel::bounded::<()>(1);
        let _source = watch_usb_uevent_fd(rx_sock.into(), false, tx).unwrap();

        tx_sock
            .send(&udev_test_packet(&["ACTION=add", "SUBSYSTEM=input"]))
            .unwrap();
        let wake = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let wake_flag = std::sync::Arc::clone(&wake);
        let _drain = meridian_loop::Task::start(async move {
            meridian_loop::sleep(Duration::from_millis(20)).await;
            assert!(
                rx.try_recv().is_err(),
                "non-USB uevent must not trigger refresh"
            );
            tx_sock
                .send(&udev_test_packet(&["ACTION=add", "SUBSYSTEM=usb"]))
                .unwrap();
            rx.recv().await.expect("USB uevent must trigger refresh");
            wake_flag.store(true, std::sync::atomic::Ordering::Release);
            meridian_loop::quit();
        });
        looping.run().unwrap();
        assert!(wake.load(std::sync::atomic::Ordering::Acquire));
    }

    #[test]
    fn remote_space_flag_skips_statvfs_on_network_mounts_when_false() {
        let dir = tempfile::Builder::new()
            .prefix("spiral-remote-space-")
            .tempdir()
            .unwrap();
        let mount_dir = dir.path().join("share");
        fs::create_dir_all(&mount_dir).unwrap();

        let managed = spiral_vfs_common::MountInfo {
            id: "smb-1".into(),
            uri: "smb://server/share/".into(),
            mount_path: mount_dir.to_string_lossy().into_owned(),
            display_name: "share on server".into(),
            icon_name: "folder-remote-symbolic".into(),
            protocol_tag: "SMB".into(),
            is_removable: false,
            has_xattrs: false,
            has_random_write: true,
            can_copy_range: false,
        };
        let without_space = merge_vfs_devices(
            Vec::new(),
            std::slice::from_ref(&managed),
            &[],
            &[],
            true,
            false,
        );
        assert_eq!(without_space.len(), 1);
        assert_eq!(without_space[0].free_bytes, None);
        assert_eq!(without_space[0].total_bytes, None);

        let with_space = merge_vfs_devices(Vec::new(), &[managed], &[], &[], true, true);
        assert_eq!(with_space.len(), 1);
        assert!(with_space[0].total_bytes.is_some());

        let proc_mounts = vec![proc_mount(
            "//server/share",
            &mount_dir,
            "cifs",
            "rw,x-gvfs-show",
        )];
        let places = Places {
            home: dir.path().to_path_buf(),
            user: Some("ada".into()),
            fstab: String::new(),
        };
        let proc_without = list_devices_from_with_space(
            Err(zbus::Error::Failure("no udisks".into())),
            &proc_mounts,
            &places,
            &Mutex::new(None),
            false,
        );
        let net_dev = proc_without
            .iter()
            .find(|d| d.group == DeviceGroup::Network)
            .expect("cifs mount");
        assert_eq!(net_dev.free_bytes, None);
        assert_eq!(net_dev.total_bytes, None);
    }
}
