use std::io::ErrorKind;

use nfs_rs::{Nfs4ErrorCode, NfsError};
use nfs3_client::nfs3_types::mount::mountstat3;
use nfs3_client::nfs3_types::nfs3::nfsstat3;
use nfs3_client::nfs3_types::rpc::auth_stat;
use nfs3_client::{ConnectError, MountError, PortmapError, RpcError};
use spiral_vfs_fuse::VfsError;

use crate::dialect::unwrap_outcome;

// nfs-rs discards RPC MSG_DENIED reject_stat/auth_stat into this message string.
const NFS_RS_RPC_DENIED_MSG: &str = "could not parse response due to bad status";

pub fn format_insecure_port_error(host: &str, export_path: &str, detail: &str) -> String {
    format!(
        "NFS server {host} rejected access to {export_path} ({detail}) from an unprivileged source \
         port (1024 or higher). On Linux servers, add the `insecure` option in `/etc/exports` or \
         configure a system mount in `/etc/fstab`."
    )
}

pub fn map_mount_stat(stat: mountstat3) -> VfsError {
    match stat {
        mountstat3::MNT3_OK => VfsError::Io("unexpected MNT3_OK error status".to_owned()),
        mountstat3::MNT3ERR_PERM | mountstat3::MNT3ERR_ACCES => VfsError::PermissionDenied,
        mountstat3::MNT3ERR_NOENT => VfsError::NotFound,
        mountstat3::MNT3ERR_NOTDIR => VfsError::NotDirectory,
        mountstat3::MNT3ERR_INVAL => VfsError::InvalidInput("invalid NFS mount request".to_owned()),
        mountstat3::MNT3ERR_NOTSUPP => VfsError::Unsupported,
        mountstat3::MNT3ERR_NAMETOOLONG => {
            VfsError::Io("NFS mount path exceeds server limit (MNT3ERR_NAMETOOLONG)".to_owned())
        }
        mountstat3::MNT3ERR_IO | mountstat3::MNT3ERR_SERVERFAULT => {
            VfsError::Io(format!("NFS mount error: {stat}"))
        }
    }
}

pub fn map_nfs_stat(stat: nfsstat3) -> VfsError {
    match stat {
        nfsstat3::NFS3_OK => VfsError::Io("unexpected NFS3_OK error status".to_owned()),
        nfsstat3::NFS3ERR_PERM | nfsstat3::NFS3ERR_ACCES => VfsError::PermissionDenied,
        nfsstat3::NFS3ERR_NOENT => VfsError::NotFound,
        nfsstat3::NFS3ERR_EXIST => VfsError::AlreadyExists,
        nfsstat3::NFS3ERR_NOTDIR => VfsError::NotDirectory,
        nfsstat3::NFS3ERR_ISDIR => VfsError::IsDirectory,
        nfsstat3::NFS3ERR_NOTEMPTY => VfsError::DirectoryNotEmpty,
        nfsstat3::NFS3ERR_NOSPC | nfsstat3::NFS3ERR_DQUOT => VfsError::NoSpace,
        nfsstat3::NFS3ERR_ROFS => VfsError::ReadOnly,
        nfsstat3::NFS3ERR_NOTSUPP | nfsstat3::NFS3ERR_REMOTE | nfsstat3::NFS3ERR_BADTYPE => {
            VfsError::Unsupported
        }
        nfsstat3::NFS3ERR_STALE | nfsstat3::NFS3ERR_BADHANDLE => VfsError::Stale,
        nfsstat3::NFS3ERR_NODEV | nfsstat3::NFS3ERR_NXIO => VfsError::NoDevice,
        nfsstat3::NFS3ERR_JUKEBOX => VfsError::TimedOut,
        nfsstat3::NFS3ERR_INVAL
        | nfsstat3::NFS3ERR_BAD_COOKIE
        | nfsstat3::NFS3ERR_TOOSMALL
        | nfsstat3::NFS3ERR_FBIG
        | nfsstat3::NFS3ERR_XDEV => VfsError::InvalidInput(format!("NFS request rejected: {stat}")),
        nfsstat3::NFS3ERR_IO
        | nfsstat3::NFS3ERR_MLINK
        | nfsstat3::NFS3ERR_NAMETOOLONG
        | nfsstat3::NFS3ERR_NOT_SYNC
        | nfsstat3::NFS3ERR_SERVERFAULT => VfsError::Io(format!("NFS server error: {stat}")),
    }
}

pub fn map_nfs4_code(code: Nfs4ErrorCode) -> VfsError {
    match code {
        Nfs4ErrorCode::NFS4_OK => VfsError::Io("unexpected NFS4_OK error status".to_owned()),
        Nfs4ErrorCode::NFS4ERR_PERM
        | Nfs4ErrorCode::NFS4ERR_ACCESS
        | Nfs4ErrorCode::NFS4ERR_DENIED
        | Nfs4ErrorCode::NFS4ERR_LOCKED
        | Nfs4ErrorCode::NFS4ERR_SHARE_DENIED
        | Nfs4ErrorCode::NFS4ERR_WRONGSEC
        | Nfs4ErrorCode::NFS4ERR_OPENMODE
        | Nfs4ErrorCode::NFS4ERR_WRONG_CRED
        | Nfs4ErrorCode::NFS4ERR_PARTNER_NO_AUTH => VfsError::PermissionDenied,
        Nfs4ErrorCode::NFS4ERR_NOENT | Nfs4ErrorCode::NFS4ERR_NOXATTR => VfsError::NotFound,
        Nfs4ErrorCode::NFS4ERR_EXIST => VfsError::AlreadyExists,
        Nfs4ErrorCode::NFS4ERR_NOTDIR | Nfs4ErrorCode::NFS4ERR_SYMLINK => VfsError::NotDirectory,
        Nfs4ErrorCode::NFS4ERR_ISDIR => VfsError::IsDirectory,
        Nfs4ErrorCode::NFS4ERR_NOTEMPTY => VfsError::DirectoryNotEmpty,
        Nfs4ErrorCode::NFS4ERR_NOSPC | Nfs4ErrorCode::NFS4ERR_DQUOT => VfsError::NoSpace,
        Nfs4ErrorCode::NFS4ERR_ROFS => VfsError::ReadOnly,
        Nfs4ErrorCode::NFS4ERR_NOTSUPP
        | Nfs4ErrorCode::NFS4ERR_BADTYPE
        | Nfs4ErrorCode::NFS4ERR_MINOR_VERS_MISMATCH
        | Nfs4ErrorCode::NFS4ERR_LOCK_RANGE
        | Nfs4ErrorCode::NFS4ERR_ATTRNOTSUPP
        | Nfs4ErrorCode::NFS4ERR_LOCK_NOTSUPP
        | Nfs4ErrorCode::NFS4ERR_OP_ILLEGAL
        | Nfs4ErrorCode::NFS4ERR_UNKNOWN_LAYOUTTYPE
        | Nfs4ErrorCode::NFS4ERR_HASH_ALG_UNSUPP
        | Nfs4ErrorCode::NFS4ERR_ENCR_ALG_UNSUPP
        | Nfs4ErrorCode::NFS4ERR_PARTNER_NOTSUPP
        | Nfs4ErrorCode::NFS4ERR_UNION_NOTSUPP
        | Nfs4ErrorCode::NFS4ERR_OFFLOAD_DENIED
        | Nfs4ErrorCode::NFS4ERR_WRONG_LFS
        | Nfs4ErrorCode::NFS4ERR_OFFLOAD_NO_REQS => VfsError::Unsupported,
        Nfs4ErrorCode::NFS4ERR_STALE
        | Nfs4ErrorCode::NFS4ERR_BADHANDLE
        | Nfs4ErrorCode::NFS4ERR_EXPIRED
        | Nfs4ErrorCode::NFS4ERR_FHEXPIRED
        | Nfs4ErrorCode::NFS4ERR_STALE_CLIENTID
        | Nfs4ErrorCode::NFS4ERR_STALE_STATEID
        | Nfs4ErrorCode::NFS4ERR_OLD_STATEID
        | Nfs4ErrorCode::NFS4ERR_BAD_STATEID
        | Nfs4ErrorCode::NFS4ERR_ADMIN_REVOKED
        | Nfs4ErrorCode::NFS4ERR_BADSESSION
        | Nfs4ErrorCode::NFS4ERR_DEADSESSION
        | Nfs4ErrorCode::NFS4ERR_DELEG_REVOKED => VfsError::Stale,
        Nfs4ErrorCode::NFS4ERR_NXIO => VfsError::NoDevice,
        Nfs4ErrorCode::NFS4ERR_DELAY
        | Nfs4ErrorCode::NFS4ERR_GRACE
        | Nfs4ErrorCode::NFS4ERR_BACK_CHAN_BUSY
        | Nfs4ErrorCode::NFS4ERR_LAYOUTTRYLATER
        | Nfs4ErrorCode::NFS4ERR_CLIENTID_BUSY => VfsError::TimedOut,
        other => map_nfs4_other_code(other),
    }
}

fn map_nfs4_other_code(code: Nfs4ErrorCode) -> VfsError {
    match code {
        Nfs4ErrorCode::NFS4ERR_INVAL
        | Nfs4ErrorCode::NFS4ERR_XDEV
        | Nfs4ErrorCode::NFS4ERR_FBIG
        | Nfs4ErrorCode::NFS4ERR_BAD_COOKIE
        | Nfs4ErrorCode::NFS4ERR_TOOSMALL
        | Nfs4ErrorCode::NFS4ERR_BADOWNER
        | Nfs4ErrorCode::NFS4ERR_BADCHAR
        | Nfs4ErrorCode::NFS4ERR_BADNAME
        | Nfs4ErrorCode::NFS4ERR_BAD_RANGE
        | Nfs4ErrorCode::NFS4ERR_BADIOMODE
        | Nfs4ErrorCode::NFS4ERR_WRONG_TYPE
        | Nfs4ErrorCode::NFS4ERR_BADLABEL
        | Nfs4ErrorCode::NFS4ERR_REQ_TOO_BIG
        | Nfs4ErrorCode::NFS4ERR_XATTR2BIG => {
            VfsError::InvalidInput(format!("NFSv4 request rejected: {code}"))
        }
        _ => VfsError::Io(format!("NFSv4 server error: {code}")),
    }
}

pub fn map_nfs4_error(err: &NfsError) -> VfsError {
    match unwrap_outcome(err) {
        NfsError::ServerBusy(_) => VfsError::TimedOut,
        NfsError::Io(io_err) if io_err.kind() == ErrorKind::TimedOut => VfsError::TimedOut,
        NfsError::Io(io_err) => VfsError::from_io(io_err),
        NfsError::Nfs4(code) => map_nfs4_code(*code),
        NfsError::LockDenied { .. } | NfsError::ModeViolation(_) => VfsError::PermissionDenied,
        NfsError::Unsupported(_) => VfsError::Unsupported,
        NfsError::InvalidInput(msg) => VfsError::InvalidInput(msg.clone()),
        NfsError::RpcGarbageArgs => VfsError::InvalidInput(err.to_string()),
        NfsError::LostOpenState(_) | NfsError::StateRecoveryExhausted(_) => VfsError::Stale,
        NfsError::FileClose(failures) => failures.first().map_or_else(
            || VfsError::Io(err.to_string()),
            |f| map_nfs4_error(&f.error),
        ),
        NfsError::Nfs3(_)
        | NfsError::Mount(_)
        | NfsError::Rpc(_)
        | NfsError::Xdr(_)
        | NfsError::ClosedResource(_)
        | NfsError::ClientClosed(_)
        | NfsError::PositionUncertain(_)
        | NfsError::RdattrError(_)
        | NfsError::OperationOutcome(_) => VfsError::Io(unwrap_outcome(err).to_string()),
    }
}

pub fn map_nfs4_connect_error(err: &NfsError, host: &str, export_path: &str) -> VfsError {
    match unwrap_outcome(err) {
        NfsError::Nfs4(
            code @ (Nfs4ErrorCode::NFS4ERR_ACCESS
            | Nfs4ErrorCode::NFS4ERR_PERM
            | Nfs4ErrorCode::NFS4ERR_WRONGSEC),
        ) => VfsError::Io(format_insecure_port_error(
            host,
            export_path,
            &format!("{code:?}"),
        )),
        NfsError::Rpc(msg)
            if msg.contains(NFS_RS_RPC_DENIED_MSG) || msg.contains("AUTH_TOOWEAK") =>
        {
            VfsError::Io(format_insecure_port_error(
                host,
                export_path,
                "RPC request denied / AUTH_TOOWEAK",
            ))
        }
        other => map_nfs4_error(other),
    }
}

pub fn is_nfs4_reconnectable(err: &NfsError) -> bool {
    let inner = unwrap_outcome(err);
    inner.is_connection_lost() || matches!(inner, NfsError::ClientClosed(_))
}

pub fn is_nfs4_copy_op_unsupported(err: &NfsError) -> bool {
    matches!(
        unwrap_outcome(err),
        NfsError::Unsupported(_)
            | NfsError::Nfs4(Nfs4ErrorCode::NFS4ERR_NOTSUPP | Nfs4ErrorCode::NFS4ERR_OP_ILLEGAL)
    )
}

pub fn map_rpc_error(err: &RpcError) -> VfsError {
    match err {
        RpcError::Io(io_err) if io_err.kind() == ErrorKind::TimedOut => VfsError::TimedOut,
        RpcError::Io(io_err) => VfsError::from_io(io_err),
        RpcError::Auth(_) => VfsError::PermissionDenied,
        RpcError::ProgUnavail
        | RpcError::ProgMismatch { .. }
        | RpcError::ProcUnavail
        | RpcError::RpcMismatch { .. } => VfsError::Unsupported,
        RpcError::XdrEncode(_) | RpcError::WrongLength | RpcError::GarbageArgs => {
            VfsError::InvalidInput(err.to_string())
        }
        RpcError::XdrDecode(_)
        | RpcError::ConnectionUnusable
        | RpcError::UnexpectedCall
        | RpcError::UnexpectedXid
        | RpcError::NotFullyParsed { .. }
        | RpcError::SystemErr => VfsError::Io(err.to_string()),
    }
}

pub fn map_portmap_error(err: &PortmapError) -> VfsError {
    match err {
        PortmapError::Rpc(rpc) => map_rpc_error(rpc),
        PortmapError::ProgramUnavailable => VfsError::Unsupported,
        PortmapError::InvalidPortValue(port) => {
            VfsError::Io(format!("portmapper returned invalid port: {port}"))
        }
    }
}

pub fn map_connect_mount_error(err: &MountError, host: &str, export_path: &str) -> VfsError {
    match err {
        // VfsError::PermissionDenied carries no payload, so surface the actionable mount text via Io.
        MountError::Denied(stat @ (mountstat3::MNT3ERR_ACCES | mountstat3::MNT3ERR_PERM)) => {
            VfsError::Io(format_insecure_port_error(
                host,
                export_path,
                &stat.to_string(),
            ))
        }
        MountError::Denied(stat) => map_mount_stat(*stat),
        MountError::Rpc(rpc) => map_connect_rpc_error(rpc, host, export_path),
    }
}

pub fn map_connect_rpc_error(err: &RpcError, host: &str, export_path: &str) -> VfsError {
    if matches!(err, RpcError::Auth(auth_stat::AUTH_TOOWEAK)) {
        return VfsError::Io(format_insecure_port_error(
            host,
            export_path,
            "AUTH_TOOWEAK",
        ));
    }
    map_rpc_error(err)
}

pub fn map_connect_nfs_stat(stat: nfsstat3, host: &str, export_path: &str) -> VfsError {
    if stat == nfsstat3::NFS3ERR_ACCES {
        return VfsError::Io(format_insecure_port_error(
            host,
            export_path,
            "NFS3ERR_ACCES",
        ));
    }
    map_nfs_stat(stat)
}

pub fn map_connect_error(err: &ConnectError, host: &str, export_path: &str) -> VfsError {
    match err {
        ConnectError::Mount(mount_err) => map_connect_mount_error(mount_err, host, export_path),
        ConnectError::Portmap(portmap_err) => map_portmap_error(portmap_err),
        ConnectError::Io(io_err) if io_err.kind() == ErrorKind::TimedOut => VfsError::TimedOut,
        ConnectError::Io(io_err) => VfsError::from_io(io_err),
    }
}

pub const fn is_retryable_rpc_error(err: &RpcError) -> bool {
    matches!(err, RpcError::Io(_) | RpcError::ConnectionUnusable)
}
