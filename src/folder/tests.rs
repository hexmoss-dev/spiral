use super::*;

#[test]
fn preload_directory_populates_inline_cached_thumbnails_and_respects_bounds() {
    struct RemoveOnDrop(std::path::PathBuf);
    impl Drop for RemoveOnDrop {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let photo = dir.path().join("photo.png");
    let note = dir.path().join("note.txt");
    fs::write(&photo, b"img").unwrap();
    fs::write(&note, b"txt").unwrap();

    let inspected = entry::inspect_path(&photo, false).unwrap();
    let mtime = crate::thumbnails::mtime_of(&inspected);
    let uri = meridian_desktop::exec::uri_of_path(&photo);
    let cached_png = crate::thumbnails::cache_path(&uri);
    fs::create_dir_all(cached_png.parent().unwrap()).unwrap();
    let mut raw = Vec::new();
    image::RgbaImage::from_pixel(4, 4, image::Rgba([0x11, 0x22, 0x33, 0xff]))
        .write_to(&mut std::io::Cursor::new(&mut raw), image::ImageFormat::Png)
        .unwrap();
    // Stamp via the public thumbnail path helper using the existing PNG writer.
    fs::write(&cached_png, raw).unwrap();
    let _cleanup = RemoveOnDrop(cached_png.clone());

    assert!(matches!(
        preload_directory(dir.path(), false, false, false, Duration::ZERO, 64),
        PreloadOutcome::TimedOut
    ));
    assert!(matches!(
        preload_directory(dir.path(), false, false, false, Duration::from_secs(1), 1),
        PreloadOutcome::TimedOut
    ));

    let PreloadOutcome::Complete(entries, err) =
        preload_directory(dir.path(), false, false, false, Duration::from_secs(1), 64)
    else {
        panic!("expected local directory preload to complete within bounds");
    };
    assert!(err.is_none());
    assert_eq!(entries.len(), 2);
    // Unstamped PNG must not be accepted as a valid cached thumbnail.
    let photo_entry = entries.iter().find(|e| e.path == photo).unwrap();
    assert!(photo_entry.thumbnail.is_none());

    // Write a properly stamped freedesktop thumbnail and verify inline hit.
    assert!(crate::thumbnails::stamp_for_test(&cached_png, &uri, mtime));
    let PreloadOutcome::Complete(entries, err) =
        preload_directory(dir.path(), false, false, false, Duration::from_secs(1), 64)
    else {
        panic!("expected preloaded entries with cached thumbnail");
    };
    assert!(err.is_none());
    let photo_entry = entries.iter().find(|e| e.path == photo).unwrap();
    assert_eq!(photo_entry.thumbnail.as_deref(), Some(cached_png.as_path()));
}
