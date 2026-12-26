use super::*;

#[test]
fn the_selection_stays_on_its_files_when_they_are_put_in_another_order() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a.txt", "b.txt", "c.txt"] {
        std::fs::write(dir.path().join(name), name).unwrap();
    }
    let mut pane = PaneState::new(Location::Path(dir.path().to_path_buf()));
    pane.entries = Rc::new(
        ["a.txt", "b.txt", "c.txt"]
            .iter()
            .filter_map(|n| crate::entry::inspect_path(&dir.path().join(n), false))
            .collect(),
    );
    pane.selection_mut().press(0, Modifiers::default());
    let chosen = pane.selected_paths();
    Rc::make_mut(&mut pane.entries).reverse();
    pane.select_paths(&chosen);
    assert_eq!(pane.selected_paths(), vec![dir.path().join("a.txt")]);
    assert!(pane.selection.is_chosen(2));
}

#[test]
fn leave_caps_cached_search_results_by_count_and_size() {
    let mut pane = PaneState::new(Location::Path(PathBuf::from("/tmp/root")));
    pane.loading = false;

    // Oversized result set (> MAX_LEFT_SEARCH_ENTRIES) drops cached results
    // while retaining query so revisiting history re-runs via search_again.
    pane.search_open = true;
    pane.search.text = "huge".into();
    pane.search_results = Some(Rc::new(vec![
        FileEntry::default();
        MAX_LEFT_SEARCH_ENTRIES + 1
    ]));
    pane.push_location(Location::Path(PathBuf::from("/tmp/step1")));
    let huge = pane
        .left
        .get(&0)
        .and_then(|l| l.search.as_ref())
        .expect("step 0 search saved");
    assert_eq!(huge.query.text, "huge");
    assert!(huge.results.is_none());
    assert!(!huge.finished);

    // Saving more than MAX_LEFT_SEARCH_CACHES small searches evicts oldest
    // cached result vectors while keeping the 3 most recent ones intact.
    for i in 1..=5 {
        pane.search_open = true;
        pane.search.text = format!("q{i}");
        pane.search_results = Some(Rc::new(vec![FileEntry::default()]));
        pane.searching = false;
        pane.push_location(Location::Path(PathBuf::from(format!("/tmp/next{i}"))));
    }
    let retained: Vec<usize> = pane
        .left
        .iter()
        .filter_map(|(&step, left)| {
            left.search
                .as_ref()
                .is_some_and(|s| s.results.is_some())
                .then_some(step)
        })
        .collect();
    assert_eq!(retained.len(), MAX_LEFT_SEARCH_CACHES);
    assert!(pane.left[&1].search.as_ref().unwrap().results.is_none());
    assert!(pane.left[&2].search.as_ref().unwrap().results.is_none());
    assert!(pane.left[&3].search.as_ref().unwrap().results.is_some());
    assert!(pane.left[&4].search.as_ref().unwrap().results.is_some());
    assert!(pane.left[&5].search.as_ref().unwrap().results.is_some());
}

#[test]
fn select_paths_and_end_search_preserve_large_selections() {
    let root = PathBuf::from("/tmp/big-folder");
    let mut pane = PaneState::new(Location::Path(root.clone()));
    pane.loading = false;
    let entries: Vec<FileEntry> = (0..2000)
        .map(|i| {
            let name = format!("item-{i:04}.txt");
            FileEntry {
                path: root.join(&name),
                name: name.clone(),
                display_name: name,
                ..FileEntry::default()
            }
        })
        .collect();
    let expected: Vec<PathBuf> = entries
        .iter()
        .step_by(2)
        .map(|entry| entry.path.clone())
        .collect();
    pane.entries = Rc::new(entries.clone());

    pane.select_paths(&expected);
    assert_eq!(pane.selected_paths(), expected);

    // Search results pointing at nested paths under the root fold back to their
    // immediate top-level child without duplicates when ending search.
    let nested_results: Vec<FileEntry> = (0..200)
        .map(|i| FileEntry {
            path: root
                .join(format!("item-{:04}.txt", (i % 50) * 2))
                .join(format!("child-{i}.txt")),
            ..FileEntry::default()
        })
        .collect();
    pane.search_open = true;
    pane.search_results = Some(Rc::new(nested_results));
    let all_nested: Vec<usize> = (0..200).collect();
    pane.selection_mut().press(0, Modifiers::default());
    pane.selection_mut().band(all_nested, Modifiers::default());

    pane.end_search();
    assert_eq!(pane.selected_paths().len(), 50);
    assert_eq!(pane.cursor, Some(root.join("item-0000.txt")));
}
