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
mod tests;
