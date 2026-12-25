//! Removable-drive writeback pacing and filesystem syncing for file operations.
//!
//! Linux buffers writes to slow removable block devices (FAT32, exFAT, NTFS,
//! ext4, btrfs, or LUKS-on-USB) in RAM up to `vm.dirty_ratio`. Pacing copies
//! with a sliding `sync_file_range` window and finalizing with `syncfs` keeps
//! progress bars, transfer speeds, cancellation, and safe removal honest while
//! leaving internal NVMe/SATA and FUSE/network mounts untouched.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use rustix::fs::{Advice, Mode, OFlags};

/// Chunk size used when copying onto a removable block device.
pub(crate) const REMOVABLE_CHUNK: usize = 2 * 1024 * 1024;
/// Maximum dirty writeback bytes kept in flight per file on a removable mount.
pub(crate) const WRITEBACK_WINDOW: u64 = 4 * 1024 * 1024;
/// Accumulated small-file dirty bytes that trigger a `syncfs` checkpoint.
pub(crate) const SMALL_FILE_SYNC_BYTES: u64 = 4 * 1024 * 1024;
/// Accumulated small-file count that triggers a `syncfs` checkpoint.
pub(crate) const SMALL_FILE_SYNC_FILES: u64 = 256;
/// Elapsed time before pending small-file writes trigger a `syncfs` checkpoint.
pub(crate) const SMALL_FILE_SYNC_INTERVAL: Duration = Duration::from_secs(2);
/// Minimum file size that uses direct `fdatasync` before source removal on moves.
pub(crate) const MOVE_DIRECT_SYNC_MIN: u64 = 2 * 1024 * 1024;

const MSDOS_SUPER_MAGIC: u64 = 0x4d44;
const EXFAT_SUPER_MAGIC: u64 = 0x2011_bab0;
const FUSE_SUPER_MAGIC: u64 = 0x6573_5546;
const NFS_SUPER_MAGIC: u64 = 0x6969;
const SMB2_SUPER_MAGIC: u64 = 0xfe53_4d42;
const CIFS_SUPER_MAGIC: u64 = 0xff53_4d42;
const TMPFS_MAGIC: u64 = 0x0102_1994;
const RAMFS_MAGIC: u64 = 0x8584_58f6;
const MAX_SLAVE_DEPTH: u8 = 4;

/// Returns `(st_dev, paced)` for the open directory `fd`, caching per `st_dev`.
pub(crate) fn classify_dir_fd(
    fd: BorrowedFd<'_>,
    cache: &mut HashMap<u64, bool>,
) -> Option<(u64, bool)> {
    let stat = rustix::fs::fstat(fd).ok()?;
    let dev = stat.st_dev;
    if let Some(&paced) = cache.get(&dev) {
        return Some((dev, paced));
    }
    let paced = detect_paced_fd(fd, dev);
    cache.insert(dev, paced);
    Some((dev, paced))
}

fn detect_paced_fd(fd: BorrowedFd<'_>, dev: u64) -> bool {
    let Ok(statfs) = rustix::fs::fstatfs(fd) else {
        return false;
    };
    #[expect(
        clippy::cast_sign_loss,
        reason = "filesystem magic is an unsigned kernel bit pattern"
    )]
    let magic = statfs.f_type as u64 & 0xffff_ffff;
    if is_unpaced_fs_magic(magic) {
        return false;
    }
    let major = libc::major(dev);
    let minor = libc::minor(dev);
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").ok();
    let mount_entry = mountinfo
        .as_deref()
        .and_then(|text| mount_info_for_dev(text, major, minor));
    if let Some(decision) =
        classify_fs_magic(magic, mount_entry.as_ref().map(|(mp, _)| mp.as_path()))
    {
        return decision;
    }
    let block_dev = if major != 0 {
        Some((major, minor))
    } else {
        mount_entry
            .as_ref()
            .and_then(|(_, source)| block_dev_for_source(source))
    };
    block_dev.is_some_and(|(blk_maj, blk_min)| {
        is_removable_block_in(Path::new("/sys"), blk_maj, blk_min, 0)
    })
}

fn is_unpaced_fs_magic(magic: u64) -> bool {
    matches!(
        magic,
        FUSE_SUPER_MAGIC
            | NFS_SUPER_MAGIC
            | SMB2_SUPER_MAGIC
            | CIFS_SUPER_MAGIC
            | TMPFS_MAGIC
            | RAMFS_MAGIC
    )
}

fn classify_fs_magic(magic: u64, mount_point: Option<&Path>) -> Option<bool> {
    if is_unpaced_fs_magic(magic) {
        return Some(false);
    }
    if matches!(magic, MSDOS_SUPER_MAGIC | EXFAT_SUPER_MAGIC) {
        if mount_point.is_some_and(meridian_drives::is_system_mount) {
            return Some(false);
        }
        return Some(true);
    }
    None
}

fn block_dev_for_source(source: &str) -> Option<(u32, u32)> {
    if !source.starts_with("/dev/") {
        return None;
    }
    let rdev = fs::metadata(source).ok()?.rdev();
    let major = libc::major(rdev);
    (major != 0).then(|| (major, libc::minor(rdev)))
}

/// Finds `(mount_point, mount_source)` for `major:minor` in `/proc/self/mountinfo`.
pub(crate) fn mount_info_for_dev(
    mountinfo: &str,
    major: u32,
    minor: u32,
) -> Option<(PathBuf, String)> {
    let wanted = format!("{major}:{minor}");
    for line in mountinfo.lines() {
        let Some((before, after)) = line.split_once(" - ") else {
            continue;
        };
        let mut head = before.split(' ');
        let Some(dev_field) = head.nth(2) else {
            continue;
        };
        if dev_field != wanted {
            continue;
        }
        let Some(mount_field) = head.nth(1) else {
            continue;
        };
        let mut tail = after.split(' ');
        let Some(source_field) = tail.nth(1) else {
            continue;
        };
        return Some((
            PathBuf::from(unescape_mount_field(mount_field)),
            unescape_mount_field(source_field),
        ));
    }
    None
}

fn unescape_mount_field(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'\\'
            && idx + 3 < bytes.len()
            && let Some(val) = parse_octal_triple(&bytes[idx + 1..idx + 4])
        {
            out.push(val);
            idx += 4;
            continue;
        }
        out.push(bytes[idx]);
        idx += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_octal_triple(digits: &[u8]) -> Option<u8> {
    if digits.len() != 3 || !digits.iter().all(|b| (b'0'..=b'7').contains(b)) {
        return None;
    }
    let value = u16::from(digits[0] - b'0') * 64
        + u16::from(digits[1] - b'0') * 8
        + u16::from(digits[2] - b'0');
    u8::try_from(value).ok()
}

/// Checks whether block device `major:minor` under `sysfs_root` is removable
/// or attached over an external bus, recursing through `dm-*` / LVM `slaves/`.
pub(crate) fn is_removable_block_in(sysfs_root: &Path, major: u32, minor: u32, depth: u8) -> bool {
    if depth >= MAX_SLAVE_DEPTH {
        return false;
    }
    let node = sysfs_root.join(format!("dev/block/{major}:{minor}"));
    if is_removable_node(&node) {
        return true;
    }
    let Ok(entries) = fs::read_dir(node.join("slaves")) else {
        return false;
    };
    for entry in entries.flatten() {
        let slave = entry.path();
        if is_removable_node(&slave) {
            return true;
        }
        if let Some((slave_maj, slave_min)) = read_dev_numbers(&slave)
            && is_removable_block_in(sysfs_root, slave_maj, slave_min, depth + 1)
        {
            return true;
        }
    }
    false
}

fn is_removable_node(node: &Path) -> bool {
    let resolved = fs::canonicalize(node).unwrap_or_else(|_| node.to_path_buf());
    read_removable_flag(&resolved) || has_external_bus_component(&resolved)
}

fn read_removable_flag(node: &Path) -> bool {
    let direct = fs::read_to_string(node.join("removable")).ok();
    if direct.as_deref().map(str::trim) == Some("1") {
        return true;
    }
    node.parent()
        .and_then(|parent| fs::read_to_string(parent.join("removable")).ok())
        .as_deref()
        .map(str::trim)
        == Some("1")
}

fn has_external_bus_component(path: &Path) -> bool {
    path.components().any(|component| {
        let Component::Normal(name) = component else {
            return false;
        };
        let Some(text) = name.to_str() else {
            return false;
        };
        text == "mmc_host"
            || text == "ieee1394"
            || text
                .strip_prefix("usb")
                .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn read_dev_numbers(node: &Path) -> Option<(u32, u32)> {
    let raw = fs::read_to_string(node.join("dev")).ok()?;
    let (maj, min) = raw.trim().split_once(':')?;
    Some((maj.parse().ok()?, min.parse().ok()?))
}

/// Initiates asynchronous writeback for `[offset, offset + len)` without blocking.
pub(crate) fn sync_file_range_write(fd: BorrowedFd<'_>, offset: u64, len: u64) -> io::Result<()> {
    call_sync_file_range(fd, offset, len, libc::SYNC_FILE_RANGE_WRITE)
}

/// Submits and waits for writeback of `[offset, offset + len)` to finish.
pub(crate) fn sync_file_range_wait(fd: BorrowedFd<'_>, offset: u64, len: u64) -> io::Result<()> {
    call_sync_file_range(
        fd,
        offset,
        len,
        libc::SYNC_FILE_RANGE_WAIT_BEFORE
            | libc::SYNC_FILE_RANGE_WRITE
            | libc::SYNC_FILE_RANGE_WAIT_AFTER,
    )
}

fn call_sync_file_range(
    fd: BorrowedFd<'_>,
    offset: u64,
    len: u64,
    flags: libc::c_uint,
) -> io::Result<()> {
    let offset =
        libc::off64_t::try_from(offset).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
    let len =
        libc::off64_t::try_from(len).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
    loop {
        #[expect(unsafe_code, reason = "sync_file_range is only reached through libc")]
        // SAFETY: `fd` is a valid borrowed descriptor and `sync_file_range` takes plain integer arguments.
        let rc = unsafe { libc::sync_file_range(fd.as_raw_fd(), offset, len, flags) };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// Whether `sync_file_range` is unavailable on this file or filesystem.
pub(crate) fn is_range_unsupported(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::ENOSYS | libc::EOPNOTSUPP | libc::EINVAL | libc::ESPIPE)
    )
}

/// Advises the kernel that clean pages in `[offset, offset + len)` need not stay cached.
pub(crate) fn drop_clean_cache(fd: BorrowedFd<'_>, offset: u64, len: u64) {
    if let Some(nonzero) = std::num::NonZeroU64::new(len) {
        let _ = rustix::fs::fadvise(fd, offset, Some(nonzero), Advice::DontNeed);
    }
}

/// Flushes dirty data and metadata on the filesystem hosting `fd`.
pub(crate) fn sync_fs_fd(fd: BorrowedFd<'_>) -> io::Result<()> {
    match rustix::fs::syncfs(fd) {
        Ok(()) | Err(rustix::io::Errno::NOSYS | rustix::io::Errno::OPNOTSUPP) => Ok(()),
        Err(err) => Err(err.into()),
    }
}

/// Opens `dir` briefly, runs `syncfs` on its filesystem, and closes the descriptor.
pub(crate) fn sync_path(dir: &Path) -> io::Result<()> {
    let fd = rustix::fs::open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let res = sync_fs_fd(rustix::fd::AsFd::as_fd(&fd));
    drop(fd);
    res
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn mount_info_resolves_btrfs_anonymous_dev_and_unescapes_spaces() {
        let sample = "\
42 1 0:44 /@home /home rw,relatime - btrfs /dev/mapper/cryptroot rw,compress=zstd:1
88 1 8:17 / /run/media/ada/My\\040USB rw,nosuid,nodev - vfat /dev/sdb1 rw,flush
91 1 0:61 / /run/media/ada/UsbBtrfs rw,nosuid - btrfs /dev/sdc1 rw
";
        assert_eq!(
            mount_info_for_dev(sample, 8, 17),
            Some((
                PathBuf::from("/run/media/ada/My USB"),
                "/dev/sdb1".to_owned()
            ))
        );
        assert_eq!(
            mount_info_for_dev(sample, 0, 61),
            Some((
                PathBuf::from("/run/media/ada/UsbBtrfs"),
                "/dev/sdc1".to_owned()
            ))
        );
        assert_eq!(mount_info_for_dev(sample, 259, 1), None);
    }

    #[test]
    fn fs_magic_paces_user_fat_and_exfat_skips_efi_and_network_and_defers_posix() {
        assert_eq!(
            classify_fs_magic(MSDOS_SUPER_MAGIC, Some(Path::new("/run/media/ada/USB"))),
            Some(true)
        );
        assert_eq!(
            classify_fs_magic(EXFAT_SUPER_MAGIC, Some(Path::new("/run/media/ada/SD"))),
            Some(true)
        );
        assert_eq!(
            classify_fs_magic(MSDOS_SUPER_MAGIC, Some(Path::new("/boot/efi"))),
            Some(false)
        );
        for unpaced in [
            FUSE_SUPER_MAGIC,
            NFS_SUPER_MAGIC,
            SMB2_SUPER_MAGIC,
            TMPFS_MAGIC,
        ] {
            assert_eq!(
                classify_fs_magic(unpaced, Some(Path::new("/mnt/share"))),
                Some(false)
            );
        }
        assert_eq!(
            classify_fs_magic(0xef53, Some(Path::new("/run/media/ada/Ext4"))),
            None
        );
    }

    #[test]
    fn removable_block_detection_handles_usb_partitions_usb_ssds_sd_luks_and_nvme() {
        let root = tempfile::tempdir().unwrap();
        let sys = root.path();

        // Removable thumb drive partition (8:17 -> .../usb1/.../sdb/sdb1, ../removable = 1).
        let usb_disk = sys.join("devices/pci0000:00/usb1/1-1/block/sdb");
        let usb_part = usb_disk.join("sdb1");
        fs::create_dir_all(&usb_part).unwrap();
        fs::write(usb_disk.join("removable"), "1\n").unwrap();
        fs::create_dir_all(sys.join("dev/block")).unwrap();
        symlink(&usb_part, sys.join("dev/block/8:17")).unwrap();
        assert!(is_removable_block_in(sys, 8, 17, 0));

        // External USB SSD reporting removable=0, detected via usb2 path component.
        let ssd_disk = sys.join("devices/pci0000:00/usb2/2-3/block/sdc");
        let ssd_part = ssd_disk.join("sdc1");
        fs::create_dir_all(&ssd_part).unwrap();
        fs::write(ssd_disk.join("removable"), "0\n").unwrap();
        fs::write(ssd_part.join("dev"), "8:33\n").unwrap();
        symlink(&ssd_part, sys.join("dev/block/8:33")).unwrap();
        assert!(is_removable_block_in(sys, 8, 33, 0));

        // LUKS dm-0 backed by the USB SSD slave.
        let dm = sys.join("devices/virtual/block/dm-0");
        fs::create_dir_all(dm.join("slaves")).unwrap();
        fs::write(dm.join("removable"), "0\n").unwrap();
        symlink(&ssd_part, dm.join("slaves/sdc1")).unwrap();
        symlink(&dm, sys.join("dev/block/252:0")).unwrap();
        assert!(is_removable_block_in(sys, 252, 0, 0));

        // SD card over mmc_host reporting removable=0.
        let sd = sys.join("devices/pci0000:00/mmc_host/mmc0/block/mmcblk0/mmcblk0p1");
        fs::create_dir_all(&sd).unwrap();
        fs::write(sd.parent().unwrap().join("removable"), "0\n").unwrap();
        symlink(&sd, sys.join("dev/block/179:1")).unwrap();
        assert!(is_removable_block_in(sys, 179, 1, 0));

        // Internal NVMe partition reporting removable=0 must not be paced.
        let nvme = sys.join("devices/pci0000:00/nvme/nvme0/nvme0n1/nvme0n1p1");
        fs::create_dir_all(&nvme).unwrap();
        fs::write(nvme.parent().unwrap().join("removable"), "0\n").unwrap();
        symlink(&nvme, sys.join("dev/block/259:1")).unwrap();
        assert!(!is_removable_block_in(sys, 259, 1, 0));
    }

    #[test]
    fn sync_file_range_and_sync_path_succeed_on_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("payload.bin");
        let mut file = File::create_new(&path).unwrap();
        file.write_all(&vec![0x5Au8; 64 * 1024]).unwrap();
        sync_file_range_write(file.as_fd(), 0, 64 * 1024).unwrap();
        sync_file_range_wait(file.as_fd(), 0, 64 * 1024).unwrap();
        drop_clean_cache(file.as_fd(), 0, 64 * 1024);
        sync_fs_fd(file.as_fd()).unwrap();
        drop(file);
        sync_path(dir.path()).unwrap();
    }
}
