use zbus::Variant;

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
    let shows = |at: &str, options: &str| shown(Path::new(at), "ext4", options, home, Some("ada"));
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

fn val<T: Into<Variant<'static>>>(v: T) -> OwnedVariant {
    OwnedVariant::try_from(v.into()).unwrap()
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
    block_props: Vec<(&str, OwnedVariant)>,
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
    block_props: Vec<(&str, OwnedVariant)>,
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

#[test]
fn mtp_sysfs_discovery_handles_64k_page_size_attributes() {
    let dir = tempfile::Builder::new()
        .prefix("spiral-sysfs-page-")
        .tempdir()
        .unwrap();
    let iface = dir.path().join("1-1:1.0");
    fs::create_dir_all(&iface).unwrap();

    // Linux sysfs reports st_size = PAGE_SIZE (16 KiB or 64 KiB on non-4K ARM64 kernels).
    let mut padded_class = b"06\n".to_vec();
    padded_class.resize(64 * 1024, b' ');
    fs::write(iface.join("bInterfaceClass"), &padded_class).unwrap();
    let mut padded_sub = b"01\n".to_vec();
    padded_sub.resize(16 * 1024, b' ');
    fs::write(iface.join("bInterfaceSubClass"), &padded_sub).unwrap();
    fs::write(iface.join("bInterfaceProtocol"), "01\n").unwrap();

    assert!(discovery::has_connected_mtp_usb_in(dir.path()));

    padded_class.push(b' ');
    fs::write(iface.join("bInterfaceClass"), &padded_class).unwrap();
    assert!(!discovery::has_connected_mtp_usb_in(dir.path()));
}

#[test]
fn unmount_command_redirects_stdio_to_dev_null() {
    let status = actions::unmount_command("sh")
        .args([
            "-c",
            "test \"$(readlink /proc/$$/fd/0)\" = /dev/null && \
             test \"$(readlink /proc/$$/fd/1)\" = /dev/null && \
             test \"$(readlink /proc/$$/fd/2)\" = /dev/null",
        ])
        .status()
        .expect("run sh");
    assert!(status.success(), "unmount_command must null all stdio fds");
}
