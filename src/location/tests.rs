use super::*;

#[test]
fn virtual_and_path_uris_round_trip() {
    assert_eq!(Location::from_uri("trash:///"), Some(Location::Trash));
    assert_eq!(Location::from_uri("recent:///"), Some(Location::Recent));
    assert_eq!(Location::from_uri("starred:///"), Some(Location::Favorites));
    assert_eq!(Location::from_uri("computer:///"), Some(Location::Computer));
    assert_eq!(
        Location::from_uri("tag:///Work%20Files"),
        Some(Location::Tag("Work Files".into()))
    );
    let tag = Location::Tag("Work Files".into());
    assert_eq!(Location::from_uri(&tag.to_uri()), Some(tag));

    let path = Location::Path(PathBuf::from("/tmp/hello world"));
    assert_eq!(Location::from_uri(&path.to_uri()), Some(path));

    assert_eq!(Location::from_uri("network:///"), Some(Location::Network));
    assert_eq!(
        Location::from_uri("smb://NAS.local/"),
        Some(Location::RemoteHost(
            RemoteUri::parse("smb://nas.local/").unwrap()
        ))
    );
    assert_eq!(
        Location::from_uri("nfs://NAS.local/"),
        Some(Location::RemoteHost(
            RemoteUri::parse("nfs://nas.local/").unwrap()
        ))
    );
    for raw in [
        "smb://nas.local/media",
        "sftp://alice@box.local/srv",
        "ssh://box.local:2222/home",
        "dav://nas.local/files",
        "davs://cloud.example/dav",
        "mtp://usb-001-002/",
        "nfs://nas.local/srv/export",
    ] {
        let loc = Location::from_uri(raw).expect(raw);
        assert!(matches!(loc, Location::Remote(_)), "{raw}");
        assert!(!loc.is_local(), "{raw}");
        assert_eq!(Location::from_uri(&loc.to_uri()), Some(loc));
    }
    assert_eq!(Location::from_uri("ftp://example.com/"), None);
}

#[test]
fn crumbs_root_under_home_when_inside_home() {
    let home = meridian_dirs::home();
    let sub = Location::Path(home.join("Documents/Reports"));
    let crumbs = sub.crumbs();
    assert_eq!(crumbs.len(), 3);
    assert_eq!(crumbs[1].1, "Documents");
    assert_eq!(crumbs[2].1, "Reports");
}

#[test]
fn a_folder_being_typed_completes_with_what_its_matches_share() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    for name in ["Documents", "Downloads", "docs-old", ".config"] {
        fs::create_dir(dir.path().join(name)).expect("a folder");
    }
    fs::write(dir.path().join("Doctor.txt"), "").expect("a file");
    std::os::unix::fs::symlink(dir.path().join("Documents"), dir.path().join("Linked"))
        .expect("a link");
    let base = dir.path().display().to_string();
    let complete = |typed: &str| folder_completion(&format!("{base}/{typed}"), &Location::Trash);
    assert_eq!(complete("Docu").as_deref(), Some("ments/"));
    assert_eq!(
        complete("dow").as_deref(),
        Some("nloads/"),
        "in the folder's case"
    );
    assert_eq!(complete("Do"), None, "nothing all three share");
    assert_eq!(complete("Doct"), None, "files are not completed");
    assert_eq!(complete(".c").as_deref(), Some("onfig/"));
    assert_eq!(
        complete("Li").as_deref(),
        Some("nked/"),
        "a link to a folder"
    );
    assert_eq!(complete("Documents/"), None);
    let current = Location::Path(dir.path().to_owned());
    assert_eq!(
        folder_completion("./Downl", &current).as_deref(),
        Some("oads/"),
        "from the folder shown"
    );
}

#[test]
fn a_path_from_the_home_folder_is_typed_with_a_tilde() {
    let here = Location::Path(PathBuf::from("/tmp"));
    assert_eq!(
        Location::from_user_input("~/Music", &here),
        Some(Location::Path(meridian_dirs::home().join("Music")))
    );
    assert_eq!(
        Location::from_user_input("~", &here),
        Some(Location::home())
    );
    assert_eq!(
        Location::from_user_input("~x", &here),
        Some(Location::Path(PathBuf::from("/tmp/~x")))
    );
}
