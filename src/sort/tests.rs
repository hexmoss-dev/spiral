use std::path::PathBuf;

use jiff::Timestamp;

use super::*;

#[test]
fn natural_sorting_orders_numbers_numerically() {
    let mut names = vec!["file10.txt", "file2.txt", "File1.txt", "file20.txt"];
    names.sort_by(|a, b| natural_cmp(a, b));
    assert_eq!(
        names,
        ["File1.txt", "file2.txt", "file10.txt", "file20.txt"]
    );
}

#[test]
fn merge_sorted_entries_matches_single_pass_sort_across_all_keys_and_batches() {
    let make = |name: &str, is_dir: bool, size: u64, mime: &str, sec: i64| FileEntry {
        path: PathBuf::from(format!("/tmp/merge/{name}")),
        name: name.to_owned(),
        display_name: name.to_owned(),
        is_dir,
        size,
        mime_type: mime.to_owned(),
        modified: Some(Timestamp::from_second(sec).unwrap()),
        trash_deleted: Some(Timestamp::from_second(sec + 5).unwrap()),
        ..FileEntry::default()
    };
    let all = vec![
        make("file10.txt", false, 300, "text/plain", 500),
        make("dir_b", true, 0, "inode/directory", 200),
        make("file2.png", false, 150, "image/png", 900),
        make("dir_a", true, 0, "inode/directory", 800),
        make("archive.tar", false, 150, "application/x-tar", 100),
        make("file1.txt", false, 999, "text/plain", 400),
        make("notes.md", false, 20, "text/markdown", 700),
        make("dir_c", true, 0, "inode/directory", 300),
    ];

    for key in [
        SortKey::Name,
        SortKey::Size,
        SortKey::Type,
        SortKey::Modified,
        SortKey::Trashed,
    ] {
        for reversed in [false, true] {
            for folders_first in [false, true] {
                let mut expected = all.clone();
                sort_entries(&mut expected, key, reversed, folders_first);

                // Pre-sorted batches (streaming worker path)
                let mut streamed = Vec::new();
                for chunk in all.chunks(3) {
                    let mut batch = chunk.to_vec();
                    sort_entries(&mut batch, key, reversed, folders_first);
                    merge_sorted_entries(&mut streamed, batch, key, reversed, folders_first);
                }
                let got_names: Vec<&str> = streamed.iter().map(|e| e.name.as_str()).collect();
                let exp_names: Vec<&str> = expected.iter().map(|e| e.name.as_str()).collect();
                assert_eq!(
                    got_names, exp_names,
                    "pre-sorted merge mismatch for {key:?} rev={reversed} ff={folders_first}"
                );

                // Unsorted incoming batches (fallback path, e.g. mid-stream sort change)
                let mut unsorted_merged = Vec::new();
                for chunk in all.chunks(3) {
                    merge_sorted_entries(
                        &mut unsorted_merged,
                        chunk.to_vec(),
                        key,
                        reversed,
                        folders_first,
                    );
                }
                let unsorted_names: Vec<&str> =
                    unsorted_merged.iter().map(|e| e.name.as_str()).collect();
                assert_eq!(
                    unsorted_names, exp_names,
                    "unsorted merge mismatch for {key:?} rev={reversed} ff={folders_first}"
                );
            }
        }
    }
}
