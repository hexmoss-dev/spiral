use std::io;

use thiserror::Error;

pub type VfsResult<T> = Result<T, VfsError>;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum VfsError {
    #[error("entry not found")]
    NotFound,
    #[error("permission denied")]
    PermissionDenied,
    #[error("entry already exists")]
    AlreadyExists,
    #[error("not a directory")]
    NotDirectory,
    #[error("is a directory")]
    IsDirectory,
    #[error("directory not empty")]
    DirectoryNotEmpty,
    #[error("no space left")]
    NoSpace,
    #[error("read-only filesystem")]
    ReadOnly,
    #[error("operation not supported")]
    Unsupported,
    #[error("operation timed out")]
    TimedOut,
    #[error("operation canceled")]
    Canceled,
    #[error("device disconnected")]
    NoDevice,
    #[error("stale remote handle")]
    Stale,
    #[error("invalid argument: {0}")]
    InvalidInput(String),
    #[error("I/O error: {0}")]
    Io(String),
}

impl VfsError {
    pub const fn to_errno(&self) -> libc::c_int {
        match self {
            Self::NotFound => libc::ENOENT,
            Self::PermissionDenied => libc::EACCES,
            Self::AlreadyExists => libc::EEXIST,
            Self::NotDirectory => libc::ENOTDIR,
            Self::IsDirectory => libc::EISDIR,
            Self::DirectoryNotEmpty => libc::ENOTEMPTY,
            Self::NoSpace => libc::ENOSPC,
            Self::ReadOnly => libc::EROFS,
            Self::Unsupported => libc::EOPNOTSUPP,
            Self::TimedOut => libc::ETIMEDOUT,
            Self::Canceled => libc::ECANCELED,
            Self::NoDevice => libc::ENODEV,
            Self::Stale => libc::ESTALE,
            Self::InvalidInput(_) => libc::EINVAL,
            Self::Io(_) => libc::EIO,
        }
    }

    pub const fn error_code(&self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::PermissionDenied => "permission_denied",
            Self::AlreadyExists => "already_exists",
            Self::NotDirectory => "not_directory",
            Self::IsDirectory => "is_directory",
            Self::DirectoryNotEmpty => "directory_not_empty",
            Self::NoSpace => "no_space",
            Self::ReadOnly => "read_only",
            Self::Unsupported => "unsupported",
            Self::TimedOut => "timed_out",
            Self::Canceled => "canceled",
            Self::NoDevice => "no_device",
            Self::Stale => "stale",
            Self::InvalidInput(_) => "invalid_input",
            Self::Io(_) => "io",
        }
    }

    pub fn from_io(err: &io::Error) -> Self {
        match err.raw_os_error() {
            Some(libc::ENOENT) => Self::NotFound,
            Some(libc::EACCES | libc::EPERM) => Self::PermissionDenied,
            Some(libc::EEXIST) => Self::AlreadyExists,
            Some(libc::ENOTDIR) => Self::NotDirectory,
            Some(libc::EISDIR) => Self::IsDirectory,
            Some(libc::ENOTEMPTY) => Self::DirectoryNotEmpty,
            Some(libc::ENOSPC | libc::EDQUOT) => Self::NoSpace,
            Some(libc::EROFS) => Self::ReadOnly,
            Some(libc::EOPNOTSUPP | libc::ENOSYS) => Self::Unsupported,
            Some(libc::ETIMEDOUT) => Self::TimedOut,
            Some(libc::ECANCELED | libc::EINTR) => Self::Canceled,
            Some(libc::ENODEV) => Self::NoDevice,
            Some(libc::ESTALE) => Self::Stale,
            Some(libc::EINVAL) => Self::InvalidInput(err.to_string()),
            _ => Self::Io(err.to_string()),
        }
    }
}

impl From<VfsError> for rfuse3::Errno {
    fn from(err: VfsError) -> Self {
        err.to_errno().into()
    }
}
