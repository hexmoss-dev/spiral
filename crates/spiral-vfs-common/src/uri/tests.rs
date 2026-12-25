use super::*;

#[test]
fn canonicalizes_scheme_host_default_port_and_path() {
    let uri = RemoteUri::parse("SSH://Alice@Files.EXAMPLE.com:22/srv//data/../My%20Docs/")
        .expect("valid uri");
    assert_eq!(uri.scheme(), Scheme::Sftp);
    assert_eq!(uri.username(), Some("Alice"));
    assert_eq!(uri.host(), "files.example.com");
    assert_eq!(uri.port(), None);
    assert_eq!(uri.effective_port(), Some(22));
    assert_eq!(uri.path(), "/srv/My Docs");
    assert_eq!(uri.as_str(), "sftp://Alice@files.example.com/srv/My%20Docs");
    assert_eq!(uri.display_label(), "My Docs on files.example.com");
}

#[test]
fn preserves_non_default_port_and_ipv6_brackets() {
    let uri = RemoteUri::parse("DAVS://[2001:DB8::1]:8443/remote.php/dav").expect("ipv6 uri");
    assert_eq!(uri.host(), "2001:db8::1");
    assert_eq!(uri.port(), Some(8443));
    assert_eq!(uri.as_str(), "davs://[2001:db8::1]:8443/remote.php/dav");
    assert_eq!(uri.display_label(), "dav on [2001:db8::1]:8443");
}

#[test]
fn host_only_applies_to_smb_and_nfs_root_only() {
    let smb_root = RemoteUri::parse("smb://NAS.local").expect("smb root");
    assert!(smb_root.is_host_only());
    assert_eq!(smb_root.as_str(), "smb://nas.local/");

    let smb_share = RemoteUri::parse("smb://nas.local/media").expect("smb share");
    assert!(!smb_share.is_host_only());
    assert_eq!(smb_share.host_only_uri(), smb_root);

    let nfs_root = RemoteUri::parse("nfs://nas.local/").expect("nfs root");
    assert!(nfs_root.is_host_only());

    let dav_root = RemoteUri::parse("dav://nas.local/").expect("dav root");
    assert!(!dav_root.is_host_only());
}

#[test]
fn join_relative_normalizes_and_clamps_at_root() {
    let base = RemoteUri::parse("sftp://host/home/user").expect("base");
    let joined = base.join_relative("../shared/./notes.txt").expect("joined");
    assert_eq!(joined.path(), "/home/shared/notes.txt");
    let clamped = base.join_relative("../../../../etc").expect("clamped");
    assert_eq!(clamped.path(), "/etc");
    assert_eq!(base.join_relative("bad\0name"), Err(UriError::NullByte));
}

#[test]
fn rejects_nul_encoded_slash_password_and_missing_host() {
    assert_eq!(RemoteUri::parse("smb://host/a\0b"), Err(UriError::NullByte));
    assert_eq!(
        RemoteUri::parse("smb://host/a%00b"),
        Err(UriError::NullByte)
    );
    assert_eq!(
        RemoteUri::parse("smb://host/a%2Fb"),
        Err(UriError::EncodedSeparator)
    );
    assert_eq!(
        RemoteUri::parse("smb://user:secret@host/share"),
        Err(UriError::EmbeddedPassword)
    );
    assert_eq!(RemoteUri::parse("smb:///share"), Err(UriError::MissingHost));
    assert_eq!(
        RemoteUri::parse("davs://host/path?raw=1"),
        Err(UriError::UnexpectedQuery)
    );
    assert_eq!(
        RemoteUri::parse("sftp://host/path#section"),
        Err(UriError::UnexpectedFragment)
    );
}

#[test]
fn mount_dir_name_avoids_collisions_and_stays_bounded() {
    let first = RemoteUri::parse("smb://host/a-b").expect("first");
    let second = RemoteUri::parse("smb://host/a_b").expect("second");
    assert_ne!(first.mount_dir_name(), second.mount_dir_name());
    assert_ne!(first.mount_id(), second.mount_id());

    let long_segment = "x".repeat(400);
    let long_uri = RemoteUri::parse(&format!("davs://example.org/{long_segment}")).expect("long");
    let dir_name = long_uri.mount_dir_name();
    assert_ne!(dir_name, "");
    assert_ne!(dir_name, ".");
    assert_ne!(dir_name, "..");
    assert!(!dir_name.contains('/'));
    assert!(!dir_name.contains('\0'));
    assert!(dir_name.len() <= MAX_DIR_PREFIX_LEN + 1 + DIR_HASH_HEX_LEN);
    assert!(dir_name.len() < 255);
}
