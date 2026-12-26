use std::time::{Duration, SystemTime};

use super::*;

#[test]
fn pre_epoch_system_time_converts_without_error() {
    let pre = SystemTime::UNIX_EPOCH - Duration::new(1, 500_000_000);
    let ts = system_time_to_timestamp(pre).expect("pre-epoch timestamp");
    assert_eq!(ts.as_second(), -1);
    assert_eq!(ts.subsec_nanosecond(), -500_000_000);
}

#[test]
fn trusted_desktop_entry_uses_localized_name_and_icon_while_untrusted_keeps_raw_filename() {
    let dir = tempfile::tempdir().unwrap();
    let badge = dir.path().join("badge.png");
    fs::write(&badge, b"png").unwrap();

    let write_desktop = |filename: &str, contents: &str, mode: u32| {
        let path = dir.path().join(filename);
        fs::write(&path, contents).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    };

    let trusted = write_desktop(
        "trusted.desktop",
        "[Desktop Entry]\nType=Application\nName=Music Player\nIcon=org.hexmoss.Pulse\nExec=pulse %U\n",
        0o755,
    );
    let untrusted = write_desktop(
        "untrusted.desktop",
        "[Desktop Entry]\nType=Application\nName=Music Player\nIcon=org.hexmoss.Pulse\nExec=pulse %U\n",
        0o644,
    );
    let link = write_desktop(
        "link.desktop",
        "[Desktop Entry]\nType=Link\nName=Website\nIcon=web-browser\nURL=https://example.com\n",
        0o755,
    );
    let pictured = write_desktop(
        "pictured.desktop",
        &format!(
            "[Desktop Entry]\nType=Application\nName=Custom Picture App\nIcon={}\nExec=true\n",
            badge.display()
        ),
        0o755,
    );

    let trusted_entry = inspect_path(&trusted, false).unwrap();
    assert_eq!(trusted_entry.name, "trusted.desktop");
    assert_eq!(trusted_entry.display_name, "Music Player");
    assert_eq!(trusted_entry.icon_name, "org.hexmoss.Pulse");
    assert_eq!(trusted_entry.thumbnail, None);

    let untrusted_entry = inspect_path(&untrusted, false).unwrap();
    assert_eq!(untrusted_entry.name, "untrusted.desktop");
    assert_eq!(untrusted_entry.display_name, "untrusted.desktop");
    assert_eq!(untrusted_entry.icon_name, "application-x-desktop");
    assert_eq!(untrusted_entry.thumbnail, None);

    let link_entry = inspect_path(&link, false).unwrap();
    assert_eq!(link_entry.name, "link.desktop");
    assert_eq!(link_entry.display_name, "link.desktop");

    let pictured_entry = inspect_path(&pictured, false).unwrap();
    assert_eq!(pictured_entry.name, "pictured.desktop");
    assert_eq!(pictured_entry.display_name, "Custom Picture App");
    assert_eq!(pictured_entry.thumbnail.as_deref(), Some(badge.as_path()));
}

#[test]
fn trusted_desktop_launcher_icon_names_omit_same_form_mime_fallbacks() {
    let dir = tempfile::tempdir().unwrap();
    let write_desktop = |filename: &str, contents: &str, mode: u32| {
        let path = dir.path().join(filename);
        fs::write(&path, contents).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    };

    let full_color = write_desktop(
        "frame.desktop",
        "[Desktop Entry]\nType=Application\nName=Frame\nIcon=org.hexmoss.Frame\nExec=frame %U\n",
        0o755,
    );
    let symbolic = write_desktop(
        "tool.desktop",
        "[Desktop Entry]\nType=Application\nName=Tool\nIcon=org.hexmoss.Tool-symbolic\nExec=tool\n",
        0o755,
    );
    let no_icon = write_desktop(
        "plain.desktop",
        "[Desktop Entry]\nType=Application\nName=Plain\nExec=true\n",
        0o755,
    );
    let untrusted = write_desktop(
        "untrusted.desktop",
        "[Desktop Entry]\nType=Application\nName=Frame\nIcon=org.hexmoss.Frame\nExec=frame %U\n",
        0o644,
    );

    let full_entry = inspect_path(&full_color, false).unwrap();
    assert_eq!(
        full_entry.icon_names(),
        vec![
            "org.hexmoss.Frame".to_owned(),
            "application-x-executable-symbolic".to_owned(),
        ]
    );

    let symbolic_entry = inspect_path(&symbolic, false).unwrap();
    assert_eq!(
        symbolic_entry.icon_names(),
        vec![
            "org.hexmoss.Tool-symbolic".to_owned(),
            "application-x-executable".to_owned(),
        ]
    );

    let no_icon_entry = inspect_path(&no_icon, false).unwrap();
    let no_icon_names = no_icon_entry.icon_names();
    assert_eq!(
        no_icon_names.first().map(String::as_str),
        Some("application-x-desktop")
    );
    assert_eq!(
        no_icon_names.last().map(String::as_str),
        Some("text-x-generic")
    );

    let untrusted_entry = inspect_path(&untrusted, false).unwrap();
    let untrusted_names = untrusted_entry.icon_names();
    assert_eq!(
        untrusted_names.first().map(String::as_str),
        Some("application-x-desktop")
    );
    assert_eq!(
        untrusted_names.last().map(String::as_str),
        Some("text-x-generic")
    );
}

#[test]
fn is_path_locked_matches_read_write_and_parent_writability_matrix() {
    let dir = tempfile::tempdir().unwrap();
    let writable_parent = dir.path().join("writable");
    let readonly_parent = dir.path().join("readonly");
    fs::create_dir(&writable_parent).unwrap();
    fs::create_dir(&readonly_parent).unwrap();

    let make = |parent: &Path, name: &str, mode: u32| {
        let p = parent.join(name);
        fs::write(&p, b"data").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(mode)).unwrap();
        p
    };

    let writable_file = make(&writable_parent, "rw.txt", 0o644);
    let readonly_in_writable = make(&writable_parent, "ro.txt", 0o444);
    let writeonly_file = make(&writable_parent, "wo.txt", 0o222);
    let readonly_in_readonly = make(&readonly_parent, "ro.txt", 0o444);
    let broken = writable_parent.join("broken");
    std::os::unix::fs::symlink(writable_parent.join("missing"), &broken).unwrap();
    fs::set_permissions(&readonly_parent, fs::Permissions::from_mode(0o555)).unwrap();

    assert!(!is_path_locked(&writable_file, false, Some(true)));
    assert!(!is_path_locked(&writable_file, false, Some(false)));
    assert!(!is_path_locked(&writable_file, false, None));

    assert!(is_path_locked(&readonly_in_writable, false, Some(true)));
    assert!(!is_path_locked(&readonly_in_writable, false, Some(false)));
    assert!(is_path_locked(&readonly_in_writable, false, None));

    assert!(is_path_locked(&writeonly_file, false, Some(true)));
    assert!(is_path_locked(&writeonly_file, false, Some(false)));
    assert!(is_path_locked(&writeonly_file, false, None));

    assert!(!is_path_locked(&readonly_in_readonly, false, Some(false)));
    assert!(!is_path_locked(&readonly_in_readonly, false, None));

    assert!(!is_path_locked(&broken, true, Some(true)));
    assert!(!is_path_locked(&broken, true, None));

    let _ = fs::set_permissions(&readonly_parent, fs::Permissions::from_mode(0o755));
    let _ = fs::set_permissions(&writeonly_file, fs::Permissions::from_mode(0o644));
    let _ = fs::set_permissions(&readonly_in_writable, fs::Permissions::from_mode(0o644));
    let _ = fs::set_permissions(&readonly_in_readonly, fs::Permissions::from_mode(0o644));
}

#[test]
fn inspect_dir_entry_prechecked_with_snapshot_matches_inspect_path() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("folder");
    let file = dir.path().join("sample.txt");
    fs::create_dir(&sub).unwrap();
    fs::write(&file, b"hello").unwrap();

    let db = mime_db();
    let snapshot = user_dirs_snapshot();
    for path in [&sub, &file] {
        let direct = inspect_path(path, false).unwrap();
        let prechecked = inspect_dir_entry_prechecked(
            path,
            true,
            false,
            Some(false),
            &db,
            None,
            None,
            Some(&snapshot),
        )
        .unwrap();
        assert_eq!(prechecked.display_name, direct.display_name);
        assert_eq!(prechecked.icon_name, direct.icon_name);
        assert_eq!(prechecked.is_locked, direct.is_locked);
        assert_eq!(prechecked.mime_type, direct.mime_type);
    }
}
