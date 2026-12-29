use std::collections::HashMap;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::{DeviceGroup, DiskDevice};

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

/// Covers `/proc/self/mounts` and `/etc/fstab` tables with thousands of mounts.
const MAX_MOUNT_TABLE_BYTES: u64 = 4 * 1024 * 1024;

fn read_proc_mounts() -> Option<String> {
    spiral_vfs_common::read_to_string_bounded(Path::new("/proc/self/mounts"), MAX_MOUNT_TABLE_BYTES)
        .ok()
}

/// The mount `path` is under: the one mounted deepest of those it is in.
pub fn mount_of(path: &Path) -> Option<Mount> {
    mount_in(&read_proc_mounts()?, path)
}

/// The mount `path` is under in the mount table `mounts`.
pub(super) fn mount_in(mounts: &str, path: &Path) -> Option<Mount> {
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

fn managed_mount_root() -> Option<PathBuf> {
    spiral_vfs_common::mount_root().ok()
}

pub(super) fn is_managed_fstype(fs_type: &str) -> bool {
    spiral_vfs_common::is_managed_fstype(fs_type)
}

pub(crate) fn is_mobile_fstype(fs_type: &str) -> bool {
    MOBILE_FS.contains(&fs_type)
}

fn is_managed_path_with(path: &Path, mounts: Option<&str>, managed_root: Option<&Path>) -> bool {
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
    let mounts = read_proc_mounts();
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

pub(super) fn is_local_path_with(
    path: &Path,
    mounts: Option<&str>,
    managed_root: Option<&Path>,
) -> bool {
    !is_non_local_lexical(path, mounts, managed_root)
}

pub(super) fn is_local_following_links<F>(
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

/// Reusable snapshot of `/proc/self/mounts` and the managed VFS mount root
/// for checking multiple paths without rereading procfs per path.
pub(crate) struct LocalPathChecker {
    mounts: Option<String>,
    managed_root: Option<PathBuf>,
    cwd: Option<PathBuf>,
}

impl LocalPathChecker {
    pub(crate) fn new() -> Self {
        Self {
            mounts: read_proc_mounts(),
            managed_root: managed_mount_root(),
            cwd: std::env::current_dir().ok(),
        }
    }

    pub(crate) fn is_local(&self, path: &Path) -> bool {
        if self
            .managed_root
            .as_deref()
            .is_some_and(|root| is_path_within(path, root))
        {
            return false;
        }
        let abs = if path.is_absolute() {
            std::borrow::Cow::Borrowed(path)
        } else if let Some(cwd) = &self.cwd {
            std::borrow::Cow::Owned(cwd.join(path))
        } else {
            std::borrow::Cow::Borrowed(path)
        };
        is_local_following_links(
            &abs,
            self.mounts.as_deref(),
            self.managed_root.as_deref(),
            |target| fs::read_link(target),
        )
    }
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
    let mounts = read_proc_mounts();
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
            mounts: read_proc_mounts(),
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

pub(super) fn should_empty_trash_on_unmount_with(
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

pub(super) fn should_empty_trash_on_unmount(device: &DiskDevice) -> bool {
    let root = managed_mount_root();
    let mounts = read_proc_mounts();
    should_empty_trash_on_unmount_with(device, mounts.as_deref(), root.as_deref())
}

pub(super) struct ProcMount {
    pub(super) source: String,
    pub(super) mount_point: PathBuf,
    pub(super) fs_type: String,
    pub(super) options: String,
}

pub(super) fn parse_proc_mounts() -> Vec<ProcMount> {
    let Some(text) = read_proc_mounts() else {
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

pub(super) fn unescape_mount(s: &str) -> PathBuf {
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
pub(super) struct Places {
    pub(super) home: PathBuf,
    pub(super) user: Option<String>,
    pub(super) fstab: String,
}

impl Places {
    pub(super) fn read() -> Self {
        Self {
            home: meridian_dirs::home(),
            user: user_name(),
            fstab: spiral_vfs_common::read_to_string_bounded(
                Path::new("/etc/fstab"),
                MAX_MOUNT_TABLE_BYTES,
            )
            .unwrap_or_default(),
        }
    }

    /// The options the fstab gives what is mounted at `mount_point`.
    pub(super) fn fstab_options(&self, mount_point: &Path) -> &str {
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
    pub(super) fn shows(&self, mount_point: &Path, fs_type: &str, options: &str) -> bool {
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
pub(super) fn user_name() -> Option<String> {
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
pub(super) fn shown(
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

fn network_tag(fs_type: &str) -> Option<&'static str> {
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

pub(super) fn classify_mount(m: &ProcMount) -> (DeviceGroup, Option<String>) {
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

pub(super) fn can_user_unmount(m: &ProcMount) -> bool {
    let s = m.mount_point.to_string_lossy();
    s.starts_with("/run/media/")
        || s.starts_with("/media/")
        || m.fs_type.starts_with("fuse.")
        || m.options.split(',').any(|o| o == "user" || o == "users")
}

pub(super) fn proc_options<'a>(mount_point: &Path, proc_mounts: &'a [ProcMount]) -> &'a str {
    proc_mounts
        .iter()
        .find(|mount| mount.mount_point == mount_point)
        .map_or("", |mount| mount.options.as_str())
}

pub(super) fn is_gvfs_hidden(
    mount_point: &Path,
    proc_mounts: &[ProcMount],
    places: &Places,
) -> bool {
    let live = proc_options(mount_point, proc_mounts);
    let fstab = places.fstab_options(mount_point);
    live.split(',')
        .chain(fstab.split(','))
        .any(|opt| opt == "x-gvfs-hide")
}
