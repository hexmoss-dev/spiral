use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::StatusCode;
use spiral_vfs_fuse::VfsError;

pub fn map_sftp_status(code: StatusCode, message: &str) -> VfsError {
    let detail = if message.is_empty() {
        code.to_string()
    } else {
        message.to_owned()
    };
    match code {
        StatusCode::Ok => VfsError::Io("unexpected ok status response".into()),
        StatusCode::Eof => VfsError::Io("unexpected end of file".into()),
        StatusCode::NoSuchFile => VfsError::NotFound,
        StatusCode::PermissionDenied => VfsError::PermissionDenied,
        StatusCode::OpUnsupported => VfsError::Unsupported,
        StatusCode::BadMessage => VfsError::InvalidInput(detail),
        StatusCode::NoConnection | StatusCode::ConnectionLost => VfsError::Io(detail),
        StatusCode::Failure => map_failure_detail(&detail),
    }
}

fn map_failure_detail(detail: &str) -> VfsError {
    let lower = detail.to_ascii_lowercase();
    if lower.contains("already exists") || lower.contains("file exists") {
        VfsError::AlreadyExists
    } else if lower.contains("not a directory") {
        VfsError::NotDirectory
    } else if lower.contains("is a directory") {
        VfsError::IsDirectory
    } else if lower.contains("not empty") {
        VfsError::DirectoryNotEmpty
    } else if lower.contains("no space") || lower.contains("disk quota") {
        VfsError::NoSpace
    } else if lower.contains("read-only") {
        VfsError::ReadOnly
    } else {
        VfsError::Io(detail.to_owned())
    }
}

pub fn map_sftp_error(err: &SftpError) -> VfsError {
    match err {
        SftpError::Status(status) => map_sftp_status(status.status_code, &status.error_message),
        SftpError::Timeout => VfsError::TimedOut,
        SftpError::IO(detail)
        | SftpError::Limited(detail)
        | SftpError::UnexpectedBehavior(detail) => VfsError::Io(detail.clone()),
        SftpError::UnexpectedPacket => VfsError::Io("unexpected SFTP response packet".into()),
    }
}

pub fn is_eof_error(err: &SftpError) -> bool {
    matches!(err, SftpError::Status(status) if status.status_code == StatusCode::Eof)
}

pub fn is_transport_sftp_error(err: &SftpError) -> bool {
    match err {
        SftpError::IO(_) | SftpError::Timeout => true,
        SftpError::Status(status) => matches!(
            status.status_code,
            StatusCode::NoConnection | StatusCode::ConnectionLost
        ),
        // `RawSftpSession` reports dropped read/write tasks as `UnexpectedBehavior`.
        SftpError::UnexpectedBehavior(detail) => {
            detail.contains("session closed")
                || detail.contains("sender dropped")
                || detail.contains("SendError")
        }
        SftpError::Limited(_) | SftpError::UnexpectedPacket => false,
    }
}

pub fn map_ssh_error(err: &russh::Error) -> VfsError {
    match err {
        russh::Error::ConnectionTimeout
        | russh::Error::KeepaliveTimeout
        | russh::Error::InactivityTimeout
        | russh::Error::Elapsed(_) => VfsError::TimedOut,
        russh::Error::NotAuthenticated
        | russh::Error::NoAuthMethod
        | russh::Error::UnsupportedAuthMethod
        | russh::Error::KeyChanged { .. }
        | russh::Error::UnknownKey
        | russh::Error::WrongServerSig
        | russh::Error::RequestDenied => VfsError::PermissionDenied,
        russh::Error::IO(io_err) => VfsError::from_io(io_err),
        other => VfsError::Io(other.to_string()),
    }
}

pub fn is_retryable_reconnect_error(err: &VfsError) -> bool {
    matches!(err, VfsError::Io(_) | VfsError::TimedOut)
}
