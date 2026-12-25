use std::fs;
use std::path::Path;

use super::*;
use crate::ops::job::Resolution;
use crate::ops::question::{ErrorChoice, Question};

/// Every file under `at` with what it holds, by its path from `at`.
fn contents(at: &Path) -> Vec<(String, String)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() && !path.is_symlink() {
                walk(root, &path, out);
            } else {
                let rel = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                out.push((rel, fs::read_to_string(&path).unwrap_or_default()));
            }
        }
    }
    let mut out = Vec::new();
    walk(at, at, &mut out);
    out.sort();
    out
}

/// A file at the top, one a folder down and one two folders down.
fn tree(at: &Path) {
    fs::create_dir_all(at.join("sub/deep")).unwrap();
    fs::write(at.join("a.txt"), "a").unwrap();
    fs::write(at.join("sub/b.txt"), "b").unwrap();
    fs::write(at.join("sub/deep/c.txt"), "c").unwrap();
}

/// Runs jobs through a manager, answering their questions with `answer`.
struct Jobs {
    manager: JobManager,
    answer: Box<dyn FnMut(Question)>,
    questions: usize,
    last: Option<Ended>,
}

impl Jobs {
    fn new() -> Self {
        Self::answering(|question| panic!("asked {question:?}"))
    }

    fn answering(answer: impl FnMut(Question) + 'static) -> Self {
        Self {
            manager: JobManager::new(),
            answer: Box::new(answer),
            questions: 0,
            last: None,
        }
    }

    /// Runs events until the job `id` ends.
    fn finish(&mut self, id: JobId) -> &Ended {
        let events = self.manager.receiver();
        loop {
            match events.recv_blocking().unwrap() {
                JobEvent::Progress(snapshot) => self.manager.on_progress(snapshot),
                JobEvent::Asked(asked) => {
                    self.questions += 1;
                    (self.answer)(asked.question);
                }
                JobEvent::Finished {
                    snapshot,
                    failure,
                    outcome,
                } => {
                    let done = snapshot.id;
                    let ended = self.manager.on_finished(snapshot, failure, outcome);
                    if done == id {
                        self.last = ended;
                        return self.last.as_ref().unwrap();
                    }
                }
            }
        }
    }

    fn run(&mut self, kind: JobKind) -> &Ended {
        let id = self.manager.start(kind);
        let ended = self.finish(id);
        assert_eq!(ended.status, JobStatus::Done, "{:?}", ended.failure);
        ended
    }

    fn undo(&mut self) -> &Ended {
        let id = self.manager.undo().expect("something to undo");
        self.finish(id)
    }

    fn redo(&mut self) -> &Ended {
        let id = self.manager.redo().expect("something to redo");
        self.finish(id)
    }
}

#[test]
fn a_copied_folder_holds_everything_and_undo_takes_the_copy_away() {
    use std::os::unix::fs::PermissionsExt;

    let s = tempfile::tempdir().unwrap();
    tree(&s.path().join("src/tree"));
    fs::set_permissions(s.path().join("src/tree"), fs::Permissions::from_mode(0o750)).unwrap();
    fs::create_dir(s.path().join("dest")).unwrap();
    let mut jobs = Jobs::new();
    let ended = jobs.run(JobKind::Transfer {
        pairs: vec![(s.path().join("src/tree"), s.path().join("dest"))],
        is_move: false,
    });
    assert!(ended.undoable);
    assert_eq!(
        contents(&s.path().join("dest/tree")),
        contents(&s.path().join("src/tree"))
    );
    let mode = fs::metadata(s.path().join("dest/tree"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o750);
    jobs.undo();
    assert!(!s.path().join("dest/tree").exists());
    assert_eq!(contents(&s.path().join("src/tree")).len(), 3);
}

#[test]
fn a_moved_folder_leaves_nothing_behind_and_undo_and_redo_go_back_and_forth() {
    let s = tempfile::tempdir().unwrap();
    tree(&s.path().join("src/tree"));
    let before = contents(&s.path().join("src/tree"));
    fs::create_dir(s.path().join("dest")).unwrap();
    let mut jobs = Jobs::new();
    jobs.run(JobKind::Transfer {
        pairs: vec![(s.path().join("src/tree"), s.path().join("dest"))],
        is_move: true,
    });
    assert!(!s.path().join("src/tree").exists());
    assert_eq!(contents(&s.path().join("dest/tree")), before);
    jobs.undo();
    assert!(!s.path().join("dest/tree").exists());
    assert_eq!(contents(&s.path().join("src/tree")), before);
    assert!(jobs.manager.can_redo());
    jobs.redo();
    assert_eq!(contents(&s.path().join("dest/tree")), before);
    assert!(jobs.manager.can_undo() && !jobs.manager.can_redo());
}

#[test]
fn a_copy_beside_the_original_is_named_as_one() {
    let s = tempfile::tempdir().unwrap();
    fs::write(s.path().join("report.txt"), "r").unwrap();
    let mut jobs = Jobs::new();
    for _ in 0..2 {
        jobs.run(JobKind::Transfer {
            pairs: vec![(s.path().join("report.txt"), s.path().to_owned())],
            is_move: false,
        });
    }
    let names: Vec<String> = contents(s.path()).into_iter().map(|(n, _)| n).collect();
    assert_eq!(
        names,
        ["report (copy 2).txt", "report (copy).txt", "report.txt"]
    );
}

#[test]
fn a_file_replaced_by_a_copy_holds_the_copy_and_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt;
    let s = tempfile::tempdir().unwrap();
    fs::create_dir_all(s.path().join("from")).unwrap();
    fs::create_dir_all(s.path().join("to")).unwrap();
    fs::write(s.path().join("from/a.sh"), "new").unwrap();
    fs::set_permissions(
        s.path().join("from/a.sh"),
        fs::Permissions::from_mode(0o750),
    )
    .unwrap();
    fs::write(s.path().join("to/a.sh"), "old").unwrap();
    let mut jobs = Jobs::answering(|question| match question {
        Question::Conflict { merge, reply, .. } => {
            assert!(!merge);
            reply
                .send((crate::ops::job::Resolution::Replace, false))
                .unwrap();
        }
        other => panic!("asked {other:?}"),
    });
    jobs.run(JobKind::Transfer {
        pairs: vec![(s.path().join("from/a.sh"), s.path().join("to"))],
        is_move: false,
    });
    assert_eq!(jobs.questions, 1);
    assert_eq!(fs::read_to_string(s.path().join("to/a.sh")).unwrap(), "new");
    let mode = fs::metadata(s.path().join("to/a.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o750);
    assert_eq!(fs::read_dir(s.path().join("to")).unwrap().count(), 1);
}

#[test]
fn folders_merge_and_a_skip_for_all_keeps_every_file_there() {
    let s = tempfile::tempdir().unwrap();
    tree(&s.path().join("from/tree"));
    tree(&s.path().join("to/tree"));
    fs::write(s.path().join("to/tree/a.txt"), "kept").unwrap();
    fs::write(s.path().join("from/tree/new.txt"), "n").unwrap();
    fs::write(s.path().join("from/tree/sub/deep/new_nested.txt"), "n").unwrap();
    let mut jobs = Jobs::answering(|question| match question {
        Question::Conflict {
            merge: true, reply, ..
        } => {
            reply
                .send((crate::ops::job::Resolution::Replace, false))
                .unwrap();
        }
        Question::Conflict {
            merge: false,
            reply,
            ..
        } => {
            reply
                .send((crate::ops::job::Resolution::Skip, true))
                .unwrap();
        }
        other => panic!("asked {other:?}"),
    });
    jobs.run(JobKind::Transfer {
        pairs: vec![(s.path().join("from/tree"), s.path().join("to"))],
        is_move: false,
    });
    // The folder, then one file; skipping for all leaves the rest unasked.
    assert_eq!(jobs.questions, 2);
    assert_eq!(
        fs::read_to_string(s.path().join("to/tree/a.txt")).unwrap(),
        "kept"
    );
    assert!(s.path().join("to/tree/new.txt").exists());
    assert!(s.path().join("to/tree/sub/deep/new_nested.txt").exists());
}

#[test]
fn a_folder_copied_into_itself_is_told_once_and_left_alone() {
    let s = tempfile::tempdir().unwrap();
    tree(&s.path().join("tree"));
    let mut jobs = Jobs::answering(|question| match question {
        Question::IntoItself {
            is_move: false,
            reply,
        } => reply.send(()).unwrap(),
        other => panic!("asked {other:?}"),
    });
    jobs.run(JobKind::Transfer {
        pairs: vec![(s.path().join("tree"), s.path().join("tree/sub"))],
        is_move: false,
    });
    assert_eq!(jobs.questions, 1);
    assert!(!s.path().join("tree/sub/tree").exists());
}

#[test]
fn a_deleted_folder_is_gone_with_everything_in_it_and_cannot_be_undone() {
    let s = tempfile::tempdir().unwrap();
    tree(&s.path().join("tree"));
    let mut jobs = Jobs::new();
    let ended = jobs.run(JobKind::Delete {
        files: vec![s.path().join("tree")],
    });
    assert!(!ended.undoable);
    assert!(!s.path().join("tree").exists());
}

#[test]
fn deleting_from_the_trash_takes_its_note_and_leaves_lookalikes_alone() {
    let s = tempfile::tempdir().unwrap();
    for dir in ["Trash", "project"] {
        fs::create_dir_all(s.path().join(dir).join("files")).unwrap();
        fs::create_dir_all(s.path().join(dir).join("info")).unwrap();
        fs::write(s.path().join(dir).join("files/old.txt"), "old").unwrap();
        fs::write(
            s.path().join(dir).join("info/old.txt.trashinfo"),
            "[Trash Info]",
        )
        .unwrap();
    }
    let mut jobs = Jobs::new();
    jobs.run(JobKind::Delete {
        files: vec![
            s.path().join("Trash/files/old.txt"),
            s.path().join("project/files/old.txt"),
        ],
    });
    assert!(!s.path().join("Trash/info/old.txt.trashinfo").exists());
    assert!(s.path().join("project/info/old.txt.trashinfo").exists());
}

#[test]
fn empty_trash_job_enumerates_and_deletes_regular_and_hidden_items_off_thread() {
    let s = tempfile::tempdir().unwrap();
    let trash = s.path().join("Trash");
    let files_dir = trash.join("files");
    let info_dir = trash.join("info");
    fs::create_dir_all(files_dir.join("nested")).unwrap();
    fs::create_dir_all(&info_dir).unwrap();
    let visible = files_dir.join("note.txt");
    let hidden = files_dir.join(".hidden");
    let nested_file = files_dir.join("nested/deep.txt");
    fs::write(&visible, "hello").unwrap();
    fs::write(&hidden, "secret").unwrap();
    fs::write(&nested_file, "deep").unwrap();
    fs::write(info_dir.join("note.txt.trashinfo"), "[Trash Info]").unwrap();
    fs::write(info_dir.join(".hidden.trashinfo"), "[Trash Info]").unwrap();
    fs::write(info_dir.join("nested.trashinfo"), "[Trash Info]").unwrap();

    let mut jobs = Jobs::new();
    let ended = jobs.run(JobKind::EmptyTrash {
        folders: Some(vec![trash.clone()]),
    });
    assert!(!ended.undoable);
    assert_eq!(ended.status, JobStatus::Done);
    assert_eq!(ended.outcome.deleted.len(), 3);
    assert!(!visible.exists());
    assert!(!hidden.exists());
    assert!(!files_dir.join("nested").exists());
    assert!(!info_dir.join("note.txt.trashinfo").exists());
    assert!(!info_dir.join(".hidden.trashinfo").exists());
    assert!(!info_dir.join("nested.trashinfo").exists());

    // Running again on an already-empty trash completes cleanly with nothing deleted.
    let second = jobs.run(JobKind::EmptyTrash {
        folders: Some(vec![trash]),
    });
    assert_eq!(second.status, JobStatus::Done);
    assert_eq!(second.outcome.deleted, Vec::<PathBuf>::new());
}

#[test]
fn a_batch_can_swap_two_names_and_undo_the_swap() {
    let s = tempfile::tempdir().unwrap();
    fs::write(s.path().join("a.txt"), "a").unwrap();
    fs::write(s.path().join("b.txt"), "b").unwrap();
    let mut jobs = Jobs::new();
    jobs.run(JobKind::Rename {
        renames: vec![
            (s.path().join("a.txt"), "b.txt".into()),
            (s.path().join("b.txt"), "a.txt".into()),
        ],
    });
    assert_eq!(fs::read_to_string(s.path().join("a.txt")).unwrap(), "b");
    jobs.undo();
    assert_eq!(fs::read_to_string(s.path().join("a.txt")).unwrap(), "a");
    assert_eq!(fs::read_dir(s.path()).unwrap().count(), 2);
}

#[test]
fn a_rename_onto_a_name_taken_fails_and_leaves_both() {
    let s = tempfile::tempdir().unwrap();
    fs::write(s.path().join("a.txt"), "a").unwrap();
    fs::write(s.path().join("b.txt"), "b").unwrap();
    let mut jobs = Jobs::new();
    let id = jobs.manager.start(JobKind::Rename {
        renames: vec![(s.path().join("a.txt"), "b.txt".into())],
    });
    assert_eq!(jobs.finish(id).status, JobStatus::Failed);
    assert_eq!(fs::read_to_string(s.path().join("b.txt")).unwrap(), "b");
    assert!(s.path().join("a.txt").exists());
}

#[test]
fn a_new_folder_with_a_selection_holds_it_until_undone() {
    let s = tempfile::tempdir().unwrap();
    fs::write(s.path().join("x"), "x").unwrap();
    fs::write(s.path().join("y"), "y").unwrap();
    let mut jobs = Jobs::new();
    jobs.run(JobKind::NewFolderWith {
        parent: s.path().to_owned(),
        name: "Box".into(),
        files: vec![s.path().join("x"), s.path().join("y")],
    });
    assert!(s.path().join("Box/x").exists() && s.path().join("Box/y").exists());
    jobs.undo();
    assert!(s.path().join("x").exists() && !s.path().join("Box").exists());
}

#[test]
fn a_new_document_is_a_copy_of_its_template_until_undone() {
    let s = tempfile::tempdir().unwrap();
    fs::write(s.path().join("template.md"), "# Notes").unwrap();
    let mut jobs = Jobs::new();
    jobs.run(JobKind::CreateFile {
        parent: s.path().to_owned(),
        name: "today.md".into(),
        template: Some(s.path().join("template.md")),
    });
    assert_eq!(
        fs::read_to_string(s.path().join("today.md")).unwrap(),
        "# Notes"
    );
    jobs.undo();
    assert!(!s.path().join("today.md").exists());
}

#[test]
fn links_point_at_their_files_and_undo_takes_only_the_links() {
    let s = tempfile::tempdir().unwrap();
    fs::write(s.path().join("report.pdf"), "r").unwrap();
    let mut jobs = Jobs::new();
    jobs.run(JobKind::Link {
        files: vec![s.path().join("report.pdf")],
        dest: s.path().to_owned(),
    });
    let link = s.path().join("Link to report.pdf");
    assert_eq!(fs::read_link(&link).unwrap(), s.path().join("report.pdf"));
    jobs.undo();
    assert!(!link.exists() && s.path().join("report.pdf").exists());
}

#[test]
fn permissions_go_down_the_tree_by_files_and_folders() {
    use std::os::unix::fs::PermissionsExt;
    let s = tempfile::tempdir().unwrap();
    tree(&s.path().join("tree"));
    let mut jobs = Jobs::new();
    jobs.run(JobKind::SetPermissions {
        folder: s.path().join("tree"),
        files: (0o640, 0o777),
        folders: (0o750, 0o777),
    });
    let mode = |p: &str| fs::metadata(s.path().join(p)).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode("tree/sub/deep/c.txt"), 0o640);
    assert_eq!(mode("tree/sub/deep"), 0o750);
}

#[test]
fn links_in_a_tree_are_changed_and_deleted_themselves_never_what_they_point_to() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let s = tempfile::tempdir().unwrap();
    let outside = s.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("key"), "secret").unwrap();
    fs::set_permissions(outside.join("key"), fs::Permissions::from_mode(0o600)).unwrap();
    tree(&s.path().join("tree"));
    symlink(outside.join("key"), s.path().join("tree/key")).unwrap();
    symlink(&outside, s.path().join("tree/sub/elsewhere")).unwrap();
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let linked = mode(&outside);
    let mut jobs = Jobs::new();
    jobs.run(JobKind::SetPermissions {
        folder: s.path().join("tree"),
        files: (0o666, 0o777),
        folders: (0o777, 0o777),
    });
    assert_eq!(mode(&s.path().join("tree/a.txt")), 0o666);
    assert_eq!(mode(&outside.join("key")), 0o600, "not through a link");
    assert_eq!(mode(&outside), linked, "the folder linked to");
    jobs.run(JobKind::Delete {
        files: vec![s.path().join("tree")],
    });
    assert!(!s.path().join("tree").exists());
    assert_eq!(fs::read_to_string(outside.join("key")).unwrap(), "secret");
}

#[test]
fn a_stopped_copy_leaves_no_partial_file() {
    let s = tempfile::tempdir().unwrap();
    fs::create_dir(s.path().join("to")).unwrap();
    fs::write(s.path().join("big"), vec![7u8; 64 * 1024 * 1024]).unwrap();
    let mut jobs = Jobs::new();
    let id = jobs.manager.start(JobKind::Transfer {
        pairs: vec![(s.path().join("big"), s.path().join("to"))],
        is_move: false,
    });
    jobs.manager.cancel(id);
    let status = jobs.finish(id).status;
    if status == JobStatus::Cancelled {
        assert_eq!(fs::read_dir(s.path().join("to")).unwrap().count(), 0);
    }
}

#[test]
fn what_a_job_changed_is_the_folders_it_touched() {
    let kind = JobKind::Transfer {
        pairs: vec![(PathBuf::from("/a/x"), PathBuf::from("/b"))],
        is_move: true,
    };
    let out = Outcome {
        moved: vec![(PathBuf::from("/a/x"), PathBuf::from("/b/x"))],
        ..Outcome::default()
    };
    assert_eq!(
        changed_folders(&kind, &out),
        [PathBuf::from("/a"), PathBuf::from("/b")]
    );
}

#[test]
fn replacing_or_merging_on_copy_is_not_undone_by_deleting_existing_target() {
    let s = tempfile::tempdir().unwrap();
    tree(&s.path().join("from/tree"));
    tree(&s.path().join("to/tree"));
    fs::write(s.path().join("to/tree/existing.txt"), "keep").unwrap();
    let mut jobs = Jobs::answering(|question| match question {
        Question::Conflict { reply, .. } => {
            reply
                .send((crate::ops::job::Resolution::Replace, true))
                .unwrap();
        }
        other => panic!("asked {other:?}"),
    });
    let ended = jobs.run(JobKind::Transfer {
        pairs: vec![(s.path().join("from/tree"), s.path().join("to"))],
        is_move: false,
    });
    assert!(
        !ended.undoable,
        "merging into existing folder must not delete it on undo"
    );
    assert_eq!(ended.outcome.created, Vec::<PathBuf>::new());
    assert_eq!(ended.outcome.replaced, [s.path().join("to/tree")]);
    assert!(s.path().join("to/tree/existing.txt").exists());
}

#[test]
fn moving_a_file_into_a_symlink_to_its_own_parent_keeps_the_file() {
    let s = tempfile::tempdir().unwrap();
    let real = s.path().join("real");
    let link = s.path().join("link");
    fs::create_dir(&real).unwrap();
    fs::write(real.join("keep.txt"), "safe").unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let mut jobs = Jobs::new();
    jobs.run(JobKind::Transfer {
        pairs: vec![(real.join("keep.txt"), link)],
        is_move: true,
    });
    assert_eq!(fs::read_to_string(real.join("keep.txt")).unwrap(), "safe");
}

#[test]
fn spawn_failure_emits_finished_event_and_records_failed_job() {
    let mut mgr = JobManager::new();
    let rx = mgr.receiver();
    let id = JobId(99);
    let kind = JobKind::CreateFolder {
        parent: PathBuf::from("/tmp"),
        name: "x".into(),
    };
    let snapshot = JobSnapshot {
        id,
        description: kind.description(),
        detail: String::new(),
        fraction: 0.0,
        status: JobStatus::Running,
        pausable: false,
    };
    mgr.record_spawn_failure(
        id,
        kind,
        Role::Asked,
        snapshot,
        CancelToken::default(),
        &std::io::Error::new(std::io::ErrorKind::WouldBlock, "thread limit"),
    );

    let ev = rx
        .try_recv()
        .expect("spawn failure must deliver Finished event");
    match ev {
        JobEvent::Finished {
            snapshot,
            failure,
            outcome,
        } => {
            assert_eq!(snapshot.id, id);
            assert_eq!(snapshot.status, JobStatus::Failed);
            assert!(
                failure
                    .as_deref()
                    .is_some_and(|m| m.contains("thread limit"))
            );
            let ended = mgr
                .on_finished(snapshot, failure, outcome)
                .expect("failed spawn must remain tracked for UI cleanup");
            assert_eq!(ended.status, JobStatus::Failed);
        }
        other => panic!("expected Finished event, got {other:?}"),
    }
}

#[test]
fn forget_finished_at_reschedules_on_early_jitter_and_staggered_completions() {
    let mut mgr = JobManager::new();
    let t0 = Instant::now();
    let make_entry = |id: u64, finished_at: Instant| {
        let kind = JobKind::CreateFolder {
            parent: PathBuf::from("/tmp"),
            name: format!("d{id}"),
        };
        let targets = super::summarize_targets(&kind.affected_paths());
        (
            JobId(id),
            Entry {
                kind: kind.clone(),
                targets,
                role: Role::Asked,
                snapshot: JobSnapshot {
                    id: JobId(id),
                    description: kind.description(),
                    detail: String::new(),
                    fraction: 1.0,
                    status: JobStatus::Done,
                    pausable: false,
                },
                cancel: CancelToken::default(),
                started: t0,
                finished: Some(finished_at),
                resuming: false,
            },
        )
    };
    mgr.jobs.push(make_entry(1, t0));
    mgr.jobs.push(make_entry(2, t0 + Duration::from_secs(2)));

    // Firing 1 ms before job 1 expires keeps both jobs and returns 1 ms remaining.
    let (removed, next) = mgr.forget_finished_at(
        (t0 + KEPT_DONE)
            .checked_sub(Duration::from_millis(1))
            .unwrap(),
    );
    assert_eq!(removed, []);
    assert_eq!(next, Some(Duration::from_millis(1)));
    assert_eq!(mgr.jobs.len(), 2);

    // At KEPT_DONE, job 1 is forgotten and job 2 returns 2 s remaining.
    let (removed, next) = mgr.forget_finished_at(t0 + KEPT_DONE);
    assert_eq!(removed, vec![JobId(1)]);
    assert_eq!(next, Some(Duration::from_secs(2)));
    assert_eq!(mgr.jobs.len(), 1);

    // After job 2 expires, nothing remains and no follow-up timer is needed.
    let (removed, next) = mgr.forget_finished_at(t0 + KEPT_DONE + Duration::from_secs(2));
    assert_eq!(removed, vec![JobId(2)]);
    assert_eq!(next, None);
    assert!(mgr.jobs.is_empty());
}

#[test]
fn replacing_directory_with_fifo_keeps_destination_intact() {
    let s = tempfile::tempdir().unwrap();
    let src_dir = s.path().join("from");
    let dst_dir = s.path().join("to");
    let target_dir = dst_dir.join("entry");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&target_dir).unwrap();
    fs::write(target_dir.join("keep.txt"), "precious").unwrap();

    let fifo = src_dir.join("entry");
    let cname = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    #[expect(unsafe_code, reason = "mkfifo is only reached through libc")]
    // SAFETY: `cname` is a valid NUL-terminated path inside our temporary directory.
    let rc = unsafe { libc::mkfifo(cname.as_ptr(), 0o600) };
    assert_eq!(rc, 0);

    let mut jobs = Jobs::answering(|q| match q {
        Question::Conflict { reply, .. } => {
            let _ = reply.send((Resolution::Replace, false));
        }
        Question::Error { reply, .. } => {
            let _ = reply.send(ErrorChoice::Skip);
        }
        other => panic!("asked {other:?}"),
    });
    jobs.run(JobKind::Transfer {
        pairs: vec![(fifo, dst_dir)],
        is_move: false,
    });
    assert_eq!(
        fs::read_to_string(target_dir.join("keep.txt")).unwrap(),
        "precious"
    );
}

#[test]
fn failed_rename_move_over_directory_preserves_destination() {
    use std::os::unix::fs::PermissionsExt;

    struct RestorePerm(PathBuf);
    impl Drop for RestorePerm {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        }
    }

    if rustix::process::getuid().is_root() {
        return;
    }
    let s = tempfile::tempdir().unwrap();
    let src_dir = s.path().join("from");
    let dst_dir = s.path().join("to");
    let target_dir = dst_dir.join("entry");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&target_dir).unwrap();
    fs::write(src_dir.join("entry"), "source").unwrap();
    fs::write(target_dir.join("keep.txt"), "precious").unwrap();

    fs::set_permissions(&src_dir, fs::Permissions::from_mode(0o555)).unwrap();
    let _restore = RestorePerm(src_dir.clone());

    let mut jobs = Jobs::answering(|q| match q {
        Question::Conflict { reply, .. } => {
            let _ = reply.send((Resolution::Replace, false));
        }
        Question::Error { reply, .. } => {
            let _ = reply.send(ErrorChoice::Skip);
        }
        other => panic!("asked {other:?}"),
    });
    jobs.run(JobKind::Transfer {
        pairs: vec![(src_dir.join("entry"), dst_dir)],
        is_move: true,
    });
    assert_eq!(
        fs::read_to_string(target_dir.join("keep.txt")).unwrap(),
        "precious"
    );
}

#[test]
fn undoing_merged_folder_move_keeps_preexisting_destination_files() {
    let s = tempfile::tempdir().unwrap();
    let src_tree = s.path().join("from/tree");
    let dst_tree = s.path().join("to/tree");
    fs::create_dir_all(src_tree.join("sub")).unwrap();
    fs::create_dir_all(dst_tree.join("sub")).unwrap();
    fs::write(src_tree.join("moved.txt"), "from-src").unwrap();
    fs::write(src_tree.join("sub/nested.txt"), "nested-src").unwrap();
    fs::write(dst_tree.join("existing.txt"), "keep-in-dst").unwrap();
    fs::write(dst_tree.join("sub/preexisting.txt"), "keep-nested").unwrap();

    let mut jobs = Jobs::answering(|q| match q {
        Question::Conflict {
            merge: true, reply, ..
        } => {
            let _ = reply.send((Resolution::Replace, false));
        }
        other => panic!("asked {other:?}"),
    });
    let ended = jobs.run(JobKind::Transfer {
        pairs: vec![(src_tree.clone(), s.path().join("to"))],
        is_move: true,
    });
    assert!(ended.undoable);
    assert!(!src_tree.exists());
    assert_eq!(
        fs::read_to_string(dst_tree.join("moved.txt")).unwrap(),
        "from-src"
    );
    assert_eq!(
        fs::read_to_string(dst_tree.join("existing.txt")).unwrap(),
        "keep-in-dst"
    );

    let undone = jobs.undo();
    assert_eq!(undone.status, JobStatus::Done, "{:?}", undone.failure);

    assert_eq!(
        fs::read_to_string(dst_tree.join("existing.txt")).unwrap(),
        "keep-in-dst"
    );
    assert_eq!(
        fs::read_to_string(dst_tree.join("sub/preexisting.txt")).unwrap(),
        "keep-nested"
    );
    assert!(!dst_tree.join("moved.txt").exists());
    assert!(!dst_tree.join("sub/nested.txt").exists());
    assert_eq!(
        fs::read_to_string(src_tree.join("moved.txt")).unwrap(),
        "from-src"
    );
    assert_eq!(
        fs::read_to_string(src_tree.join("sub/nested.txt")).unwrap(),
        "nested-src"
    );
}

fn active_entry(id: u64, kind: JobKind, detail: &str, fraction: f64) -> (JobId, Entry) {
    let pausable = kind.is_pausable();
    let targets = super::summarize_targets(&kind.affected_paths());
    (
        JobId(id),
        Entry {
            snapshot: JobSnapshot {
                id: JobId(id),
                description: kind.description(),
                detail: detail.into(),
                fraction,
                status: JobStatus::Running,
                pausable,
            },
            kind,
            targets,
            cancel: CancelToken::default(),
            role: Role::Asked,
            started: Instant::now(),
            finished: None,
            resuming: false,
        },
    )
}

#[test]
fn pause_and_resume_only_apply_to_pausable_jobs_and_keep_running_count() {
    let mut mgr = JobManager::new();
    mgr.jobs.push(active_entry(
        1,
        JobKind::Transfer {
            pairs: vec![(PathBuf::from("/a"), PathBuf::from("/b"))],
            is_move: false,
        },
        "50 MB of 100 MB, 5 seconds left (10 MB/s)",
        0.5,
    ));
    mgr.jobs.push(active_entry(
        2,
        JobKind::Compress {
            files: vec![PathBuf::from("/a")],
            dest: PathBuf::from("/b"),
            file_name: "archive.tar.gz".into(),
            password: None,
        },
        "",
        0.2,
    ));

    assert!(!mgr.pause(JobId(2)));
    assert!(!mgr.is_paused(JobId(2)));
    assert_eq!(mgr.snapshot(JobId(2)).unwrap().status, JobStatus::Running);

    assert!(mgr.pause(JobId(1)));
    assert!(mgr.is_paused(JobId(1)));
    assert_eq!(mgr.snapshot(JobId(1)).unwrap().status, JobStatus::Paused);
    assert!(!mgr.pause(JobId(1)));
    assert_eq!(mgr.running(), 2);

    assert!(mgr.resume(JobId(1)));
    assert!(!mgr.is_paused(JobId(1)));
    assert_eq!(mgr.snapshot(JobId(1)).unwrap().status, JobStatus::Running);
    assert!(!mgr.resume(JobId(1)));
}
