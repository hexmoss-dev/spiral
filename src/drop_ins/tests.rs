use super::*;

fn write_entry(dir: &Path, filename: &str, name: &str, body: &str) {
    std::fs::write(
        dir.join(filename),
        format!("[Desktop Entry]\nType=Application\nName={name}\n{body}\n"),
    )
    .unwrap();
}

#[test]
fn menu_cache_hits_within_ttl_and_reloads_on_dir_change_or_expiry() {
    MENU_CACHE.with(|cache| cache.borrow_mut().clear());
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    write_entry(dir_a.path(), "a.desktop", "Alpha", "Exec=true");
    write_entry(dir_b.path(), "b.desktop", "Beta", "Exec=true");

    let start = Instant::now();
    let mut loads = 0u32;
    let first = menu_entries_at(
        "test-menu",
        vec![dir_a.path().to_path_buf()],
        start,
        |dirs| {
            loads += 1;
            load(dirs)
        },
    );
    assert_eq!(loads, 1);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].name(), "Alpha");

    let second = menu_entries_at(
        "test-menu",
        vec![dir_a.path().to_path_buf()],
        start + Duration::from_secs(1),
        |dirs| {
            loads += 1;
            load(dirs)
        },
    );
    assert_eq!(loads, 1);
    assert_eq!(second.len(), 1);

    let third = menu_entries_at(
        "test-menu",
        vec![dir_b.path().to_path_buf()],
        start + Duration::from_secs(1),
        |dirs| {
            loads += 1;
            load(dirs)
        },
    );
    assert_eq!(loads, 2);
    assert_eq!(third.len(), 1);
    assert_eq!(third[0].name(), "Beta");

    let fourth = menu_entries_at(
        "test-menu",
        vec![dir_b.path().to_path_buf()],
        start + Duration::from_secs(1) + CACHE_TTL,
        |dirs| {
            loads += 1;
            load(dirs)
        },
    );
    assert_eq!(loads, 3);
    assert_eq!(fourth.len(), 1);
    MENU_CACHE.with(|cache| cache.borrow_mut().clear());
}

#[test]
fn load_deduplicates_skips_hidden_and_sorts_entries() {
    let high = tempfile::tempdir().unwrap();
    let low = tempfile::tempdir().unwrap();
    write_entry(high.path(), "20-second.desktop", "Override", "Exec=true");
    write_entry(
        high.path(),
        "10-hidden.desktop",
        "Hidden",
        "Exec=true\nNoDisplay=true",
    );
    write_entry(low.path(), "20-second.desktop", "Shadowed", "Exec=true");
    write_entry(low.path(), "05-first.desktop", "First", "Exec=true");

    let loaded = load(&[high.path().to_path_buf(), low.path().to_path_buf()]);
    let names: Vec<String> = loaded.into_iter().map(|entry| entry.name()).collect();
    assert_eq!(names, vec!["First", "Override"]);
}
