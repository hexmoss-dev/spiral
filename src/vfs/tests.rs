use std::path::{Path, PathBuf};

use spiral_vfs_common::{DiscoveredEntry, MountInfo, RemoteUri};

use super::*;
use crate::location::Location;

fn sample_mount(uri: &str, mount_path: &str, display_name: &str, removable: bool) -> MountInfo {
    let parsed = RemoteUri::parse(uri).expect("valid mount uri");
    MountInfo {
        id: parsed.mount_id(),
        uri: parsed.as_str().to_owned(),
        mount_path: mount_path.to_owned(),
        display_name: display_name.to_owned(),
        icon_name: parsed.scheme().icon_name().to_owned(),
        protocol_tag: parsed.scheme().protocol_tag().to_owned(),
        is_removable: removable,
        can_copy_range: false,
        has_random_write: true,
        has_xattrs: false,
    }
}

#[test]
fn remote_uri_and_breadcrumb_mapping_round_trip() {
    let mounts = vec![sample_mount(
        "smb://nas.local/media",
        "/run/user/1000/spiral-vfs/smb-nas-local-media-1234",
        "media on nas.local",
        false,
    )];
    let sub = Path::new("/run/user/1000/spiral-vfs/smb-nas-local-media-1234/Films/2026");
    let uri = remote_uri_for_path_in(sub, &mounts).expect("mapped uri");
    assert_eq!(uri.as_str(), "smb://nas.local/media/Films/2026");

    let (_, back_path) = mount_for_uri_in(&uri, &mounts).expect("reverse map");
    assert_eq!(back_path, sub);

    let crumbs = friendly_crumbs_in(sub, &mounts).expect("crumbs");
    let labels: Vec<&str> = crumbs.iter().map(|(_, name, _)| name.as_str()).collect();
    assert_eq!(labels, ["media on nas.local", "Films", "2026"]);
    assert_eq!(
        crumbs[0].2,
        Location::Path(PathBuf::from(
            "/run/user/1000/spiral-vfs/smb-nas-local-media-1234"
        ))
    );
}

#[test]
fn mount_for_uri_respects_path_segment_boundaries() {
    let mounts = vec![sample_mount(
        "sftp://host/srv/data",
        "/run/user/1000/spiral-vfs/sftp-host-data-1",
        "data on host",
        false,
    )];
    let sibling = RemoteUri::parse("sftp://host/srv/database").expect("sibling uri");
    assert!(mount_for_uri_in(&sibling, &mounts).is_none());

    let child = RemoteUri::parse("sftp://host/srv/data/report.pdf").expect("child uri");
    let (_, path) = mount_for_uri_in(&child, &mounts).expect("child match");
    assert_eq!(
        path,
        PathBuf::from("/run/user/1000/spiral-vfs/sftp-host-data-1/report.pdf")
    );
}

#[test]
fn validate_server_address_accepts_supported_flags_cleartext_and_rejects_bad_input() {
    for ok in [
        "smb://nas.local/",
        "smb://nas.local/share",
        "sftp://alice@box.local/srv",
        "ssh://box.local/",
        "davs://cloud.example/dav",
        "mtp://usb-001-002/",
        "nfs://nas.local/export",
    ] {
        let parsed = validate_server_address(ok).expect(ok);
        assert!(!parsed.is_cleartext, "{ok} should not be cleartext");
    }
    let dav = validate_server_address("dav://nas.local/webdav").expect("dav valid");
    assert!(dav.is_cleartext);

    assert_eq!(validate_server_address("   "), Err(AddressError::Empty));
    assert!(matches!(
        validate_server_address("ftp://files.example/"),
        Err(AddressError::UnsupportedScheme(s)) if s == "ftp"
    ));
    assert_eq!(
        validate_server_address("smb://user:pass@nas.local/share"),
        Err(AddressError::EmbeddedPassword)
    );
    assert_eq!(
        validate_server_address("smb:///share"),
        Err(AddressError::MissingHost)
    );
    assert!(matches!(
        validate_server_address("not-a-uri"),
        Err(AddressError::Invalid(_))
    ));
}

#[test]
fn discovered_file_entries_keep_only_supported_network_protocol_tags() {
    let raw = vec![
        DiscoveredEntry {
            id: "1".into(),
            uri: "smb://nas.local/".into(),
            display_name: "NAS".into(),
            icon_name: "network-server".into(),
            protocol_tag: "SMB".into(),
            is_removable: false,
            bus_device: String::new(),
        },
        DiscoveredEntry {
            id: "2".into(),
            uri: "mtp://usb-001-002/".into(),
            display_name: "Phone".into(),
            icon_name: "phone".into(),
            protocol_tag: "MTP".into(),
            is_removable: true,
            bus_device: "1:002".into(),
        },
        DiscoveredEntry {
            id: "3".into(),
            uri: "ftp://old.local/".into(),
            display_name: "Old".into(),
            icon_name: "network-server".into(),
            protocol_tag: "FTP".into(),
            is_removable: false,
            bus_device: String::new(),
        },
    ];
    let entries = discovered_file_entries(&raw);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].display_name, "NAS");
    assert_eq!(entries[0].protocol_tag.as_deref(), Some("SMB"));
    assert_eq!(entries[0].target_uri.as_deref(), Some("smb://nas.local/"));
}

#[test]
fn discovered_file_entries_use_full_color_host_and_share_icons() {
    let entry = |id: &str, uri: &str, icon_name: &str, protocol_tag: &str| DiscoveredEntry {
        id: id.into(),
        uri: uri.into(),
        display_name: id.into(),
        icon_name: icon_name.into(),
        protocol_tag: protocol_tag.into(),
        is_removable: false,
        bus_device: String::new(),
    };
    let raw = vec![
        entry(
            "smb-host",
            "smb://thinkcentre/",
            "folder-remote-symbolic",
            "SMB",
        ),
        entry(
            "sftp-host",
            "sftp://box.local/",
            "folder-remote-symbolic",
            "SFTP",
        ),
        entry(
            "nfs-export",
            "nfs://thinkcentre/bak",
            "folder-remote-symbolic",
            "NFS",
        ),
        entry("empty-icon", "dav://files.local/share", "", "DAV"),
        entry("symbolic-only", "davs://files.local/", "-symbolic", "DAVS"),
        entry(
            "custom-icon",
            "smb://workgroup/",
            "network-workgroup-symbolic",
            "SMB",
        ),
    ];
    let entries = discovered_file_entries(&raw);
    let icons: Vec<(&str, &str)> = entries
        .iter()
        .map(|item| {
            assert!(
                !item.icon_name.ends_with("-symbolic"),
                "{} kept symbolic suffix: {}",
                item.name,
                item.icon_name
            );
            (item.name.as_str(), item.icon_name.as_str())
        })
        .collect();
    let expected = vec![
        ("smb-host", "network-server"),
        ("sftp-host", "network-server"),
        ("nfs-export", "folder-remote"),
        ("empty-icon", "network-server"),
        ("symbolic-only", "network-server"),
        ("custom-icon", "network-workgroup"),
    ];
    assert_eq!(icons, expected);
}

#[test]
fn vfs_error_extracts_method_detail_from_fdo_and_custom_dbus_errors() {
    let fdo_err = zbus::Error::FDO(Box::new(zbus::fdo::Error::Failed("mount failed".into())));
    assert_eq!(
        VfsError::from(fdo_err),
        VfsError::Method("mount failed".into())
    );

    let call = zbus::Message::method_call("/org/hexmoss/Spiral/Vfs1", "Unmount")
        .interface("org.hexmoss.Spiral.Vfs1.Manager")
        .build(&())
        .expect("call message");
    let reply = zbus::Message::error(&call.header(), "org.hexmoss.Spiral.Vfs1.Error.DeviceBusy")
        .build(&("mount is busy",))
        .expect("error message");
    let custom_err = zbus::Error::MethodError(
        zbus::names::OwnedErrorName::try_from("org.hexmoss.Spiral.Vfs1.Error.DeviceBusy")
            .expect("valid error name"),
        Some("mount is busy".into()),
        reply,
    );
    assert_eq!(
        VfsError::from(custom_err),
        VfsError::Method("mount is busy".into())
    );

    let bus_err = zbus::Error::Failure("disconnected".into());
    assert_eq!(
        VfsError::from(bus_err),
        VfsError::Bus("disconnected".into())
    );
}
