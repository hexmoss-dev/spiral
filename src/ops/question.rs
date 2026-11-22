//! What a running job asks the window and waits on: a name already taken, an error it can
//! retry or pass over, a permanent delete where the trash cannot take a file, a folder
//! put into itself, an archive's password.

use std::path::PathBuf;
use std::sync::mpsc;

use meridian_toolkit::Secret;

use crate::ops::job::{JobId, Resolution};

/// What a job was doing to a file when an error stopped it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Trashing,
    Moving,
    Copying,
    Deleting,
    Renaming,
}

/// What to do about an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorChoice {
    Skip,
    Retry,
    Cancel,
}

/// A question and where its answer goes. A question dropped unanswered, with the window
/// it was for closed, stops the job.
#[derive(Debug)]
pub enum Question {
    /// `destination` is taken while `source` goes there; `merge` when both are folders.
    /// The answer, and whether it goes for the rest of the job.
    Conflict {
        source: PathBuf,
        destination: PathBuf,
        merge: bool,
        reply: mpsc::Sender<(Resolution, bool)>,
    },
    /// `verb` is what was being done to `file`.
    Error {
        verb: Verb,
        file: PathBuf,
        message: String,
        reply: mpsc::Sender<ErrorChoice>,
    },
    /// The trash cannot take `file`; `more` when the answer also covers the items after
    /// it that it cannot take either. Whether to delete it.
    PermanentDelete {
        file: PathBuf,
        more: bool,
        reply: mpsc::Sender<bool>,
    },
    /// A folder was to be copied or moved into itself; told once a job.
    IntoItself {
        is_move: bool,
        reply: mpsc::Sender<()>,
    },
    /// `archive` is encrypted; None gives up.
    Password {
        archive: PathBuf,
        /// The program that is given the password on its command line, where other
        /// programs can read it while it runs; none for one that reads it privately.
        exposed_to: Option<&'static str>,
        reply: mpsc::Sender<Option<Secret>>,
    },
}

/// A question of the job `id`.
#[derive(Debug)]
pub struct Asked {
    pub id: JobId,
    pub question: Question,
}
