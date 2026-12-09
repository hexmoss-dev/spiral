use std::io::ErrorKind as IoErrorKind;

use smb2::ErrorKind as SmbErrorKind;
use smb2::types::Command;
use smb2::types::status::NtStatus;
use spiral_vfs_fuse::VfsError;

pub const STATUS_INVALID_HANDLE: NtStatus = NtStatus(0xC000_0008);
pub const STATUS_QUOTA_EXCEEDED: NtStatus = NtStatus(0xC000_0044);
pub const STATUS_MEDIA_WRITE_PROTECTED: NtStatus = NtStatus(0xC000_00A2);
pub const STATUS_IO_TIMEOUT: NtStatus = NtStatus(0xC000_00B5);
pub const STATUS_NAME_TOO_LONG: NtStatus = NtStatus(0xC000_0106);
pub const STATUS_FILE_DELETED: NtStatus = NtStatus(0xC000_0123);

#[derive(Debug)]
pub enum DialError {
    Auth(String),
    Transient(VfsError),
    Fatal(VfsError),
}

impl DialError {
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Transient(_))
    }

    pub fn into_vfs(self) -> VfsError {
        match self {
            Self::Auth(_) => VfsError::PermissionDenied,
            Self::Transient(err) | Self::Fatal(err) => err,
        }
    }

    pub fn from_connect_error(err: &smb2::Error) -> Self {
        if is_auth_error(err) {
            Self::Auth(err.to_string())
        } else if is_connection_error(err)
            || matches!(
                err,
                smb2::Error::Timeout | smb2::Error::ConnectFailed { .. }
            )
        {
            Self::Transient(map_smb_error(err))
        } else {
            Self::Fatal(map_smb_error(err))
        }
    }
}

pub fn map_nt_status(status: NtStatus) -> VfsError {
    match status {
        NtStatus::NO_SUCH_FILE
        | NtStatus::OBJECT_NAME_NOT_FOUND
        | NtStatus::OBJECT_PATH_NOT_FOUND
        | NtStatus::BAD_NETWORK_NAME
        | NtStatus::BAD_NETWORK_PATH
        | NtStatus::NOT_FOUND
        | NtStatus::NO_SUCH_DEVICE => VfsError::NotFound,
        NtStatus::ACCESS_DENIED
        | NtStatus::LOGON_FAILURE
        | NtStatus::ACCOUNT_RESTRICTION
        | NtStatus::INVALID_LOGON_HOURS
        | NtStatus::INVALID_WORKSTATION
        | NtStatus::PASSWORD_EXPIRED
        | NtStatus::ACCOUNT_DISABLED
        | NtStatus::ACCOUNT_EXPIRED
        | NtStatus::PASSWORD_MUST_CHANGE
        | NtStatus::ACCOUNT_LOCKED_OUT
        | NtStatus::CANNOT_DELETE => VfsError::PermissionDenied,
        NtStatus::OBJECT_NAME_COLLISION => VfsError::AlreadyExists,
        NtStatus::NOT_A_DIRECTORY => VfsError::NotDirectory,
        NtStatus::FILE_IS_A_DIRECTORY => VfsError::IsDirectory,
        NtStatus::DIRECTORY_NOT_EMPTY => VfsError::DirectoryNotEmpty,
        NtStatus::DISK_FULL | STATUS_QUOTA_EXCEEDED | NtStatus::FILE_SYSTEM_LIMITATION => {
            VfsError::NoSpace
        }
        STATUS_MEDIA_WRITE_PROTECTED => VfsError::ReadOnly,
        NtStatus::NOT_SUPPORTED
        | NtStatus::NOT_IMPLEMENTED
        | NtStatus::INVALID_DEVICE_REQUEST
        | NtStatus::INVALID_INFO_CLASS => VfsError::Unsupported,
        NtStatus::CANCELLED => VfsError::Canceled,
        STATUS_IO_TIMEOUT => VfsError::TimedOut,
        NtStatus::FILE_CLOSED
        | NtStatus::NETWORK_NAME_DELETED
        | NtStatus::USER_SESSION_DELETED
        | NtStatus::NETWORK_SESSION_EXPIRED
        | NtStatus::DELETE_PENDING
        | STATUS_INVALID_HANDLE
        | STATUS_FILE_DELETED => VfsError::Stale,
        NtStatus::OBJECT_NAME_INVALID | NtStatus::INVALID_PARAMETER | STATUS_NAME_TOO_LONG => {
            VfsError::InvalidInput(status.to_string())
        }
        _ => VfsError::Io(status.to_string()),
    }
}

pub fn map_smb_error(err: &smb2::Error) -> VfsError {
    match err {
        smb2::Error::Protocol { status, .. } => map_nt_status(*status),
        smb2::Error::Auth { .. }
        | smb2::Error::GuestSessionRefused { .. }
        | smb2::Error::DfsTargetNotAllowed { .. } => VfsError::PermissionDenied,
        smb2::Error::Timeout
        | smb2::Error::CreditStarvation { .. }
        | smb2::Error::SendTimeout { .. } => VfsError::TimedOut,
        smb2::Error::Cancelled => VfsError::Canceled,
        smb2::Error::HandleInvalidated { .. }
        | smb2::Error::DurableHandleLost { .. }
        | smb2::Error::SessionExpired
        | smb2::Error::FileChanged { .. }
        | smb2::Error::ResumeRefused { .. } => VfsError::Stale,
        smb2::Error::NamedStreamsUnsupported { .. }
        | smb2::Error::StreamDeleteIgnored { .. }
        | smb2::Error::EncryptionUnavailable { .. }
        | smb2::Error::EncryptionRequired
        | smb2::Error::ShareRedirected { .. } => VfsError::Unsupported,
        smb2::Error::DfsTooManyReferrals { .. } => VfsError::NotFound,
        smb2::Error::Io(io_err) if io_err.kind() == IoErrorKind::TimedOut => VfsError::TimedOut,
        smb2::Error::Io(io_err) => VfsError::from_io(io_err),
        _ => VfsError::Io(err.to_string()),
    }
}

pub fn map_negotiate_error(err: &smb2::Error, saw_smb1: bool) -> DialError {
    if saw_smb1 {
        return DialError::Fatal(VfsError::Io(
            "SMB1/NT1 protocol is not supported; enable SMB2 or SMB3 on the server".to_owned(),
        ));
    }
    match err {
        smb2::Error::Protocol {
            status:
                NtStatus::NOT_SUPPORTED | NtStatus::INVALID_PARAMETER | NtStatus::NOT_IMPLEMENTED,
            command: Command::Negotiate,
        } => DialError::Fatal(VfsError::Io(format!(
            "server rejected SMB2/3 negotiation ({err}); SMB1/NT1 is not supported"
        ))),
        smb2::Error::InvalidData { message }
            if message.contains("[FF, 53, 4D, 42]") || message.contains("selected dialect") =>
        {
            DialError::Fatal(VfsError::Io(format!(
                "SMB1/NT1 or unsupported SMB dialect rejected ({message}); enable SMB2 or SMB3 on the server"
            )))
        }
        _ => DialError::from_connect_error(err),
    }
}

pub fn map_dirty_write_error(err: &smb2::Error, handle_stale: bool) -> VfsError {
    if handle_stale || is_stale_handle_error(err) {
        return VfsError::Stale;
    }
    if is_connection_error(err) {
        return VfsError::Io(format!(
            "connection lost while writing open SMB handle: {err}"
        ));
    }
    map_smb_error(err)
}

pub fn is_auth_error(err: &smb2::Error) -> bool {
    matches!(
        err.kind(),
        SmbErrorKind::AuthRequired
            | SmbErrorKind::GuestSessionRefused
            | SmbErrorKind::SigningRequired
    ) || matches!(
        err,
        smb2::Error::Protocol {
            status: NtStatus::ACCESS_DENIED,
            command: Command::SessionSetup | Command::TreeConnect,
        }
    )
}

pub fn is_connection_error(err: &smb2::Error) -> bool {
    matches!(
        err.kind(),
        SmbErrorKind::ConnectionLost | SmbErrorKind::SessionExpired
    ) || matches!(
        err,
        smb2::Error::SendTimeout { .. } | smb2::Error::CreditStarvation { .. }
    )
}

fn is_stale_handle_error(err: &smb2::Error) -> bool {
    matches!(
        err,
        smb2::Error::HandleInvalidated { .. }
            | smb2::Error::DurableHandleLost { .. }
            | smb2::Error::SessionExpired
            | smb2::Error::Protocol {
                status: NtStatus::FILE_CLOSED
                    | NtStatus::NETWORK_NAME_DELETED
                    | NtStatus::USER_SESSION_DELETED
                    | NtStatus::NETWORK_SESSION_EXPIRED
                    | STATUS_INVALID_HANDLE,
                ..
            }
    )
}
