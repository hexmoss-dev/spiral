use super::*;

#[test]
fn templates_cache_hits_within_ttl_and_reloads_on_dir_change_or_expiry() {
    TEMPLATES_CACHE.with(|cache| *cache.borrow_mut() = None);
    let dir_a = tempfile::tempdir().expect("tempdir a");
    let dir_b = tempfile::tempdir().expect("tempdir b");
    std::fs::write(dir_a.path().join("Note.txt"), b"").expect("write a");
    std::fs::write(dir_b.path().join("Report.md"), b"").expect("write b");

    let start = Instant::now();
    let mut scans = 0_u32;

    let first = list_at(Some(dir_a.path().to_path_buf()), start, |root| {
        scans += 1;
        scan(root, MAX_DEPTH)
    });
    assert_eq!(scans, 1);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].label, "Note.txt");

    let second = list_at(
        Some(dir_a.path().to_path_buf()),
        start + Duration::from_secs(1),
        |root| {
            scans += 1;
            scan(root, MAX_DEPTH)
        },
    );
    assert_eq!(scans, 1, "templates cache must hit within TTL");
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].label, "Note.txt");

    let third = list_at(
        Some(dir_b.path().to_path_buf()),
        start + Duration::from_secs(1),
        |root| {
            scans += 1;
            scan(root, MAX_DEPTH)
        },
    );
    assert_eq!(scans, 2, "changing templates root must reload");
    assert_eq!(third.len(), 1);
    assert_eq!(third[0].label, "Report.md");

    let fourth = list_at(
        Some(dir_b.path().to_path_buf()),
        start + Duration::from_secs(1) + CACHE_TTL,
        |root| {
            scans += 1;
            scan(root, MAX_DEPTH)
        },
    );
    assert_eq!(scans, 3, "expired templates cache must reload");
    assert_eq!(fourth.len(), 1);
    TEMPLATES_CACHE.with(|cache| *cache.borrow_mut() = None);
}
