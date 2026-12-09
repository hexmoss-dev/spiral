use std::io::ErrorKind;

use nfs_rs::{Nfs4ErrorCode, NfsError};
use spiral_vfs_fuse::BackendCapabilities;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NfsDialect {
    V4_2,
    V4_1,
    V3,
}

impl NfsDialect {
    pub const fn query_value(self) -> Option<&'static str> {
        match self {
            Self::V4_2 => Some("4.2"),
            Self::V4_1 => Some("4.1"),
            Self::V3 => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::V4_2 => "NFSv4.2",
            Self::V4_1 => "NFSv4.1",
            Self::V3 => "NFSv3",
        }
    }
}

pub const fn capabilities_for_dialect(
    dialect: NfsDialect,
    copy_range_enabled: bool,
) -> BackendCapabilities {
    BackendCapabilities {
        can_copy_range: matches!(dialect, NfsDialect::V4_2) && copy_range_enabled,
        has_random_write: true,
        has_xattrs: false,
        is_read_only: false,
    }
}

pub fn next_dialect(attempted: NfsDialect, err: &NfsError) -> Option<NfsDialect> {
    if attempted == NfsDialect::V3 {
        return None;
    }
    match unwrap_outcome(err) {
        NfsError::Nfs4(
            Nfs4ErrorCode::NFS4ERR_MINOR_VERS_MISMATCH | Nfs4ErrorCode::NFS4ERR_NOTSUPP,
        ) => match attempted {
            NfsDialect::V4_2 => Some(NfsDialect::V4_1),
            NfsDialect::V4_1 => Some(NfsDialect::V3),
            NfsDialect::V3 => None,
        },
        NfsError::Unsupported(_) => Some(NfsDialect::V3),
        NfsError::Io(io_err)
            if matches!(
                io_err.kind(),
                ErrorKind::ConnectionRefused
                    | ErrorKind::ConnectionReset
                    | ErrorKind::UnexpectedEof
            ) =>
        {
            Some(NfsDialect::V3)
        }
        _ => None,
    }
}

pub fn unwrap_outcome(mut err: &NfsError) -> &NfsError {
    while let NfsError::OperationOutcome(details) = err {
        err = &details.source;
    }
    err
}
