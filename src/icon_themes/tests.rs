use super::*;

#[test]
fn an_icon_is_had_by_a_theme_holding_it_at_any_size_in_any_base() {
    let dir = tempfile::tempdir().unwrap();
    let (empty, share) = (dir.path().join("empty"), dir.path().join("share"));
    let apps = share.join("hicolor/96x96/apps");
    std::fs::create_dir_all(&apps).unwrap();
    std::fs::write(apps.join("distro-logo.png"), b"png").unwrap();
    let bases = [empty, share];
    assert!(has_icon("distro-logo", &bases));
    assert!(!has_icon("other-logo", &bases));
    assert!(!has_icon("distro", &bases));
}
