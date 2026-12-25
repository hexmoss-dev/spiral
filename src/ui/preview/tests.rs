use super::*;

#[test]
fn a_picture_opens_at_its_own_size_between_the_floor_and_the_room() {
    let room = (1148.0, 656.0);
    // Small: raised to the floor, in its own proportions.
    assert_eq!(fitted(320.0, 240.0, room), (560.0, 420.0));
    assert_eq!(fitted(48.0, 48.0, room), (485.0, 485.0));
    // In between: as it is.
    assert_eq!(fitted(800.0, 600.0, room), (800.0, 600.0));
    // Large: reduced to the room.
    assert_eq!(fitted(1920.0, 1080.0, room), (1148.0, 646.0));
    // The floor never takes it past the room.
    assert_eq!(fitted(100.0, 400.0, (400.0, 300.0)), (75.0, 300.0));
    // Pages fill the room whatever their size.
    assert_eq!(filled(320.0, 240.0, room), (875.0, 656.0));
    assert_eq!(filled(720.0, 1280.0, room), (369.0, 656.0));
}

#[test]
fn the_room_is_a_share_of_the_window() {
    assert_eq!(room(Some((1400.0, 800.0))), (1148.0, 656.0));
    assert_eq!(room(Some((100.0, 100.0))), (MIN_SIDE, MIN_SIDE));
    assert_eq!(room(None), ROOM_UNKNOWN);
}

fn picture(width: f32, height: f32) -> Preview {
    let mut preview = Preview::of(FileEntry::default(), 0);
    preview.shown = Shown::Picture(PathBuf::from("/x.png"), Some((width, height)));
    preview.loading = false;
    preview
}

#[test]
fn zooming_out_stops_at_the_fit_and_in_stops_at_its_most() {
    let preview = picture(2000.0, 1000.0);
    let shape = (1000.0, 500.0);
    assert_eq!(preview.zoomed(ZOOM_STEP, shape), Some(0.5 * ZOOM_STEP));
    assert_eq!(
        preview.zoomed(1.0 / ZOOM_STEP, shape),
        None,
        "below the fit"
    );
    assert_eq!(preview.zoomed(0.0, shape), None, "fit");
    let mut deep = preview.clone();
    deep.zoom = Some(ZOOM_MAX);
    assert_eq!(deep.zoomed(ZOOM_STEP, shape), Some(ZOOM_MAX));
}

#[test]
fn a_double_tap_goes_to_the_picture_s_own_size_or_twice_a_small_one_s_fit() {
    let shape = (1000.0, 500.0);
    let large = picture(2000.0, 1000.0);
    assert_eq!(large.toggled(shape), Some(1.0));
    let small = picture(500.0, 250.0);
    assert_eq!(small.toggled(shape), Some(4.0));
    let mut zoomed = large.clone();
    zoomed.zoom = Some(1.0);
    assert_eq!(zoomed.toggled(shape), None, "and back");
}

#[test]
fn a_zoomed_picture_is_moved_no_further_than_its_edges() {
    let frame = (100.0, 100.0);
    assert_eq!(
        placed((50.0, 50.0), frame, (30.0, 30.0)),
        (0.0, 0.0),
        "smaller: middle"
    );
    assert_eq!(placed((300.0, 100.0), frame, (0.0, 0.0)), (0.0, 0.0));
    assert_eq!(placed((300.0, 100.0), frame, (500.0, 0.0)), (100.0, 0.0));
    assert_eq!(placed((300.0, 100.0), frame, (-500.0, 0.0)), (-100.0, 0.0));
    assert_eq!(
        placed((300.0, 100.0), frame, (0.0, 40.0)),
        (0.0, 0.0),
        "fits down"
    );
}

#[test]
fn text_preview_caps_large_files_without_splitting_utf8_sequences() {
    let short = TextPreview::from_limited_bytes(b"let x = 1;\n".to_vec());
    assert!(!short.truncated);
    assert_eq!(short.text.as_ref(), "let x = 1;\n");

    // Place a 3-byte character so TEXT_LIMIT cuts through its middle.
    let mut oversized = vec![b'a'; TEXT_LIMIT - 1];
    oversized.extend_from_slice("漢".as_bytes());
    oversized.push(b'z');
    let clipped = TextPreview::from_limited_bytes(oversized);
    assert!(clipped.truncated);
    assert_eq!(clipped.text.len(), TEXT_LIMIT - 1);
    assert!(!clipped.text.contains('\u{FFFD}'));
}

#[test]
fn a_file_stepped_to_keeps_the_shape_of_the_one_before_until_it_loads() {
    let room = (1400.0, 900.0);
    let before = picture(800.0, 600.0);
    let next = before.stepped_to(FileEntry::default(), 1);
    assert!(next.revealed && next.loading);
    assert_eq!(next.shape(room), before.shape(room));
    let mut loaded = next.clone();
    loaded.shown = Shown::Picture(PathBuf::from("/y.png"), Some((600.0, 800.0)));
    loaded.loading = false;
    assert_eq!(loaded.shape(room), (600.0, 800.0), "then its own");
    let after = loaded.stepped_to(FileEntry::default(), 2);
    let further = after.stepped_to(FileEntry::default(), 3);
    assert_eq!(
        further.shape(room),
        (600.0, 800.0),
        "stepped on before it loaded"
    );
    assert!(!Preview::of(FileEntry::default(), 4).revealed, "opened");
}

#[test]
fn the_arrows_step_over_folders_to_the_next_file() {
    let entry = |name: &str, is_dir: bool| FileEntry {
        path: PathBuf::from(name),
        is_dir,
        ..FileEntry::default()
    };
    let entries = [
        entry("a", false),
        entry("d", true),
        entry("b", false),
        entry("c", false),
    ];
    let path = |e: Option<&FileEntry>| e.map(|e| e.path.clone());
    assert_eq!(
        path(stepped(&entries, Path::new("a"), 1)),
        Some(PathBuf::from("b"))
    );
    assert_eq!(
        path(stepped(&entries, Path::new("b"), -1)),
        Some(PathBuf::from("a"))
    );
    assert_eq!(path(stepped(&entries, Path::new("c"), 1)), None, "the last");
    assert_eq!(
        path(stepped(&entries, Path::new("a"), -1)),
        None,
        "the first"
    );
}

#[test]
fn continuous_pinch_and_scroll_zoom_and_pan_preview() {
    let shape = (1000.0, 500.0);
    let mut preview = picture(2000.0, 1000.0);

    preview.pinch_step(Phase::Down, 1.0, (500.0, 250.0), shape, None);
    preview.pinch_step(Phase::Moved, 2.0, (500.0, 250.0), shape, None);
    assert_eq!(preview.zoom, Some(1.0));
    preview.pinch_step(Phase::Up, 2.0, (500.0, 250.0), shape, None);
    assert!(preview.pinch_start.is_none());

    preview.scroll_step(40.0, -25.0, false, false, shape);
    assert_eq!(preview.pan, (-40.0, 25.0));

    preview.scroll_step(0.0, -1.0, true, true, shape);
    assert_eq!(preview.zoom, Some(ZOOM_STEP));
}

#[test]
fn pinch_anchors_zoom_and_translation_around_focal_point() {
    let shape = (1000.0, 500.0);
    let mut preview = picture(2000.0, 1000.0);

    // Pinching at (600, 250) — 100 px right of frame center (500, 250) —
    // at 2x zoom shifts pan by -100 px so that image point stays under (600, 250).
    preview.pinch_step(Phase::Down, 1.0, (600.0, 250.0), shape, None);
    preview.pinch_step(Phase::Moved, 2.0, (600.0, 250.0), shape, None);
    assert_eq!(preview.zoom, Some(1.0));
    assert_eq!(preview.pan, (-100.0, 0.0));

    // Translating the two-finger midpoint +25 px right pans with the fingers.
    preview.pinch_step(Phase::Moved, 2.0, (625.0, 260.0), shape, None);
    assert_eq!(preview.pan, (-75.0, 10.0));
}

fn bmp_header_only(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = vec![0u8; 54];
    bytes[0..2].copy_from_slice(b"BM");
    bytes[2..6].copy_from_slice(&54u32.to_le_bytes());
    bytes[10..14].copy_from_slice(&54u32.to_le_bytes());
    bytes[14..18].copy_from_slice(&40u32.to_le_bytes());
    bytes[18..22].copy_from_slice(&width.to_le_bytes());
    bytes[22..26].copy_from_slice(&height.to_le_bytes());
    bytes[26..28].copy_from_slice(&1u16.to_le_bytes());
    bytes[28..30].copy_from_slice(&24u16.to_le_bytes());
    bytes
}

#[test]
fn oversized_image_bytes_or_pixels_never_falls_through_to_raw_file() {
    let dir = tempfile::tempdir().unwrap();
    let bomb = dir.path().join("bomb.bmp");
    fs::write(&bomb, bmp_header_only(10_000, 10_000)).unwrap();
    assert_eq!(image::image_dimensions(&bomb).unwrap(), (10_000, 10_000));
    let bomb_entry = FileEntry {
        path: bomb.clone(),
        mime_type: "image/bmp".into(),
        size: 54,
        thumbnail: None,
        ..FileEntry::default()
    };
    assert_eq!(
        load(&bomb_entry),
        Shown::Nothing,
        "pixel-count overflow without thumbnail must not return raw path"
    );

    let thumb = dir.path().join("thumb.bmp");
    fs::write(&thumb, bmp_header_only(64, 64)).unwrap();
    let bomb_with_thumb = FileEntry {
        thumbnail: Some(thumb.clone()),
        ..bomb_entry
    };
    assert_eq!(
        load(&bomb_with_thumb),
        Shown::Picture(thumb, Some((64.0, 64.0))),
        "pixel-count overflow with thumbnail must use thumbnail"
    );

    let huge_bytes = dir.path().join("huge.bmp");
    fs::write(&huge_bytes, bmp_header_only(64, 64)).unwrap();
    let huge_entry = FileEntry {
        path: huge_bytes,
        mime_type: "image/bmp".into(),
        size: IMAGE_LIMIT + 1,
        thumbnail: None,
        ..FileEntry::default()
    };
    assert_eq!(
        load(&huge_entry),
        Shown::Nothing,
        "byte-size overflow without thumbnail must not return raw path"
    );
}

#[test]
fn rendered_pdf_page_removes_temp_dir_on_drop() {
    let work = crate::sandbox::private_dir("spiral-pdf-test").unwrap();
    let page_path = work.join("page.png");
    fs::write(&page_path, b"png").unwrap();
    let rendered = RenderedPage {
        path: page_path,
        _dir: Arc::new(TempDirGuard(work.clone())),
    };
    let cloned = rendered.clone();
    drop(rendered);
    assert!(work.exists(), "temp dir must stay alive while cloned");
    drop(cloned);
    assert!(
        !work.exists(),
        "temp dir must be removed once last RenderedPage drops"
    );
}
