use super::*;

#[test]
fn parses_xbel_bookmarks_newest_first() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    std::fs::write(&a, "a").unwrap();
    std::fs::write(&b, "b").unwrap();
    let ua = meridian_desktop::exec::uri_of_path(&a);
    let ub = meridian_desktop::exec::uri_of_path(&b);
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<xbel version="1.0">
  <bookmark href="{ua}" modified="2026-01-01T10:00:00Z"/>
  <bookmark href="{ub}" modified="2026-02-01T10:00:00Z"/>
  <bookmark href="file:///does/not/exist" modified="2026-03-01T10:00:00Z"/>
</xbel>"#
    );
    let items = parse_xbel(&xml);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].path, b);
    assert_eq!(items[1].path, a);
}
