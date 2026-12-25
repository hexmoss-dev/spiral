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
