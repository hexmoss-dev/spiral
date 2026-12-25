use super::*;

fn p(path: &str) -> PathBuf {
    PathBuf::from(path)
}

#[test]
fn one_file_is_named_and_several_are_counted() {
    let copy = |sources: &[&str]| JobKind::Transfer {
        pairs: sources
            .iter()
            .map(|s| (p(s), p("/home/me/Backup")))
            .collect(),
        is_move: false,
    };
    assert_eq!(
        copy(&["/home/me/a.txt"]).description(),
        "Copying “a.txt” to “Backup”"
    );
    assert_eq!(
        copy(&["/home/me/a.txt", "/home/me/b.txt"]).description(),
        "Copying 2 files to “Backup”"
    );
    assert_eq!(copy(&["/home/me/a.txt"]).done_message(), "Copied “a.txt”");
    let rename = JobKind::Rename {
        renames: vec![(p("/home/me/old.txt"), "new.txt".into())],
    };
    assert_eq!(rename.description(), "Renaming “old.txt” to “new.txt”");
    assert_eq!(rename.done_message(), "Renamed to “new.txt”");
}

#[test]
fn a_name_holding_a_placeholder_is_shown_as_it_is() {
    let copy = JobKind::Transfer {
        pairs: vec![(p("/home/me/50%t.txt"), p("/home/me/%s"))],
        is_move: false,
    };
    assert_eq!(copy.description(), "Copying “50%t.txt” to “%s”");
    let gather = JobKind::NewFolderWith {
        parent: p("/home/me"),
        name: "%s".into(),
        files: vec![p("/home/me/%t")],
    };
    assert_eq!(gather.description(), "Moving “%t” to “%s”");
}

#[test]
fn files_gathered_into_a_new_folder_are_moving_into_it() {
    let job = JobKind::NewFolderWith {
        parent: p("/home/me"),
        name: "Box".into(),
        files: vec![p("/home/me/x"), p("/home/me/y")],
    };
    assert_eq!(job.description(), "Moving 2 files to “Box”");
    assert_eq!(job.done_message(), "Created folder “Box”");
}

#[test]
fn only_jobs_that_make_files_have_a_destination() {
    let copy = JobKind::Transfer {
        pairs: vec![(p("/home/me/a"), p("/home/me/Backup"))],
        is_move: true,
    };
    assert_eq!(copy.destination(), Some(Path::new("/home/me/Backup")));
    let trash = JobKind::Trash {
        files: vec![p("/home/me/a")],
    };
    assert_eq!(trash.destination(), None);
}

#[test]
fn time_left_is_rounded_up_to_the_unit_it_is_said_in() {
    assert_eq!(time_left(0), "0 seconds");
    assert_eq!(time_left(1), "1 second");
    assert_eq!(time_left(59), "59 seconds");
    assert_eq!(time_left(60), "1 minute");
    assert_eq!(time_left(61), "2 minutes");
    assert_eq!(time_left(3600), "1 hour");
    assert_eq!(time_left(3601), "2 hours");
}

#[test]
fn a_file_is_named_by_its_last_component() {
    assert_eq!(name(Path::new("/home/me/a b.txt")), "a b.txt");
    assert_eq!(name(Path::new("/")), "/");
}

#[test]
fn only_transfers_are_pausable_and_paused_status_stays_active() {
    let copy = JobKind::Transfer {
        pairs: vec![(p("/a"), p("/b"))],
        is_move: false,
    };
    let mv = JobKind::Transfer {
        pairs: vec![(p("/a"), p("/b"))],
        is_move: true,
    };
    let compress = JobKind::Compress {
        files: vec![p("/a")],
        dest: p("/b"),
        file_name: "out.tar.gz".into(),
        password: None,
    };
    let extract = JobKind::Extract {
        archives: vec![p("/a.tar.gz")],
        dest: p("/b"),
    };
    let rename = JobKind::Rename {
        renames: vec![(p("/a"), "b".into())],
    };
    let mkdir = JobKind::CreateFolder {
        parent: p("/"),
        name: "dir".into(),
    };
    assert!(copy.is_pausable());
    assert!(mv.is_pausable());
    assert!(!compress.is_pausable());
    assert!(!extract.is_pausable());
    assert!(!rename.is_pausable());
    assert!(!mkdir.is_pausable());

    let paused = JobSnapshot {
        id: JobId(1),
        description: copy.description(),
        detail: "Paused".into(),
        fraction: 0.5,
        status: JobStatus::Paused,
        pausable: true,
    };
    assert!(!paused.is_finished());
}

#[test]
fn affected_paths_and_summarize_targets_bound_entries_and_preserve_mount_roots() {
    let mount = PathBuf::from("/run/media/ada/USB");
    let pairs: Vec<(PathBuf, PathBuf)> = (0..25)
        .map(|i| (mount.join(format!("sub/file-{i}.jpg")), p("/home/ada/Pics")))
        .collect();
    let copy = JobKind::Transfer {
        pairs,
        is_move: false,
    };
    assert!(copy.touches_any_mount(std::slice::from_ref(&mount)));
    assert!(!copy.touches_any_mount(&[p("/run/media/ada/USB2")]));

    let targets = summarize_targets(&copy.affected_paths());
    assert!(targets.len() <= MAX_REPORTED_TARGETS);
    assert!(targets.iter().any(|t| t.starts_with(&mount)));
    assert!(targets.iter().any(|t| t.starts_with("/home/ada")));

    let mount_src = JobKind::Transfer {
        pairs: vec![(mount.clone(), p("/home/ada/Backup"))],
        is_move: false,
    };
    assert!(
        summarize_targets(&mount_src.affected_paths())
            .iter()
            .any(|t| t == &mount)
    );
}
