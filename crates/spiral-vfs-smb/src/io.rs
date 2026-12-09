use std::sync::Arc;

use bytes::Bytes;
use futures_util::future::try_join_all;
use smb2::client::{CompoundOp, Connection};
use smb2::msg::close::CloseRequest;
use smb2::msg::create::{
    CreateDisposition, CreateRequest, CreateResponse, ImpersonationLevel, ShareAccess,
};
use smb2::msg::flush::FlushRequest;
use smb2::msg::query_info::{InfoType, QueryInfoRequest, QueryInfoResponse};
use smb2::msg::read::{ReadRequest, ReadResponse, SMB2_CHANNEL_NONE};
use smb2::msg::set_info::SetInfoRequest;
use smb2::msg::write::{WriteRequest, WriteResponse};
use smb2::pack::{ReadCursor, Unpack};
use smb2::types::flags::{FileAccessMask, FileAttributes};
use smb2::types::status::NtStatus;
use smb2::types::{Command, CreditCharge, FileId, OplockLevel};
use smb2::{Error as SmbError, ResumeKey, Tree};
use spiral_vfs_fuse::{RemoteId, VfsError, VfsResult};
use tracing::debug;

use crate::error::{is_connection_error, map_dirty_write_error, map_smb_error};
use crate::path::format_tree_wire_path;
use crate::session::LiveSession;

const CREDIT_UNIT: u32 = 65_536;
const MAX_IO_CHUNK: u32 = 1024 * 1024;
const PIPELINE_CHUNK_SIZE: u32 = 256 * 1024;
const READ_AHEAD_SIZE: u32 = 512 * 1024;
const MAX_READ_WINDOW: u32 = 1024 * 1024;
const MAX_READ_PIPELINE: usize = 4;
const READ_PADDING: u8 = 0x50;
const WRITE_DATA_OFFSET: u16 = 0x70;
const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
const FILE_STANDARD_INFORMATION: u8 = 5;
const FILE_END_OF_FILE_INFORMATION: u8 = 20;
const STD_INFO_EOF_RANGE: std::ops::Range<usize> = 8..16;

const SHARE_ALL: ShareAccess = ShareAccess(
    ShareAccess::FILE_SHARE_READ | ShareAccess::FILE_SHARE_WRITE | ShareAccess::FILE_SHARE_DELETE,
);

const READ_ACCESS: u32 = FileAccessMask::FILE_READ_DATA
    | FileAccessMask::FILE_READ_ATTRIBUTES
    | FileAccessMask::SYNCHRONIZE;

const READ_WRITE_ACCESS: u32 =
    READ_ACCESS | FileAccessMask::FILE_WRITE_DATA | FileAccessMask::FILE_WRITE_ATTRIBUTES;

const WRITE_ONLY_ACCESS: u32 = FileAccessMask::FILE_WRITE_DATA
    | FileAccessMask::FILE_WRITE_ATTRIBUTES
    | FileAccessMask::SYNCHRONIZE;

#[derive(Default)]
pub struct ReadAheadBuffer {
    offset: u64,
    data: Bytes,
    eof: bool,
    write_gen: u64,
    next_sequential: u64,
    sequential_hits: u32,
}

impl ReadAheadBuffer {
    pub fn try_serve(&mut self, offset: u64, size: u32, write_gen: u64) -> Option<Bytes> {
        if self.write_gen != write_gen || offset < self.offset {
            return None;
        }
        let end = self.offset.checked_add(self.data.len() as u64)?;
        if offset > end {
            return None;
        }
        if offset == end {
            return self.eof.then(Bytes::new);
        }
        let available = end - offset;
        if available < u64::from(size) && !self.eof {
            return None;
        }
        let start = usize::try_from(offset - self.offset).ok()?;
        let take = usize::try_from(available.min(u64::from(size))).ok()?;
        let slice = self.data.slice(start..start + take);
        self.next_sequential = offset.saturating_add(slice.len() as u64);
        self.sequential_hits = self.sequential_hits.saturating_add(1);
        Some(slice)
    }

    pub fn fetch_len(&self, offset: u64, size: u32, write_gen: u64) -> u32 {
        if self.write_gen == write_gen
            && offset == self.next_sequential
            && self.sequential_hits >= 1
        {
            if size >= MAX_READ_WINDOW {
                size
            } else {
                size.clamp(READ_AHEAD_SIZE, MAX_READ_WINDOW)
            }
        } else {
            size
        }
    }

    pub fn record_fetch(
        &mut self,
        offset: u64,
        data: Bytes,
        eof: bool,
        requested: u32,
        write_gen: u64,
    ) -> Bytes {
        let take = data.len().min(requested as usize);
        let reply = data.slice(..take);
        let is_sequential = self.write_gen == write_gen && offset == self.next_sequential;
        self.sequential_hits = if is_sequential {
            self.sequential_hits.saturating_add(1)
        } else {
            1
        };
        self.next_sequential = offset.saturating_add(take as u64);
        self.write_gen = write_gen;
        if data.len() <= MAX_READ_WINDOW as usize {
            self.offset = offset;
            self.data = data;
            self.eof = eof;
        } else {
            self.clear_slice();
        }
        reply
    }

    pub fn clear_slice(&mut self) {
        self.offset = 0;
        self.data = Bytes::new();
        self.eof = false;
    }
}

pub struct ReadHandleState {
    pub node_id: RemoteId,
    pub index_number: Option<u64>,
    pub conn: Connection,
    pub tree: Arc<Tree>,
    pub file_id: FileId,
    pub epoch: u64,
    pub max_read_size: u32,
    pub resume_key: Option<ResumeKey>,
    pub read_ahead: ReadAheadBuffer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteHealth {
    pub epoch: u64,
    pub dirty: bool,
    pub invalidated: bool,
}

impl WriteHealth {
    pub const fn new(epoch: u64, dirty: bool) -> Self {
        Self {
            epoch,
            dirty,
            invalidated: false,
        }
    }

    pub fn ensure_usable(&mut self, current_epoch: u64) -> VfsResult<()> {
        if self.invalidated || self.epoch != current_epoch {
            self.invalidated = true;
            return Err(VfsError::Stale);
        }
        Ok(())
    }

    pub fn needs_flush(self) -> bool {
        self.dirty || self.invalidated
    }

    pub fn record_failure(&mut self, err: &SmbError) -> VfsError {
        let disconnected = is_connection_error(err)
            || matches!(
                err,
                SmbError::HandleInvalidated { .. } | SmbError::DurableHandleLost { .. }
            );
        if disconnected {
            self.invalidated = true;
        }
        if self.dirty || self.invalidated {
            map_dirty_write_error(err, false)
        } else {
            map_smb_error(err)
        }
    }
}

pub struct WriteHandleState {
    pub conn: Connection,
    pub tree: Arc<Tree>,
    pub file_id: FileId,
    pub max_write_size: u32,
    pub health: WriteHealth,
    pub can_copy_dest: bool,
}

pub async fn open_read_file(
    session: &LiveSession,
    server_name: &str,
    share_rel: &str,
) -> smb2::Result<FileId> {
    let resp = send_create(
        session,
        server_name,
        share_rel,
        READ_ACCESS,
        0,
        CreateDisposition::FileOpen,
    )
    .await?;
    Ok(resp.file_id)
}

pub async fn open_write_file(
    session: &LiveSession,
    server_name: &str,
    share_rel: &str,
    flags: u32,
) -> smb2::Result<(CreateResponse, bool)> {
    let signed_flags = flags.cast_signed();
    let disposition = if (signed_flags & libc::O_TRUNC) != 0 {
        CreateDisposition::FileOverwrite
    } else {
        CreateDisposition::FileOpen
    };
    let allow_write_only = (signed_flags & libc::O_ACCMODE) == libc::O_WRONLY;
    open_writable_with_copy_fallback(
        session,
        server_name,
        share_rel,
        FileAttributes::NORMAL,
        disposition,
        allow_write_only,
    )
    .await
}

pub async fn create_write_file(
    session: &LiveSession,
    server_name: &str,
    share_rel: &str,
    mode: u32,
    flags: u32,
) -> smb2::Result<(CreateResponse, bool)> {
    let signed_flags = flags.cast_signed();
    let disposition = if (signed_flags & libc::O_EXCL) != 0 {
        CreateDisposition::FileCreate
    } else if (signed_flags & libc::O_TRUNC) != 0 {
        CreateDisposition::FileOverwriteIf
    } else {
        CreateDisposition::FileOpenIf
    };
    let attributes = if (mode & 0o222) == 0 {
        FileAttributes::READONLY
    } else {
        FileAttributes::NORMAL
    };
    let allow_write_only = (signed_flags & libc::O_ACCMODE) == libc::O_WRONLY;
    open_writable_with_copy_fallback(
        session,
        server_name,
        share_rel,
        attributes,
        disposition,
        allow_write_only,
    )
    .await
}

async fn open_writable_with_copy_fallback(
    session: &LiveSession,
    server_name: &str,
    share_rel: &str,
    file_attributes: u32,
    disposition: CreateDisposition,
    allow_write_only: bool,
) -> smb2::Result<(CreateResponse, bool)> {
    // Request read alongside write because FSCTL_SRV_COPYCHUNK requires both on the destination.
    match send_create(
        session,
        server_name,
        share_rel,
        READ_WRITE_ACCESS,
        file_attributes,
        disposition,
    )
    .await
    {
        Ok(resp) => Ok((resp, true)),
        Err(err) if allow_write_only && err.status() == Some(NtStatus::ACCESS_DENIED) => {
            let resp = send_create(
                session,
                server_name,
                share_rel,
                WRITE_ONLY_ACCESS,
                file_attributes,
                disposition,
            )
            .await?;
            Ok((resp, false))
        }
        Err(err) => Err(err),
    }
}

async fn send_create(
    session: &LiveSession,
    server_name: &str,
    share_rel: &str,
    desired_access: u32,
    file_attributes: u32,
    create_disposition: CreateDisposition,
) -> smb2::Result<CreateResponse> {
    let req = CreateRequest {
        requested_oplock_level: OplockLevel::None,
        impersonation_level: ImpersonationLevel::Impersonation,
        desired_access: FileAccessMask::new(desired_access),
        file_attributes,
        share_access: SHARE_ALL,
        create_disposition,
        create_options: FILE_NON_DIRECTORY_FILE,
        name: format_tree_wire_path(&session.tree, server_name, share_rel),
        create_contexts: Vec::new(),
    };
    let frame = session
        .conn
        .execute(Command::Create, &req, Some(session.tree.tree_id))
        .await?;
    if frame.header.status != NtStatus::SUCCESS {
        return Err(SmbError::Protocol {
            status: frame.header.status,
            command: Command::Create,
        });
    }
    let mut cursor = ReadCursor::new(&frame.body);
    CreateResponse::unpack(&mut cursor)
}

pub async fn read_range_pipelined(
    conn: &Connection,
    tree: &Tree,
    file_id: FileId,
    max_read_size: u32,
    offset: u64,
    total_len: u32,
) -> smb2::Result<(Bytes, bool)> {
    if total_len == 0 {
        return Ok((Bytes::new(), false));
    }
    let chunk_size = read_chunk_size(conn, max_read_size, total_len);
    let mut ranges = Vec::new();
    let mut remaining = total_len;
    let mut cursor_off = offset;
    while remaining > 0 {
        let len = remaining.min(chunk_size);
        ranges.push((cursor_off, len));
        let Some(next_off) = cursor_off.checked_add(u64::from(len)) else {
            break;
        };
        cursor_off = next_off;
        remaining -= len;
    }

    let mut out = Vec::with_capacity(total_len as usize);
    for window in ranges.chunks(MAX_READ_PIPELINE) {
        let futures = window
            .iter()
            .map(|&(chunk_off, len)| read_single_chunk(conn, tree, file_id, chunk_off, len));
        let results = try_join_all(futures).await?;
        for (chunk, &(_, expected)) in results.into_iter().zip(window) {
            let len = checked_read_chunk_len(chunk.len(), expected)?;
            out.extend_from_slice(&chunk);
            if len < expected as usize {
                return Ok((Bytes::from(out), true));
            }
        }
    }
    Ok((Bytes::from(out), false))
}

async fn read_single_chunk(
    conn: &Connection,
    tree: &Tree,
    file_id: FileId,
    offset: u64,
    length: u32,
) -> smb2::Result<Vec<u8>> {
    let req = ReadRequest {
        padding: READ_PADDING,
        flags: 0,
        length,
        offset,
        file_id,
        minimum_count: 0,
        channel: SMB2_CHANNEL_NONE,
        remaining_bytes: 0,
        read_channel_info: Vec::new(),
    };
    let frame = conn
        .execute_with_credits(
            Command::Read,
            &req,
            Some(tree.tree_id),
            credit_charge(length),
        )
        .await?;
    if frame.header.status == NtStatus::END_OF_FILE {
        return Ok(Vec::new());
    }
    if frame.header.status != NtStatus::SUCCESS {
        return Err(SmbError::Protocol {
            status: frame.header.status,
            command: Command::Read,
        });
    }
    let mut cursor = ReadCursor::new(&frame.body);
    Ok(ReadResponse::unpack(&mut cursor)?.data)
}

pub async fn write_all_at(
    conn: &Connection,
    tree: &Tree,
    file_id: FileId,
    max_write_size: u32,
    offset: u64,
    data: &[u8],
) -> smb2::Result<u32> {
    let chunk_cap = bounded_chunk_size(conn, max_write_size) as usize;
    let mut written: usize = 0;
    while written < data.len() {
        let end = (written + chunk_cap).min(data.len());
        let slice = &data[written..end];
        let write_off = offset
            .checked_add(written as u64)
            .ok_or_else(|| SmbError::invalid_data("SMB write offset overflow"))?;
        let req_len = u32::try_from(slice.len())
            .map_err(|_| SmbError::invalid_data("SMB write chunk exceeds u32"))?;
        let req = WriteRequest {
            data_offset: WRITE_DATA_OFFSET,
            offset: write_off,
            file_id,
            channel: 0,
            remaining_bytes: 0,
            write_channel_info_offset: 0,
            write_channel_info_length: 0,
            flags: 0,
            data: slice.to_vec(),
        };
        let frame = conn
            .execute_with_credits(
                Command::Write,
                &req,
                Some(tree.tree_id),
                credit_charge(req_len),
            )
            .await?;
        if frame.header.status != NtStatus::SUCCESS {
            return Err(SmbError::Protocol {
                status: frame.header.status,
                command: Command::Write,
            });
        }
        let mut cursor = ReadCursor::new(&frame.body);
        let resp = WriteResponse::unpack(&mut cursor)?;
        written += checked_write_count(resp.count, slice.len())?;
    }
    u32::try_from(written).map_err(|_| SmbError::invalid_data("SMB write count exceeds u32"))
}

pub async fn flush_file(conn: &Connection, tree: &Tree, file_id: FileId) -> smb2::Result<()> {
    let req = FlushRequest { file_id };
    let frame = conn
        .execute(Command::Flush, &req, Some(tree.tree_id))
        .await?;
    if frame.header.status != NtStatus::SUCCESS {
        return Err(SmbError::Protocol {
            status: frame.header.status,
            command: Command::Flush,
        });
    }
    Ok(())
}

pub async fn query_handle_size(
    conn: &Connection,
    tree: &Tree,
    file_id: FileId,
) -> smb2::Result<u64> {
    let req = QueryInfoRequest {
        info_type: InfoType::File,
        file_info_class: FILE_STANDARD_INFORMATION,
        output_buffer_length: 24,
        additional_information: 0,
        flags: 0,
        file_id,
        input_buffer: Vec::new(),
    };
    let frame = conn
        .execute(Command::QueryInfo, &req, Some(tree.tree_id))
        .await?;
    if frame.header.status != NtStatus::SUCCESS {
        return Err(SmbError::Protocol {
            status: frame.header.status,
            command: Command::QueryInfo,
        });
    }
    let mut cursor = ReadCursor::new(&frame.body);
    let resp = QueryInfoResponse::unpack(&mut cursor)?;
    let bytes: [u8; 8] = resp
        .output_buffer
        .get(STD_INFO_EOF_RANGE)
        .and_then(|slice| slice.try_into().ok())
        .ok_or_else(|| SmbError::invalid_data("FileStandardInformation response truncated"))?;
    Ok(u64::from_le_bytes(bytes))
}

pub async fn truncate_path(
    session: &LiveSession,
    server_name: &str,
    share_rel: &str,
    size: u64,
) -> smb2::Result<()> {
    let create_req = CreateRequest {
        requested_oplock_level: OplockLevel::None,
        impersonation_level: ImpersonationLevel::Impersonation,
        desired_access: FileAccessMask::new(
            FileAccessMask::FILE_WRITE_DATA | FileAccessMask::SYNCHRONIZE,
        ),
        file_attributes: 0,
        share_access: SHARE_ALL,
        create_disposition: CreateDisposition::FileOpen,
        create_options: FILE_NON_DIRECTORY_FILE,
        name: format_tree_wire_path(&session.tree, server_name, share_rel),
        create_contexts: Vec::new(),
    };
    let set_req = SetInfoRequest {
        info_type: InfoType::File,
        file_info_class: FILE_END_OF_FILE_INFORMATION,
        additional_information: 0,
        file_id: FileId::SENTINEL,
        buffer: size.to_le_bytes().to_vec(),
    };
    let close_req = CloseRequest {
        flags: 0,
        file_id: FileId::SENTINEL,
    };
    let tid = Some(session.tree.tree_id);
    let ops = [
        CompoundOp::new(Command::Create, &create_req, tid),
        CompoundOp::new(Command::SetInfo, &set_req, tid),
        CompoundOp::new(Command::Close, &close_req, tid),
    ];
    let raw = session.conn.execute_compound(&ops).await?;
    let mut frames = Vec::with_capacity(ops.len());
    for entry in raw {
        frames.push(entry?);
    }
    let [create, set, close] = frames.as_slice() else {
        return Err(SmbError::invalid_data(
            "unexpected frame count in SMB truncate compound response",
        ));
    };
    if create.header.status != NtStatus::SUCCESS {
        return Err(SmbError::Protocol {
            status: create.header.status,
            command: Command::Create,
        });
    }
    if set.header.status != NtStatus::SUCCESS {
        let mut cursor = ReadCursor::new(&create.body);
        if let Ok(opened) = CreateResponse::unpack(&mut cursor) {
            let mut conn = session.conn.clone();
            if let Err(err) = session.tree.close_handle(&mut conn, opened.file_id).await {
                debug!(%err, path = share_rel, "standalone SMB close failed after truncate error");
            }
        }
        return Err(SmbError::Protocol {
            status: set.header.status,
            command: Command::SetInfo,
        });
    }
    if close.header.status != NtStatus::SUCCESS {
        debug!(
            status = %close.header.status,
            path = share_rel,
            "compound SMB close returned non-success status after truncate"
        );
    }
    Ok(())
}

pub fn checked_read_chunk_len(actual: usize, expected: u32) -> smb2::Result<usize> {
    if actual > expected as usize {
        return Err(SmbError::invalid_data(format!(
            "SMB read chunk length {actual} exceeded requested {expected}"
        )));
    }
    Ok(actual)
}

pub fn checked_write_count(reported: u32, sent: usize) -> smb2::Result<usize> {
    let count = reported as usize;
    if count == 0 {
        return Err(SmbError::invalid_data("SMB write accepted zero bytes"));
    }
    if count > sent {
        return Err(SmbError::invalid_data(format!(
            "SMB write count {count} exceeded payload length {sent}"
        )));
    }
    Ok(count)
}

fn bounded_chunk_size(conn: &Connection, negotiated_max: u32) -> u32 {
    let cap = negotiated_max.clamp(CREDIT_UNIT, MAX_IO_CHUNK);
    match conn.credit_ceiling() {
        Some(ceiling) => u32::from(ceiling.max(1))
            .saturating_mul(CREDIT_UNIT)
            .min(cap),
        None => cap,
    }
}

fn read_chunk_size(conn: &Connection, negotiated_max: u32, total_len: u32) -> u32 {
    let cap = bounded_chunk_size(conn, negotiated_max);
    if total_len > PIPELINE_CHUNK_SIZE {
        cap.min(PIPELINE_CHUNK_SIZE)
    } else {
        cap
    }
}

fn credit_charge(bytes: u32) -> CreditCharge {
    let units = bytes.div_ceil(CREDIT_UNIT).max(1);
    CreditCharge(u16::try_from(units).unwrap_or(u16::MAX))
}
