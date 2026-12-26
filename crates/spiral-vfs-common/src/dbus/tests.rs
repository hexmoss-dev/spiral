use zvariant::serialized::Context;
use zvariant::{LE, to_bytes};

use super::*;

fn assert_dbus_roundtrip<T>(value: &T)
where
    T: Type + Serialize + for<'de> Deserialize<'de> + PartialEq + fmt::Debug,
{
    let context = Context::new_dbus(LE, 0);
    let encoded = to_bytes(context, value).expect("encode dbus");
    let (decoded, _): (T, usize) = encoded.deserialize().expect("decode dbus");
    assert_eq!(&decoded, value);
}

#[test]
fn dtos_round_trip_in_dbus_wire_format() {
    assert_dbus_roundtrip(&MountInfo {
        id: "abcd".to_owned(),
        uri: "smb://nas.local/media".to_owned(),
        mount_path: "/run/user/1000/spiral-vfs/smb-nas-local-media-abcd".to_owned(),
        display_name: "media on nas.local".to_owned(),
        icon_name: "folder-remote-symbolic".to_owned(),
        protocol_tag: "SMB".to_owned(),
        is_removable: false,
        can_copy_range: true,
        has_random_write: true,
        has_xattrs: false,
    });
    assert_dbus_roundtrip(&DiscoveredEntry {
        id: "mdns-1".to_owned(),
        uri: "sftp://box.local/".to_owned(),
        display_name: "box.local".to_owned(),
        icon_name: "folder-remote-symbolic".to_owned(),
        protocol_tag: "SFTP".to_owned(),
        is_removable: false,
        bus_device: String::new(),
    });
    assert_dbus_roundtrip(&ExportEntry {
        name: "media".to_owned(),
        uri: "smb://nas.local/media".to_owned(),
        comment: "Shared videos".to_owned(),
    });
    assert_dbus_roundtrip(&PromptRequest::HostKey {
        uri: "sftp://box.local/".to_owned(),
        host: "box.local".to_owned(),
        port: 22,
        status: HostKeyStatus::Changed,
        algorithm: "ssh-ed25519".to_owned(),
        public_key: "AAAAC3NzaC1lZDI1NTE5AAAAITest".to_owned(),
        sha256_fingerprint: "SHA256:deadbeef".to_owned(),
    });
    assert_dbus_roundtrip(&PromptRequest::TlsCertificate {
        uri: "davs://cloud.local/".to_owned(),
        host: "cloud.local".to_owned(),
        port: 443,
        subject: "CN=cloud.local".to_owned(),
        issuer: "CN=local-ca".to_owned(),
        sha256_fingerprint: "ab:cd".to_owned(),
        reason: "unknown issuer".to_owned(),
    });
    assert_dbus_roundtrip(&PromptRequest::DeviceTrust {
        uri: "mtp://usb-001-002/".to_owned(),
        device_name: "Phone".to_owned(),
        message: "Unlock device and select file transfer".to_owned(),
    });
    let reply = PromptReply::Credentials {
        username: "alice".to_owned(),
        domain: "WORKGROUP".to_owned(),
        password: "top-secret-password".to_owned(),
        anonymous: false,
        scope: AuthScope::Session,
    };
    assert!(!format!("{reply:?}").contains("top-secret-password"));
    assert_dbus_roundtrip(&reply);
}

#[test]
fn sandbox_and_peer_gates_reject_sandboxes_mismatched_uid_and_unreadable_proc() {
    let base = std::env::temp_dir().join(format!("spiral-vfs-sandbox-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let write_proc = |name: &str, status: &str, mountinfo: &str, cgroup: &str| {
        let dir = base.join(name);
        std::fs::create_dir_all(dir.join("root")).expect("create proc fixture");
        std::fs::write(dir.join("status"), status).expect("write status");
        std::fs::write(dir.join("mountinfo"), mountinfo).expect("write mountinfo");
        std::fs::write(dir.join("cgroup"), cgroup).expect("write cgroup");
        dir
    };

    let host = write_proc(
        "host",
        "Name:\tspiral\nNSpid:\t100\n",
        "22 1 0:20 / / rw - ext4 /dev/sda1 rw\n",
        "0::/user.slice/user-1000.slice/session-2.scope\n",
    );
    assert!(!is_sandboxed_at(&host, true));
    assert!(!is_sandboxed_at(&host, false));

    let flatpak = write_proc(
        "flatpak",
        "Name:\tapp\nNSpid:\t100\t1\n",
        "44 22 0:40 / /.flatpak-info ro - tmpfs tmpfs ro\n",
        "0::/user.slice/app-flatpak-org.example.App-1.scope\n",
    );
    assert!(is_sandboxed_at(&flatpak, true));
    assert!(is_sandboxed_at(&flatpak, false));
    assert!(is_sandboxed_at(&base.join("missing"), true));
    assert!(!is_sandboxed_at(&base.join("missing"), false));

    let large_mounts_text = "22 1 0:20 / /mnt/vol rw - ext4 /dev/sda1 rw\n".repeat(2_000);
    assert!(large_mounts_text.len() > 64 * 1024);
    let large_host = write_proc(
        "large-host",
        "Name:\tspiral\nNSpid:\t100\n",
        &large_mounts_text,
        "0::/user.slice/user-1000.slice/session-2.scope\n",
    );
    assert!(!is_sandboxed_at(&large_host, true));

    let large_flatpak = write_proc(
        "large-flatpak",
        "Name:\tapp\nNSpid:\t100\n",
        &format!("{large_mounts_text}44 22 0:40 / /.flatpak-info ro - tmpfs tmpfs ro\n"),
        "0::/user.slice/user-1000.slice/session-2.scope\n",
    );
    assert!(is_sandboxed_at(&large_flatpak, true));
    std::fs::remove_dir_all(&base).expect("clean proc fixtures");

    assert!(caller_allowed(false, 42, |_| false));
    assert!(!caller_allowed(false, 42, |_| true));
    assert!(!caller_allowed(false, 0, |_| false));
    assert!(caller_allowed(true, 42, |_| true));

    assert!(control_peer_allowed(
        1000,
        false,
        Some(77),
        1000,
        Some(77),
        |_| true
    ));
    assert!(control_peer_allowed(
        1000,
        false,
        Some(77),
        1000,
        Some(88),
        |_| false
    ));
    assert!(!control_peer_allowed(
        1000,
        false,
        Some(77),
        1000,
        Some(88),
        |_| true
    ));
    assert!(!control_peer_allowed(
        1000,
        false,
        Some(77),
        1001,
        Some(77),
        |_| false
    ));
    assert!(!control_peer_allowed(
        1000,
        false,
        Some(77),
        1000,
        None,
        |_| false
    ));
    assert!(!control_peer_allowed(
        1000,
        false,
        Some(77),
        1000,
        Some(-1),
        |_| false
    ));
}
