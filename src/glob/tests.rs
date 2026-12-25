use super::matches;

#[test]
fn globs() {
    assert!(matches("*.txt", "notes.txt"));
    assert!(!matches("*.txt", "notes.md"));
    assert!(matches("*.[pP][nN][gG]", "photo.png"));
    assert!(!matches("*.[pP][nN][gG]", "photo.jpg"));
    assert!(matches("scan[0-9].pdf", "scan3.pdf"));
    assert!(!matches("scan[!0-9].pdf", "scan3.pdf"));
    assert!(matches("[]x]", "]"));
    assert!(matches("a[b", "a[b"));
    assert!(matches("résumé.*", "résumé.odt"));
    assert!(matches("*", ""));
    assert!(!matches("?", ""));
    assert!(matches("*.tar.*", "backup.tar.tar.zst"));
    assert!(matches("a*b*c", "aXbYbZc"));
    assert!(!matches("a*b*c", "aXbYbZ"));
    assert!(matches("IMG_????.jpg", "img_0042.JPG"), "case aside");
}

#[test]
fn a_pattern_full_of_stars_does_not_try_every_split_of_the_name() {
    let pattern = "*?".repeat(40) + "x";
    let name = "a-perfectly-ordinary-holiday-photo-from-the-summer-of-2025.jpeg";
    assert!(!matches(&pattern, name));
    assert!(matches(&pattern, &format!("{name}x")));
}
