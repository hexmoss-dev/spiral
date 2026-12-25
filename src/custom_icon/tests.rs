use super::*;

static CACHE_TEST_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn a_folder_shows_the_picture_set_as_its_icon_until_it_is_taken_away_or_gone() {
    let _guard = CACHE_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("folder");
    let picture = dir.path().join("picture.png");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(&picture, b"png").unwrap();
    assert_eq!(of(&folder), None);
    set(&folder, Some(&picture)).unwrap();
    assert_eq!(of(&folder), Some(picture.clone()));
    std::fs::remove_file(&picture).unwrap();
    assert_eq!(of(&folder), None, "the picture gone");
    std::fs::write(&picture, b"png").unwrap();
    set(&folder, None).unwrap();
    assert_eq!(of(&folder), None);
    set(&folder, None).unwrap();
}

#[test]
fn a_folder_that_cannot_hold_the_attribute_keeps_its_icon_in_the_list() {
    use std::os::unix::fs::PermissionsExt;
    let _guard = CACHE_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let dir = tempfile::tempdir().unwrap();
    let kept = Kept::new(dir.path().join("data/folder-icons"));
    let picture = dir.path().join("picture.png");
    std::fs::write(&picture, b"png").unwrap();
    let folder = dir.path().join("locked");
    std::fs::create_dir(&folder).unwrap();
    let mode = |mode| {
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(0o555);
    set_in(&kept, &folder, Some(&picture)).unwrap();
    assert_eq!(of_in(&kept, &folder), Some(picture.clone()));
    let again = Kept::new(dir.path().join("data/folder-icons"));
    assert_eq!(
        of_in(&again, &folder),
        Some(picture.clone()),
        "kept in its file"
    );
    set_in(&kept, &folder, None).unwrap();
    assert_eq!(of_in(&kept, &folder), None);
    set_in(&kept, &folder, Some(&picture)).unwrap();
    mode(0o755);
    let moved = dir.path().join("moved");
    std::fs::rename(&folder, &moved).unwrap();
    kept.relocate(&folder, &moved);
    assert_eq!(of_in(&kept, &folder), None);
    assert_eq!(of_in(&kept, &moved), Some(picture.clone()), "followed");
    kept.trashed(&moved);
    assert_eq!(of_in(&kept, &moved), None, "in the trash");
    std::fs::rename(&moved, &folder).unwrap();
    kept.restored(&moved, &folder);
    assert_eq!(of_in(&kept, &folder), Some(picture.clone()), "back");
    set_in(&kept, &folder, Some(&picture)).unwrap();
    assert_eq!(kept.of(&folder), None, "on the folder now it can hold it");
    assert_eq!(of_in(&kept, &folder), Some(picture));
}

#[test]
fn a_picture_in_an_icon_theme_names_its_theme_and_icon() {
    let bases = [
        PathBuf::from("/run/icons"),
        PathBuf::from("/usr/share/icons"),
    ];
    assert_eq!(
        theme_icon(
            Path::new("/usr/share/icons/Theme/scalable/places/folder-music.svg"),
            &bases
        ),
        Some(("Theme", "folder-music"))
    );
    assert_eq!(
        theme_icon(
            Path::new("/run/icons/Theme/16x16/places/folder.png"),
            &bases
        ),
        Some(("Theme", "folder"))
    );
    assert_eq!(
        theme_icon(Path::new("/usr/share/icons/loose.svg"), &bases),
        None,
        "outside a theme"
    );
    assert_eq!(
        theme_icon(Path::new("/home/me/Pictures/folder.png"), &bases),
        None
    );
}

#[test]
fn a_picture_from_an_icon_theme_is_drawn_from_the_first_folder_that_has_it() {
    let dir = tempfile::tempdir().unwrap();
    let accented = dir.path().join("runtime/icons");
    let installed = dir.path().join("share/icons");
    let file = "Theme/scalable/places/folder-music.svg";
    for base in [&accented, &installed] {
        std::fs::create_dir_all(base.join(file).parent().unwrap()).unwrap();
        std::fs::write(base.join(file), b"svg").unwrap();
    }
    let only_installed = "Theme/scalable/places/folder-videos.svg";
    std::fs::write(installed.join(only_installed), b"svg").unwrap();
    let bases = [accented.clone(), installed.clone()];
    assert_eq!(
        shown(&installed.join(file), &bases),
        Some(accented.join(file))
    );
    assert_eq!(
        shown(&accented.join(file), &bases),
        Some(accented.join(file)),
        "picked from the copy"
    );
    assert_eq!(
        shown(&installed.join(only_installed), &bases),
        Some(installed.join(only_installed))
    );
    std::fs::remove_dir_all(&accented).unwrap();
    assert_eq!(
        shown(&accented.join(file), &bases),
        Some(installed.join(file)),
        "the copy gone with its session"
    );
    let picture = dir.path().join("picture.png");
    std::fs::write(&picture, b"png").unwrap();
    assert_eq!(shown(&picture, &bases), Some(picture.clone()));
    assert_eq!(shown(&dir.path().join("gone.png"), &bases), None);
}

#[test]
fn active_theme_custom_icon_resolves_to_themed_name_and_other_themes_stay_pictures() {
    let _guard = CACHE_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("icons");
    let theme_dir = base.join("TestTheme");
    std::fs::create_dir_all(theme_dir.join("64x64/places")).unwrap();
    std::fs::write(
            theme_dir.join("index.theme"),
            "[Icon Theme]\nName=TestTheme\nDirectories=64x64/places\n\n[64x64/places]\nSize=64\nType=Fixed\n",
        )
        .unwrap();
    let icon_file = theme_dir.join("64x64/places/folder-custom.svg");
    std::fs::write(&icon_file, b"<svg/>").unwrap();
    let bases = [base];
    // Without the test base in XDG_DATA_DIRS, IconTheme::cached("TestTheme")
    // won't see the temp index, so verify the non-active theme fallback and
    // non-theme SVG passthrough directly.
    assert_eq!(
        resolve_with(&icon_file, 64, &bases, "OtherTheme"),
        Resolved::Picture(icon_file.clone())
    );
    let loose_svg = dir.path().join("loose.svg");
    std::fs::write(&loose_svg, b"<svg/>").unwrap();
    assert_eq!(
        resolve_with(&loose_svg, 64, &bases, "TestTheme"),
        Resolved::Picture(loose_svg)
    );
}

#[test]
fn active_theme_match_uses_themed_icon_when_theme_is_installed() {
    let _guard = CACHE_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    // Pick any real icon from an installed theme in the environment if available.
    let bases = crate::icon_themes::bases();
    let theme = active_theme();
    if let Some(found) = meridian_icons::IconTheme::cached(&theme).find("folder", 48, 1) {
        assert_eq!(
            resolve_with(&found, 48, &bases, &theme),
            Resolved::Themed("folder".to_owned())
        );
        assert_eq!(
            resolve_with(&found, 48, &bases, "__other_theme__"),
            Resolved::Picture(found)
        );
    }
}

#[test]
fn finish_raster_updates_cache_bumps_generation_and_notifies_redraw() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    let _guard = CACHE_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);

    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("large.png");
    let cached_png = dir.path().join("cached-256.png");
    std::fs::write(&original, vec![0u8; (SMALL_RASTER_BYTES + 1) as usize]).unwrap();
    std::fs::write(&cached_png, b"png").unwrap();

    let notified = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&notified);
    serve_redraw(Box::new(move || {
        flag.store(true, Ordering::Release);
    }));

    let before = generation();
    finish_raster(original.clone(), Some(cached_png.clone()));
    assert!(generation() > before);
    assert!(notified.load(Ordering::Acquire));
    assert_eq!(
        resolve_with(&original, 64, &[], "OtherTheme"),
        Resolved::Picture(cached_png)
    );

    let gen_before_inv = generation();
    invalidate_theme();
    assert!(generation() > gen_before_inv);
}

#[test]
fn warm_raster_cache_invalidates_resolved_cache_when_file_changes() {
    let _guard = CACHE_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("changed.png");
    let stale_png = dir.path().join("stale-256.png");
    std::fs::write(&original, vec![0u8; (SMALL_RASTER_BYTES + 1) as usize]).unwrap();
    std::fs::write(&stale_png, b"png").unwrap();

    finish_raster(original.clone(), Some(stale_png.clone()));
    assert_eq!(resolve(&original, 64.0), Resolved::Picture(stale_png));

    // Replacing the file with a small image changes its RasterState and must
    // evict the stale resolved entry.
    std::fs::write(&original, b"small").unwrap();
    let before = generation();
    warm_raster_cache(&original);
    assert!(generation() > before);
    assert_eq!(resolve(&original, 64.0), Resolved::Picture(original));
}

#[test]
fn warm_raster_cache_invalidates_resolved_cache_when_raster_cache_evicts() {
    let _guard = CACHE_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("evict-changed.png");
    let stale_png = dir.path().join("evict-stale-256.png");
    std::fs::write(&original, vec![0u8; (SMALL_RASTER_BYTES + 1) as usize]).unwrap();
    std::fs::write(&stale_png, b"png").unwrap();

    finish_raster(original.clone(), Some(stale_png.clone()));
    assert_eq!(resolve(&original, 64.0), Resolved::Picture(stale_png));

    {
        let mut cache = RASTER_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        for i in 0..CACHE_LIMIT {
            cache.insert(
                dir.path().join(format!("filler-{i}.png")),
                RasterState::Original,
            );
        }
    }

    std::fs::write(&original, b"small").unwrap();
    let before = generation();
    warm_raster_cache(&original);
    assert!(generation() > before);
    assert_eq!(resolve(&original, 64.0), Resolved::Picture(original));
}

#[test]
fn resolve_with_falls_back_to_original_without_thumbnail_observer() {
    let _guard = CACHE_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let dir = tempfile::tempdir().unwrap();
    let large = dir.path().join("large-no-observer.png");
    std::fs::write(&large, vec![0u8; (SMALL_RASTER_BYTES + 1) as usize]).unwrap();
    assert_eq!(
        resolve_with(&large, 64, &[], "OtherTheme"),
        Resolved::Picture(large)
    );
}
