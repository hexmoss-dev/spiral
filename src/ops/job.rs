//! What a file operation does, how it is worded while it runs and once it is done, and what
//! it got through, for undo and for the folders on screen to follow.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::tr;
use meridian_toolkit::Secret;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct JobId(pub u64);

/// What a job does. `Transfer` pairs are (source, destination folder).
#[derive(Debug, Clone)]
pub enum JobKind {
    Transfer {
        pairs: Vec<(PathBuf, PathBuf)>,
        is_move: bool,
    },
    Trash {
        files: Vec<PathBuf>,
    },
    Delete {
        files: Vec<PathBuf>,
    },
    /// (file, its new name); one entry for a rename, many for a batch.
    Rename {
        renames: Vec<(PathBuf, String)>,
    },
    CreateFolder {
        parent: PathBuf,
        name: String,
    },
    /// An empty document, or a copy of `template` under a name of its own.
    CreateFile {
        parent: PathBuf,
        name: String,
        template: Option<PathBuf>,
    },
    /// Trashed items put back: (item in a trash's files folder, original location).
    Restore {
        pairs: Vec<(PathBuf, PathBuf)>,
    },
    Extract {
        archives: Vec<PathBuf>,
        dest: PathBuf,
    },
    /// A folder called `name` in `parent`, with `files` moved into it.
    NewFolderWith {
        parent: PathBuf,
        name: String,
        files: Vec<PathBuf>,
    },
    /// Undo of `NewFolderWith`: (item in `folder`, the folder it goes back to) for each
    /// item, then `folder` removed, unless something else has been put in it since.
    Unfold {
        folder: PathBuf,
        pairs: Vec<(PathBuf, PathBuf)>,
    },
    /// Permissions set on `folder` and everything in it: each `(value, mask)` says which
    /// mode bits to set, and to what, for the files and for the folders.
    SetPermissions {
        folder: PathBuf,
        files: (u32, u32),
        folders: (u32, u32),
    },
    /// Symbolic links to `files`, created in `dest`.
    Link {
        files: Vec<PathBuf>,
        dest: PathBuf,
    },
    /// A picture held by the clipboard, a screenshot say, written into
    /// `parent` as a file of its type, named by `extension`.
    SaveImage {
        parent: PathBuf,
        image: Arc<[u8]>,
        extension: String,
    },
    /// `files` packed into `dest/file_name`, encrypted when `password` is set.
    Compress {
        files: Vec<PathBuf>,
        dest: PathBuf,
        file_name: String,
        password: Option<Secret>,
    },
}

/// "Moving … to “`to`”", for moves whose files all go to one folder.
fn moving(files: &[PathBuf], to: &str) -> String {
    match files {
        [file] => tr!("moving-name-to-folder", name = name(file), folder = to),
        _ => tr!(
            "moving-count-file-to-folder",
            count = files.len(),
            folder = to
        ),
    }
}

/// One item told by its name in `one`, or several by their count in `many`.
fn named_or_counted(
    files: &[PathBuf],
    one: impl FnOnce(String) -> String,
    many: impl FnOnce(usize) -> String,
) -> String {
    match files {
        [file] => one(name(file)),
        _ => many(files.len()),
    }
}

impl JobKind {
    pub fn description(&self) -> String {
        match self {
            Self::Transfer { pairs, is_move } => {
                let (first, to) = pairs
                    .first()
                    .map(|(src, dest)| (name(src), name(dest)))
                    .unwrap_or_default();
                match (pairs.len(), is_move) {
                    (1, false) => tr!("copying-name-to-folder", name = first, folder = to),
                    (1, true) => tr!("moving-name-to-folder", name = first, folder = to),
                    (count, false) => {
                        tr!("copying-count-file-to-folder", count = count, folder = to)
                    }
                    (count, true) => tr!("moving-count-file-to-folder", count = count, folder = to),
                }
            }
            Self::Trash { files } => named_or_counted(
                files,
                |name| tr!("moving-name-to-trash", name = name),
                |count| tr!("moving-count-file-to-trash", count = count),
            ),
            Self::Delete { files } => named_or_counted(
                files,
                |name| tr!("deleting-name", name = name),
                |count| tr!("deleting-count-file", count = count),
            ),
            Self::Rename { renames } => match renames.as_slice() {
                [(file, new_name)] => {
                    tr!(
                        "renaming-name-to-new-name",
                        name = name(file),
                        new_name = new_name
                    )
                }
                many => tr!("renaming-count-file", count = many.len()),
            },
            Self::CreateFolder { name, .. } => tr!("creating-folder-name", name = name),
            Self::CreateFile { name, .. } => tr!("creating-name", name = name),
            Self::SaveImage { .. } => tr!("saving-pasted-image"),
            Self::Restore { pairs } => {
                let originals: Vec<PathBuf> = pairs.iter().map(|(_, to)| to.clone()).collect();
                named_or_counted(
                    &originals,
                    |name| tr!("restoring-name", name = name),
                    |count| tr!("restoring-count-file", count = count),
                )
            }
            Self::Extract { archives, .. } => named_or_counted(
                archives,
                |name| tr!("extracting-name", name = name),
                |count| tr!("extracting-count-archive", count = count),
            ),
            Self::Compress { file_name, .. } => {
                tr!("compressing-to-name", name = file_name)
            }
            Self::NewFolderWith { name, files, .. } => moving(files, name),
            Self::SetPermissions { folder, .. } => {
                tr!("changing-permissions-in-folder", folder = name(folder))
            }
            Self::Unfold { pairs, .. } => {
                let items: Vec<PathBuf> = pairs.iter().map(|(item, _)| item.clone()).collect();
                let to = pairs.first().map(|(_, to)| name(to)).unwrap_or_default();
                moving(&items, &to)
            }
            Self::Link { files, .. } => named_or_counted(
                files,
                |name| tr!("creating-link-to-name", name = name),
                |count| tr!("creating-count-link", count = count),
            ),
        }
    }

    /// The folder the files a copy, a move, an extraction or a compression makes land in.
    pub fn destination(&self) -> Option<&Path> {
        match self {
            Self::Transfer { pairs, .. } => pairs.first().map(|(_, dest)| dest.as_path()),
            Self::Extract { dest, .. } | Self::Compress { dest, .. } => Some(dest),
            _ => None,
        }
    }

    /// Every source and destination path this job reads from or writes to.
    pub fn affected_paths(&self) -> Vec<PathBuf> {
        match self {
            Self::Transfer { pairs, .. } | Self::Restore { pairs } => pairs
                .iter()
                .flat_map(|(src, dest)| [src.clone(), dest.clone()])
                .collect(),
            Self::Trash { files } | Self::Delete { files } => files.clone(),
            Self::Rename { renames } => renames.iter().map(|(file, _)| file.clone()).collect(),
            Self::CreateFolder { parent, .. } | Self::SaveImage { parent, .. } => {
                vec![parent.clone()]
            }
            Self::CreateFile {
                parent, template, ..
            } => template
                .iter()
                .cloned()
                .chain(std::iter::once(parent.clone()))
                .collect(),
            Self::Extract { archives, dest } => archives
                .iter()
                .cloned()
                .chain(std::iter::once(dest.clone()))
                .collect(),
            Self::NewFolderWith { parent, files, .. } => files
                .iter()
                .cloned()
                .chain(std::iter::once(parent.clone()))
                .collect(),
            Self::Unfold { folder, pairs } => std::iter::once(folder.clone())
                .chain(
                    pairs
                        .iter()
                        .flat_map(|(item, to)| [item.clone(), to.clone()]),
                )
                .collect(),
            Self::SetPermissions { folder, .. } => vec![folder.clone()],
            Self::Link { files, dest } | Self::Compress { files, dest, .. } => files
                .iter()
                .cloned()
                .chain(std::iter::once(dest.clone()))
                .collect(),
        }
    }

    /// Whether any path touched by this job sits under any path in `mounts`.
    pub fn touches_any_mount(&self, mounts: &[PathBuf]) -> bool {
        if mounts.is_empty() {
            return false;
        }
        self.affected_paths()
            .iter()
            .any(|path| mounts.iter().any(|mount| path.starts_with(mount)))
    }

    /// Whether this operation can be paused and resumed mid-run.
    pub fn is_pausable(&self) -> bool {
        matches!(self, Self::Transfer { .. })
    }

    /// What the job did, said once it is done.
    pub fn done_message(&self) -> String {
        match self {
            Self::Transfer { pairs, is_move } => {
                let sources: Vec<PathBuf> = pairs.iter().map(|(src, _)| src.clone()).collect();
                if *is_move {
                    named_or_counted(
                        &sources,
                        |name| tr!("moved-name", name = name),
                        |count| tr!("moved-count-file", count = count),
                    )
                } else {
                    named_or_counted(
                        &sources,
                        |name| tr!("copied-name", name = name),
                        |count| tr!("copied-count-file", count = count),
                    )
                }
            }
            Self::Trash { files } => named_or_counted(
                files,
                |name| tr!("moved-name-to-trash", name = name),
                |count| tr!("moved-count-file-to-trash", count = count),
            ),
            Self::Delete { files } => named_or_counted(
                files,
                |name| tr!("deleted-name", name = name),
                |count| tr!("deleted-count-file", count = count),
            ),
            Self::Rename { renames } => match renames.as_slice() {
                [(_, new_name)] => tr!("renamed-to-name", name = new_name),
                many => tr!("renamed-count-file", count = many.len()),
            },
            Self::CreateFolder { name, .. } | Self::NewFolderWith { name, .. } => {
                tr!("created-folder-name", name = name)
            }
            Self::CreateFile { name, .. } => tr!("created-name", name = name),
            Self::SetPermissions { folder, .. } => {
                tr!("changed-permissions-in-folder", folder = name(folder))
            }
            Self::Unfold { pairs, .. } => {
                tr!("moved-count-file", count = pairs.len())
            }
            Self::SaveImage { .. } => tr!("saved-pasted-image"),
            Self::Restore { pairs } => {
                let originals: Vec<PathBuf> = pairs.iter().map(|(_, to)| to.clone()).collect();
                named_or_counted(
                    &originals,
                    |name| tr!("restored-name", name = name),
                    |count| tr!("restored-count-file", count = count),
                )
            }
            Self::Extract { archives, .. } => named_or_counted(
                archives,
                |name| tr!("extracted-name", name = name),
                |count| tr!("extracted-count-archive", count = count),
            ),
            Self::Compress { file_name, .. } => tr!("created-name", name = file_name),
            Self::Link { files, .. } => named_or_counted(
                files,
                |name| tr!("created-link-to-name", name = name),
                |count| tr!("created-count-link", count = count),
            ),
        }
    }
}

/// Maximum target paths reported per transfer over D-Bus.
pub const MAX_REPORTED_TARGETS: usize = 16;

/// Collapses `paths` into at most [`MAX_REPORTED_TARGETS`] unique paths while
/// keeping every affected mount prefix intact.
pub fn summarize_targets(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut unique = dedup_paths(paths.iter().cloned());
    while unique.len() > MAX_REPORTED_TARGETS {
        let mut changed = false;
        let lifted: Vec<PathBuf> = unique
            .iter()
            .map(|path| match path.parent() {
                Some(parent) if !parent.as_os_str().is_empty() && parent != Path::new("/") => {
                    changed = true;
                    parent.to_path_buf()
                }
                _ => path.clone(),
            })
            .collect();
        if !changed {
            unique.truncate(MAX_REPORTED_TARGETS);
            break;
        }
        unique = dedup_paths(lifted);
    }
    unique
}

fn dedup_paths(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut unique = Vec::new();
    for path in paths {
        if !unique.iter().any(|kept| kept == &path) {
            unique.push(path);
        }
    }
    unique
}

/// How long is left, rounded up to the unit it is said in.
pub fn time_left(secs: u64) -> String {
    match secs {
        0..60 => tr!("count-second", count = secs),
        60..3600 => tr!("count-minute", count = secs.div_ceil(60)),
        _ => tr!("count-hour", count = secs.div_ceil(3600)),
    }
}

/// A file named by its last component, or by its whole path where it has none.
pub fn name(file: &Path) -> String {
    file.file_name().map_or_else(
        || file.to_string_lossy().into_owned(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// How a name collision is settled. `Skip` and `Replace` may be kept for the rest of the
/// job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    Skip,
    Replace,
    Rename(String),
    Cancel,
}

/// What a job got through, however it ended: what it did before a failure or a stop is
/// done as well.
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    pub created: Vec<PathBuf>,
    /// Existing top-level items replaced or merged into by a copy: shown as landed,
    /// never deleted by undo.
    pub replaced: Vec<PathBuf>,
    /// (where it was, where it is now), for each top-level item moved or restored.
    pub moved: Vec<(PathBuf, PathBuf)>,
    /// (where it was, where it went in a trash).
    pub trashed: Vec<(PathBuf, PathBuf)>,
    /// What a trash job deleted instead, where the trash could not take it; not undone,
    /// only told.
    pub deleted: Vec<PathBuf>,
    /// (renamed file, previous name), one for each file the job got through.
    pub renamed: Vec<(PathBuf, String)>,
}

impl Outcome {
    /// The top-level items the job left where it was aimed: what a paste puts in a folder,
    /// and what a rename leaves under its new name.
    pub fn landed(&self) -> Vec<PathBuf> {
        self.created
            .iter()
            .cloned()
            .chain(self.replaced.iter().cloned())
            .chain(self.moved.iter().map(|(_, dest)| dest.clone()))
            .chain(self.renamed.iter().map(|(file, _)| file.clone()))
            .collect()
    }

    /// (where it was, where it is) for everything moved or renamed.
    pub fn relocated(&self) -> Vec<(PathBuf, PathBuf)> {
        let renamed = self
            .renamed
            .iter()
            .filter_map(|(file, old)| Some((file.parent()?.join(old), file.clone())));
        self.moved.iter().cloned().chain(renamed).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Running,
    /// A question is on screen.
    Waiting,
    Paused,
    Done,
    Cancelled,
    Failed,
}

/// A job as the window shows it.
#[derive(Debug, Clone)]
pub struct JobSnapshot {
    pub id: JobId,
    pub description: String,
    /// How far it is, in words: "3 MB of 10 MB, 5 seconds left (1 MB/s)".
    pub detail: String,
    pub fraction: f64,
    pub status: JobStatus,
    pub pausable: bool,
}

impl JobSnapshot {
    pub fn is_finished(&self) -> bool {
        matches!(
            self.status,
            JobStatus::Done | JobStatus::Cancelled | JobStatus::Failed
        )
    }
}

#[cfg(test)]
mod tests {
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
}
