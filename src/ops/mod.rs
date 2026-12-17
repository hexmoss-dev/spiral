//! Background file operations: copy, move, trash, delete, rename, archives, name
//! collisions, progress and undo.

pub mod archive;
pub mod job;
pub mod manager;
pub mod question;
pub(crate) mod sync_pace;
pub mod walk;

pub use job::{JobId, JobKind, JobSnapshot, JobStatus, Outcome, Resolution};
pub use manager::{Ended, JobManager};
pub use question::{Asked, ErrorChoice, Question, Verb};
pub use walk::JobEvent;
