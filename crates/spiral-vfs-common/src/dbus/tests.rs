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
