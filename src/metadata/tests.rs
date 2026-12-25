use super::*;

#[test]
fn parses_key_tab_value_facts() {
    let raw = "width\t4000\nheight\t3000\ncamera\tFujifilm X-T5\naperture\t2.8\n";
    let facts = parse(raw);
    assert_eq!(facts.width, Some(4000));
    assert_eq!(facts.height, Some(3000));
    assert_eq!(facts.camera.as_deref(), Some("Fujifilm X-T5"));
    assert_eq!(facts.aperture, Some(2.8));
    assert_ne!(facts.rows(true), Vec::new());
    let rows_24 = Facts {
        taken: Some("2026-05-10T14:35:00".into()),
        ..Facts::default()
    }
    .rows(true);
    let rows_12 = Facts {
        taken: Some("2026-05-10T14:35:00".into()),
        ..Facts::default()
    }
    .rows(false);
    assert!(rows_24.iter().any(|(_, v)| v == "2026-05-10, 14:35"));
    assert!(rows_12.iter().any(|(_, v)| v == "2026-05-10, 2:35 PM"));
}

#[test]
fn header_size_rejects_short_jpeg_segment_length() {
    let malformed = [0xff, 0xd8, 0xff, 0xe1, 0x00, 0x01, 0xff, 0xc0];
    assert_eq!(image::header_size(&malformed), None);
}
