use std::io;
use std::path::PathBuf;

use spiral_vfs_common::{IpcError, PathError, StateError, UriError};
use thiserror::Error;
use zbus::fdo;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorKind {
    InvalidArgs,
    AccessDenied,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{message}")]
pub struct SharedError {
    pub kind: ErrorKind,
    pub message: String,
}

impl From<SharedError> for fdo::Error {
    fn from(err: SharedError) -> Self {
        match err.kind {
            ErrorKind::InvalidArgs => Self::InvalidArgs(err.message),
            ErrorKind::AccessDenied => Self::AccessDenied(err.message),
            ErrorKind::Failed => Self::Failed(err.message),
        }
    }
}

#[derive(Debug, Error)]
pub enum VfsdError {
    #[error(transparent)]
    Uri(#[from] UriError),
    #[error(transparent)]
    Path(#[from] PathError),
    #[error(transparent)]
    State(#[from] StateError),
    #[error(transparent)]
    Ipc(#[from] IpcError),
    #[error("host-only {scheme} URI cannot be mounted; call ListExports to browse shares first")]
    HostOnlyMount { scheme: &'static str },
    #[error("export listing is only supported for smb and nfs URIs, got {scheme}")]
    ExportsUnsupported { scheme: &'static str },
    #[error("unknown mount id: {0}")]
    UnknownMount(String),
    #[error("unmount already in progress for mount id: {0}")]
    UnmountInProgress(String),
    #[error("failed to spawn worker {path}: {source}")]
    Spawn { path: PathBuf, source: io::Error },
    #[error("worker timed out during {stage}")]
    Timeout { stage: &'static str },
    #[error("worker returned unexpected IPC message during {stage}")]
    UnexpectedMessage { stage: &'static str },
    #[error("worker failed ({code}): {message}")]
    Worker { code: String, message: String },
    #[error("unmount failed for {path}: {message}")]
    UnmountFailed { path: PathBuf, message: String },
    #[error("filesystem operation failed for {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("control request to {path} failed: {message}")]
    Control { path: PathBuf, message: String },
    #[error("invalid SSH host key data: {0}")]
    InvalidHostKey(&'static str),
    #[error("refusing to overwrite a changed SSH host key")]
    ChangedHostKey,
    #[error("operation canceled before completion")]
    Canceled,
}

impl VfsdError {
    pub fn to_shared(&self) -> SharedError {
        let kind = match self {
            Self::Uri(_)
            | Self::HostOnlyMount { .. }
            | Self::ExportsUnsupported { .. }
            | Self::UnknownMount(_)
            | Self::InvalidHostKey(_) => ErrorKind::InvalidArgs,
            Self::Worker { code, .. } if code == "permission_denied" || code == "auth" => {
                ErrorKind::AccessDenied
            }
            _ => ErrorKind::Failed,
        };
        SharedError {
            kind,
            message: self.to_string(),
        }
    }
}

impl From<VfsdError> for fdo::Error {
    fn from(err: VfsdError) -> Self {
        err.to_shared().into()
    }
}
