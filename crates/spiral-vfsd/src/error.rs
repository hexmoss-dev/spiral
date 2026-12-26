use std::io;
use std::path::PathBuf;

use spiral_vfs_common::{IpcError, PathError, StateError, UriError};
use thiserror::Error;
use zbus::names::ErrorName;
use zbus::{DBusError, fdo};

pub const DEVICE_BUSY_ERROR_NAME: &str = "org.hexmoss.Spiral.Vfs1.Error.DeviceBusy";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorKind {
    InvalidArgs,
    AccessDenied,
    LimitsExceeded,
    DeviceBusy,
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
            ErrorKind::LimitsExceeded => Self::LimitsExceeded(err.message),
            ErrorKind::DeviceBusy | ErrorKind::Failed => Self::Failed(err.message),
        }
    }
}

#[derive(Debug, Error)]
pub enum VfsdDbusError {
    #[error("{0}")]
    DeviceBusy(String),
    #[error(transparent)]
    Fdo(#[from] fdo::Error),
}

impl DBusError for VfsdDbusError {
    fn create_reply(&self, msg: &zbus::message::Header<'_>) -> zbus::Result<zbus::Message> {
        match self {
            Self::DeviceBusy(detail) => {
                zbus::Message::error(msg, DEVICE_BUSY_ERROR_NAME)?.build(&(detail.as_str(),))
            }
            Self::Fdo(err) => err.create_reply(msg),
        }
    }

    fn name(&self) -> ErrorName<'_> {
        match self {
            Self::DeviceBusy(_) => ErrorName::from_static_str_unchecked(DEVICE_BUSY_ERROR_NAME),
            Self::Fdo(err) => err.name(),
        }
    }

    fn description(&self) -> Option<&str> {
        match self {
            Self::DeviceBusy(detail) => Some(detail.as_str()),
            Self::Fdo(err) => err.description(),
        }
    }
}

impl From<SharedError> for VfsdDbusError {
    fn from(err: SharedError) -> Self {
        match err.kind {
            ErrorKind::DeviceBusy => Self::DeviceBusy(err.message),
            ErrorKind::InvalidArgs
            | ErrorKind::AccessDenied
            | ErrorKind::LimitsExceeded
            | ErrorKind::Failed => Self::Fdo(err.into()),
        }
    }
}

impl From<VfsdError> for VfsdDbusError {
    fn from(err: VfsdError) -> Self {
        err.to_shared().into()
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
    #[error("mount is busy at {path}: {message}")]
    DeviceBusy { path: PathBuf, message: String },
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
    #[error("too many concurrent {0} requests")]
    TooManyRequests(&'static str),
}

impl VfsdError {
    pub fn to_shared(&self) -> SharedError {
        let kind = match self {
            Self::Uri(_)
            | Self::HostOnlyMount { .. }
            | Self::ExportsUnsupported { .. }
            | Self::UnknownMount(_)
            | Self::InvalidHostKey(_) => ErrorKind::InvalidArgs,
            Self::TooManyRequests(_) => ErrorKind::LimitsExceeded,
            Self::DeviceBusy { .. } => ErrorKind::DeviceBusy,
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
