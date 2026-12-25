use super::*;

#[test]
fn runtime_and_spool_paths_resolve_from_xdg_values() {
    let root = mount_root_from(Some(OsStr::new("/run/user/1000"))).expect("runtime dir");
    assert_eq!(root, PathBuf::from("/run/user/1000/spiral-vfs"));

    let spool = spool_root_from(
        Some(OsStr::new("/var/cache/me")),
        Some(OsStr::new("/home/me")),
    )
    .expect("cache dir");
    assert_eq!(spool, PathBuf::from("/var/cache/me/spiral-vfs/spool"));

    let fallback = spool_root_from(None, Some(OsStr::new("/home/me"))).expect("home fallback");
    assert_eq!(fallback, PathBuf::from("/home/me/.cache/spiral-vfs/spool"));
}

#[test]
fn relative_or_missing_env_vars_fail() {
    assert_eq!(
        mount_root_from(None),
        Err(PathError::MissingEnvVar {
            var: "XDG_RUNTIME_DIR"
        })
    );
    assert_eq!(
        mount_root_from(Some(OsStr::new("relative/dir"))),
        Err(PathError::RelativeEnvVar {
            var: "XDG_RUNTIME_DIR",
            value: "relative/dir".to_owned()
        })
    );
    assert_eq!(
        spool_root_from(None, Some(OsStr::new(""))),
        Err(PathError::MissingEnvVar { var: "HOME" })
    );
}

#[test]
fn is_remote_path_rejects_root_siblings_state_and_traversal() {
    let root = Path::new("/run/user/1000/spiral-vfs");
    assert!(is_remote_path(
        "/run/user/1000/spiral-vfs/smb-host-1234",
        root
    ));
    assert!(is_remote_path(
        "/run/user/1000/spiral-vfs/smb-host-1234/docs/file.txt",
        root
    ));
    assert!(!is_remote_path("/run/user/1000/spiral-vfs", root));
    assert!(!is_remote_path(
        "/run/user/1000/spiral-vfs/.state/abc.toml",
        root
    ));
    assert!(!is_remote_path(
        "/run/user/1000/spiral-vfs-other/share",
        root
    ));
    assert!(!is_remote_path(
        "/run/user/1000/spiral-vfs/smb-host-1234/../../etc/passwd",
        root
    ));
}
