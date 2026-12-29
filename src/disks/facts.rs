use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use meridian_loop::bus::Objects;
use zbus::{OwnedObjectPath, OwnedVariant};

use crate::tr;

use super::mounts::mount_of;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsSummary {
    pub logo: String,
    pub hostname: String,
    pub pretty_os: String,
}

/// System identification files (`/etc/os-release`, `/etc/hostname`, `/etc/machine-info`) are small key-value texts.
const MAX_OS_INFO_BYTES: u64 = 64 * 1024;

pub fn os_summary() -> OsSummary {
    let os_release =
        spiral_vfs_common::read_to_string_bounded(Path::new("/etc/os-release"), MAX_OS_INFO_BYTES)
            .or_else(|_| {
                spiral_vfs_common::read_to_string_bounded(
                    Path::new("/usr/lib/os-release"),
                    MAX_OS_INFO_BYTES,
                )
            })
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
    let hostname = spiral_vfs_common::read_to_string_bounded(
        Path::new("/etc/machine-info"),
        MAX_OS_INFO_BYTES,
    )
    .ok()
    .and_then(|s| {
        s.lines()
            .find_map(|l| l.strip_prefix("PRETTY_HOSTNAME="))
            .map(|v| v.trim_matches('"').trim().to_owned())
            .filter(|v| !v.is_empty())
    })
    .or_else(|| {
        spiral_vfs_common::read_to_string_bounded(Path::new("/etc/hostname"), MAX_OS_INFO_BYTES)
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

type Props = HashMap<String, OwnedVariant>;

fn prop_string(props: &Props, key: &str) -> Option<String> {
    props
        .get(key)
        .and_then(|v| String::try_from(v.clone()).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// An object path property that points at something.
fn prop_path(props: &Props, key: &str) -> Option<String> {
    props
        .get(key)
        .and_then(|v| OwnedObjectPath::try_from(v.clone()).ok())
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
    let objects: Objects = zbus::block_on(async {
        let conn = zbus::Connection::system().await?;
        let reply = conn
            .call_method(
                Some("org.freedesktop.UDisks2"),
                "/org/freedesktop/UDisks2",
                Some("org.freedesktop.DBus.ObjectManager"),
                "GetManagedObjects",
                &(),
            )
            .await?;
        reply.body().deserialize()
    })?;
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
                .and_then(|v| Vec::<u8>::try_from(v.clone()).ok())
                .and_then(|b| bytestring(&b))
        };
        let links = block
            .get("Symlinks")
            .and_then(|v| Vec::<Vec<u8>>::try_from(v.clone()).ok())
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
