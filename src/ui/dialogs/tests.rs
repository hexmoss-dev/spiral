use super::file_forms::folder_chooser_dialog;
use super::file_forms::validate_archive_name;
use super::file_forms::validate_batch_renames;
use super::secondary::tag_tick_foreground;
use super::*;
use crate::naming;
use crate::tags;
use std::path::PathBuf;

fn test_entry(dir: &Path, name: &str, is_dir: bool) -> FileEntry {
    FileEntry {
        path: dir.join(name),
        name: name.to_owned(),
        display_name: name.to_owned(),
        is_dir,
        ..Default::default()
    }
}

#[test]
fn name_exists_in_detects_broken_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink("/nonexistent/spiral-target", dir.path().join("dangling")).unwrap();
    assert!(
        name_exists_in(dir.path(), "dangling", &[]),
        "broken symlinks occupy a directory entry and must be reported as existing"
    );
}

#[test]
fn validate_batch_renames_rejects_invalid_names_and_collisions_but_allows_swaps() {
    let dir = tempfile::tempdir().unwrap();
    let entries = vec![
        test_entry(dir.path(), "a.txt", false),
        test_entry(dir.path(), "b.txt", false),
    ];

    assert!(
        validate_batch_renames(
            &entries,
            &[
                ("a.txt".into(), "b.txt".into()),
                ("b.txt".into(), "a.txt".into()),
            ]
        )
        .is_none()
    );

    for bad in ["", ".", "..", "sub/a.txt", "bad\0name"] {
        assert!(
            validate_batch_renames(
                &entries,
                &[
                    ("a.txt".into(), bad.into()),
                    ("b.txt".into(), "b.txt".into()),
                ]
            )
            .is_some(),
            "expected error for batch target {bad:?}"
        );
    }

    assert!(
        validate_batch_renames(
            &entries,
            &[
                ("a.txt".into(), "same.txt".into()),
                ("b.txt".into(), "same.txt".into()),
            ]
        )
        .is_some()
    );

    assert!(
        validate_batch_renames(
            &entries,
            &[
                ("a.txt".into(), "a.txt".into()),
                ("b.txt".into(), "a.txt".into()),
            ]
        )
        .is_some()
    );
}

#[test]
fn validate_archive_name_checks_stem_and_full_length() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        validate_archive_name(dir.path(), "Backup", ".tar.zst"),
        Verdict::Ok
    );
    for bad in ["", "   ", ".", "..", "../escape", "a/b", "a\0b"] {
        assert!(
            matches!(
                validate_archive_name(dir.path(), bad, ".zip"),
                Verdict::Error(_)
            ),
            "expected error for archive name {bad:?}"
        );
    }
    assert!(matches!(
        validate_archive_name(dir.path(), ".hidden", ".zip"),
        Verdict::Warning(_)
    ));
    if let Some(max) = naming::name_max(dir.path()) {
        let over = "x".repeat(max);
        assert!(matches!(
            validate_archive_name(dir.path(), &over, ".tar.zst"),
            Verdict::Error(_)
        ));
    }
}

#[test]
fn folder_chooser_rows_follow_density_tiers() {
    use crate::ui::views::tests::StyleProbe;
    use meridian_toolkit::Density;
    use meridian_toolkit::testing::Driver;

    let dir_path = PathBuf::from("/tmp/sub");
    let entry = FileEntry {
        path: dir_path.clone(),
        name: "sub".into(),
        display_name: "sub".into(),
        is_dir: true,
        ..FileEntry::default()
    };

    for density in Density::ALL {
        let entries = vec![entry.clone()];
        let choices = meridian_style::Choices {
            density,
            ..meridian_style::Choices::default()
        };
        let driver = Driver::with_size(520.0, 420.0, |_| {
            StyleProbe::new(choices, move || {
                folder_chooser_dialog(
                    WindowId(1),
                    Choosing::CopyTo,
                    Path::new("/tmp"),
                    &entries,
                    None,
                    Some(0),
                    false,
                )
            })
        });
        let expected = density.metrics().table_row;
        let row = driver
            .drawn_background_of_key(&dir_path)
            .expect("selected folder chooser row drawn");
        assert!(
            (row.rect.height - expected).abs() < 0.5,
            "{density:?}: folder chooser row height {} != table_row {expected}",
            row.rect.height
        );
    }
}

#[test]
fn tag_dot_tick_foreground_uses_wcag_luminance_for_bright_swatches() {
    let dark_ink = [0.0, 0.0, 0.0, 0.8];
    let white_ink = [1.0, 1.0, 1.0, 1.0];
    for bright in ["yellow", "green", "orange", "#f6d32d", "#57e389", "#ffa348"] {
        assert_eq!(
            tag_tick_foreground(tags::rgba(bright)),
            dark_ink,
            "bright swatch {bright} must use dark tick ink for WCAG contrast"
        );
    }
    for dark in ["red", "blue", "purple", "gray"] {
        assert_eq!(
            tag_tick_foreground(tags::rgba(dark)),
            white_ink,
            "dark swatch {dark} must use white tick ink"
        );
    }
}
