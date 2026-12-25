use super::*;

#[test]
fn parses_all_schemes_and_ssh_alias() {
    assert_eq!("SSH".parse::<Scheme>(), Ok(Scheme::Sftp));
    assert_eq!("Smb".parse::<Scheme>(), Ok(Scheme::Smb));
    assert_eq!("davs".parse::<Scheme>(), Ok(Scheme::Davs));
    assert!("ftp".parse::<Scheme>().is_err());
}

#[test]
fn fstype_helpers_round_trip() {
    for scheme in Scheme::ALL {
        let fstype = scheme.fstype();
        assert!(is_managed_fstype(fstype));
        assert_eq!(scheme_from_fstype(fstype), Some(scheme));
        assert_eq!(tag_from_fstype(fstype), Some(scheme.protocol_tag()));
        assert_eq!(fstype, format!("fuse.{}", scheme.fuse_subtype()));
    }
    assert!(!is_managed_fstype("fuse.sshfs"));
    assert_eq!(tag_from_fstype("ext4"), None);
}
