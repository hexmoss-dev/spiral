use std::sync::Arc;
use std::time::Duration;

use russh::client::Handle;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::rawsession::Limits;
use russh_sftp::client::{Config as SftpClientConfig, RawSftpSession};
use russh_sftp::extensions::{LimitsExtension, Statvfs};
use russh_sftp::protocol::{FileAttributes, FileType, OpenFlags, Packet, SftpHandle, StatusCode};
use russh_sftp::ser;
use serde::Serialize;
use spiral_vfs_fuse::{
    FsStats, NodeAttr, NodeKind, RemoteId, SetAttr, Timestamp, VfsError, VfsResult,
};
use tracing::debug;

use super::{ActiveSession, COPY_DATA_EXTENSION, MODE_PERM_MASK, SftpExtensions};
use crate::auth::ClientHandler;
use crate::error::{
    is_eof_error, is_transport_sftp_error, map_sftp_error, map_sftp_status, map_ssh_error,
};
use crate::path::normalize_remote_path;

const DEFAULT_MAX_READ_LEN: u32 = 64 * 1024;
const DEFAULT_MAX_WRITE_LEN: u32 = 32 * 1024;
const MAX_CHUNK_CAP: u32 = 256 * 1024;
const MAX_SFTP_PACKET_LEN: u32 = 512 * 1024;
const PACKET_HEADER_HEADROOM: u64 = 1024;
const FILE_TYPE_MASK: u32 = 0o17_0000;
const DEFAULT_BLOCK_SIZE: u32 = 4096;
const DEFAULT_NAME_MAX: u32 = 255;

#[derive(Serialize)]
pub(super) struct CopyDataExtension {
    pub(super) read_from_handle: SftpHandle,
    pub(super) read_from_offset: u64,
    pub(super) read_data_length: u64,
    pub(super) write_to_handle: SftpHandle,
    pub(super) write_to_offset: u64,
}

pub(super) enum InstallOutcome {
    Installed,
    UseExisting(SftpHandle),
    Stale,
}

pub(super) fn install_reopened(
    slot_gen: &mut u64,
    slot_remote: &mut SftpHandle,
    target_gen: u64,
    reopened: &SftpHandle,
) -> InstallOutcome {
    match (*slot_gen).cmp(&target_gen) {
        std::cmp::Ordering::Equal => InstallOutcome::UseExisting(slot_remote.clone()),
        std::cmp::Ordering::Greater => InstallOutcome::Stale,
        std::cmp::Ordering::Less => {
            *slot_gen = target_gen;
            *slot_remote = reopened.clone();
            InstallOutcome::Installed
        }
    }
}

pub(super) async fn finalize_reopened(
    sftp: &RawSftpSession,
    reopened: SftpHandle,
    outcome: InstallOutcome,
) -> VfsResult<SftpHandle> {
    match outcome {
        InstallOutcome::Installed => Ok(reopened),
        InstallOutcome::UseExisting(existing) => {
            close_quietly(sftp, reopened).await;
            Ok(existing)
        }
        InstallOutcome::Stale => {
            close_quietly(sftp, reopened).await;
            Err(VfsError::Stale)
        }
    }
}

pub(super) async fn send_copy_data(
    sftp: &RawSftpSession,
    request: &CopyDataExtension,
    copy_len: u64,
) -> Result<u64, (VfsError, bool)> {
    let payload = ser::to_bytes(request).map_err(|err| (VfsError::Io(err.to_string()), false))?;
    let reply = sftp
        .extended(COPY_DATA_EXTENSION, payload.to_vec())
        .await
        .map_err(|err| (map_sftp_error(&err), is_transport_sftp_error(&err)))?;
    match reply {
        Packet::Status(status) if status.status_code == StatusCode::Ok => Ok(copy_len),
        Packet::Status(status) if status.status_code == StatusCode::Eof => Ok(0),
        Packet::Status(status) => Err((
            map_sftp_status(status.status_code, &status.error_message),
            false,
        )),
        _ => Err((
            VfsError::Io("unexpected reply to SFTP copy-data".into()),
            false,
        )),
    }
}

pub(super) async fn open_sftp_session(
    generation: u64,
    ssh: Handle<ClientHandler>,
    connect_timeout: Duration,
    request_timeout_secs: u64,
) -> VfsResult<ActiveSession> {
    let channel = tokio::time::timeout(connect_timeout, ssh.channel_open_session())
        .await
        .map_err(|_| VfsError::TimedOut)?
        .map_err(|err| map_ssh_error(&err))?;
    tokio::time::timeout(connect_timeout, channel.request_subsystem(true, "sftp"))
        .await
        .map_err(|_| VfsError::TimedOut)?
        .map_err(|err| map_ssh_error(&err))?;
    let client_cfg = SftpClientConfig {
        max_packet_len: MAX_SFTP_PACKET_LEN,
        request_timeout_secs,
        ..SftpClientConfig::default()
    };
    let mut raw = RawSftpSession::new_with_config(channel.into_stream(), client_cfg);
    let version = raw.init().await.map_err(|err| map_sftp_error(&err))?;
    let extensions = SftpExtensions::from_version(&version);
    let limits = if extensions.limits {
        match raw.limits().await {
            Ok(ext) => {
                let parsed = Limits::from(LimitsExtension {
                    max_packet_len: ext.max_packet_len,
                    max_read_len: ext.max_read_len,
                    max_write_len: ext.max_write_len,
                    max_open_handles: ext.max_open_handles,
                });
                raw.set_limits(parsed);
                Some(ext)
            }
            Err(err) => {
                debug!(%err, "failed to fetch SFTP limits extension; using defaults");
                None
            }
        }
    } else {
        None
    };
    let (max_read_len, max_write_len) = resolve_chunk_limits(limits.as_ref());
    Ok(ActiveSession {
        generation,
        ssh,
        sftp: Arc::new(raw),
        extensions,
        max_read_len,
        max_write_len,
    })
}

pub fn resolve_chunk_limits(limits: Option<&LimitsExtension>) -> (u32, u32) {
    let mut read_len = DEFAULT_MAX_READ_LEN;
    let mut write_len = DEFAULT_MAX_WRITE_LEN;
    let Some(ext) = limits else {
        return (read_len, write_len);
    };
    if ext.max_read_len > 0 {
        read_len = clamp_chunk(ext.max_read_len);
    }
    if ext.max_write_len > 0 {
        write_len = clamp_chunk(ext.max_write_len);
    }
    if ext.max_packet_len > PACKET_HEADER_HEADROOM {
        let payload_cap = clamp_chunk(ext.max_packet_len - PACKET_HEADER_HEADROOM);
        read_len = read_len.min(payload_cap);
        write_len = write_len.min(payload_cap);
    }
    (read_len.max(1), write_len.max(1))
}

fn clamp_chunk(value: u64) -> u32 {
    u32::try_from(value.min(u64::from(MAX_CHUNK_CAP)))
        .unwrap_or(MAX_CHUNK_CAP)
        .max(1)
}

pub(super) async fn resolve_home_path(sftp: &RawSftpSession) -> VfsResult<String> {
    let name = sftp
        .realpath(".")
        .await
        .map_err(|err| map_sftp_error(&err))?;
    let entry = name
        .files
        .first()
        .ok_or_else(|| VfsError::Io("SFTP realpath returned no entry".into()))?;
    Ok(normalize_remote_path(&entry.filename))
}

pub(super) async fn read_all_dir_entries(
    sftp: &RawSftpSession,
    path: &str,
) -> Result<Vec<russh_sftp::protocol::File>, SftpError> {
    let dir_handle = sftp.opendir(path).await?.handle;
    let mut entries = Vec::new();
    let result = loop {
        match sftp.readdir(dir_handle.clone()).await {
            Ok(batch) if batch.files.is_empty() => break Ok(entries),
            Ok(mut batch) => entries.append(&mut batch.files),
            Err(err) if is_eof_error(&err) => break Ok(entries),
            Err(err) => break Err(err),
        }
    };
    close_quietly(sftp, dir_handle).await;
    result
}

pub(super) async fn stat_created_file(
    sftp: &RawSftpSession,
    remote: &SftpHandle,
    path: &str,
) -> VfsResult<FileAttributes> {
    let result = match sftp.fstat(remote.clone()).await {
        Ok(attrs) => Ok(attrs),
        Err(SftpError::Status(status)) if status.status_code == StatusCode::OpUnsupported => {
            sftp.lstat(path).await
        }
        Err(err) => Err(err),
    };
    result
        .map(|attrs| attrs.attrs)
        .map_err(|err| map_sftp_error(&err))
}

pub(super) async fn close_quietly(sftp: &RawSftpSession, handle: SftpHandle) {
    if let Err(err) = sftp.close(handle).await {
        debug!(%err, "failed to close remote SFTP handle");
    }
}

pub(super) async fn disambiguate_exists_error(
    sftp: &RawSftpSession,
    path: &str,
    err: &SftpError,
) -> VfsError {
    if matches!(err, SftpError::Status(status) if status.status_code == StatusCode::Failure)
        && sftp.lstat(path).await.is_ok()
    {
        return VfsError::AlreadyExists;
    }
    map_sftp_error(err)
}

pub(super) fn posix_to_sftp_open_flags(flags: u32) -> OpenFlags {
    let signed = flags.cast_signed();
    let mut out = match signed & libc::O_ACCMODE {
        libc::O_RDWR => OpenFlags::READ | OpenFlags::WRITE,
        _ => OpenFlags::WRITE,
    };
    if signed & libc::O_APPEND != 0 {
        out |= OpenFlags::APPEND;
    }
    if signed & libc::O_CREAT != 0 {
        out |= OpenFlags::CREATE;
    }
    if signed & libc::O_TRUNC != 0 {
        out |= OpenFlags::TRUNCATE;
    }
    if signed & libc::O_EXCL != 0 {
        out |= OpenFlags::CREATE | OpenFlags::EXCLUDE;
    }
    out
}

pub(crate) fn build_set_attributes(
    attr: SetAttr,
    existing: Option<&FileAttributes>,
) -> VfsResult<Option<FileAttributes>> {
    let (uid, gid) = resolve_attr_pair(
        attr.uid,
        attr.gid,
        existing.and_then(|cur| cur.uid),
        existing.and_then(|cur| cur.gid),
    )?;
    let access_time = attr.atime.map(timestamp_to_sftp).transpose()?;
    let modified_time = attr.mtime.map(timestamp_to_sftp).transpose()?;
    let (atime, mtime) = resolve_attr_pair(
        access_time,
        modified_time,
        existing.and_then(|cur| cur.atime),
        existing.and_then(|cur| cur.mtime),
    )?;
    let permissions = attr.mode.map(|mode| mode & MODE_PERM_MASK);
    if attr.size.is_none()
        && uid.is_none()
        && gid.is_none()
        && permissions.is_none()
        && atime.is_none()
        && mtime.is_none()
    {
        return Ok(None);
    }
    Ok(Some(FileAttributes {
        size: attr.size,
        uid,
        user: None,
        gid,
        group: None,
        permissions,
        atime,
        mtime,
    }))
}

fn resolve_attr_pair<T: Copy>(
    first: Option<T>,
    second: Option<T>,
    existing_first: Option<T>,
    existing_second: Option<T>,
) -> VfsResult<(Option<T>, Option<T>)> {
    match (first, second) {
        (Some(lhs), Some(rhs)) => Ok((Some(lhs), Some(rhs))),
        (Some(lhs), None) => Ok((
            Some(lhs),
            Some(existing_second.ok_or(VfsError::Unsupported)?),
        )),
        (None, Some(rhs)) => Ok((
            Some(existing_first.ok_or(VfsError::Unsupported)?),
            Some(rhs),
        )),
        (None, None) => Ok((None, None)),
    }
}

fn timestamp_to_sftp(ts: Timestamp) -> VfsResult<u32> {
    u32::try_from(ts.secs)
        .map_err(|_| VfsError::InvalidInput(format!("timestamp out of SFTPv3 range: {}", ts.secs)))
}

pub(super) fn file_kind(attrs: &FileAttributes) -> VfsResult<NodeKind> {
    match attrs.file_type() {
        FileType::Dir => Ok(NodeKind::Directory),
        FileType::Symlink => Ok(NodeKind::Symlink),
        FileType::File => Ok(NodeKind::File),
        FileType::Other if attrs.permissions.unwrap_or(0) & FILE_TYPE_MASK == 0 => {
            Ok(NodeKind::File)
        }
        FileType::Other => Err(VfsError::Unsupported),
    }
}

pub(super) fn convert_node_attr(id: RemoteId, attrs: &FileAttributes) -> VfsResult<NodeAttr> {
    let kind = file_kind(attrs)?;
    let default_perm = match kind {
        NodeKind::Directory => 0o755,
        NodeKind::Symlink => 0o777,
        NodeKind::File => 0o644,
    };
    let perm = attrs
        .permissions
        .and_then(|raw| u16::try_from(raw & MODE_PERM_MASK).ok())
        .unwrap_or(default_perm);
    let nlink = if kind == NodeKind::Directory { 2 } else { 1 };
    let atime = Timestamp::new(i64::from(attrs.atime.unwrap_or(0)), 0);
    let mtime = Timestamp::new(i64::from(attrs.mtime.unwrap_or(0)), 0);
    Ok(NodeAttr {
        id,
        kind,
        size: attrs.size.unwrap_or(0),
        perm,
        nlink,
        uid: attrs.uid.unwrap_or(0),
        gid: attrs.gid.unwrap_or(0),
        atime,
        mtime,
        ctime: mtime,
    })
}

pub(super) fn convert_statvfs(raw: &Statvfs) -> FsStats {
    let clamp_nonzero = |value: u64, fallback: u32| -> u32 {
        if value == 0 {
            fallback
        } else {
            u32::try_from(value).unwrap_or(u32::MAX)
        }
    };
    FsStats {
        blocks: raw.blocks,
        bfree: raw.blocks_free,
        bavail: raw.blocks_avail,
        files: raw.inodes,
        ffree: raw.inodes_free,
        bsize: clamp_nonzero(raw.block_size, DEFAULT_BLOCK_SIZE),
        namelen: clamp_nonzero(raw.name_max, DEFAULT_NAME_MAX),
        frsize: clamp_nonzero(raw.fragment_size, DEFAULT_BLOCK_SIZE),
    }
}
