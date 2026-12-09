use smb2::msg::create::CreateResponse;
use smb2::pack::FileTime;
use smb2::{DirectoryEntry, FileAttributes, FileInfo, FsInfo};
use spiral_vfs_fuse::{FsStats, NodeAttr, NodeKind, RemoteId, Timestamp, VfsError, VfsResult};

const EPOCH_DIFF_100NS: i128 = 116_444_736_000_000_000;
const TICKS_PER_SEC: i128 = 10_000_000;
const DEFAULT_BLOCK_SIZE: u32 = 4096;
const MIN_SECTOR_SIZE: u32 = 512;
const SMB_MAX_NAME_LEN: u32 = 255;

pub fn filetime_to_timestamp(raw: FileTime) -> Timestamp {
    if raw == FileTime::ZERO {
        return Timestamp::default();
    }
    let delta_ticks = i128::from(raw.0) - EPOCH_DIFF_100NS;
    let secs = delta_ticks.div_euclid(TICKS_PER_SEC);
    let rem_ticks = delta_ticks.rem_euclid(TICKS_PER_SEC);
    let clamped_secs = i64::try_from(secs).unwrap_or(if secs < 0 { i64::MIN } else { i64::MAX });
    let nanos = u32::try_from(rem_ticks * 100).unwrap_or(0);
    Timestamp::new(clamped_secs, nanos)
}

pub fn timestamp_to_filetime(ts: Timestamp) -> VfsResult<FileTime> {
    let total_ticks = i128::from(ts.secs)
        .checked_mul(TICKS_PER_SEC)
        .and_then(|ticks| ticks.checked_add(i128::from(ts.nanos / 100)))
        .and_then(|ticks| ticks.checked_add(EPOCH_DIFF_100NS))
        .ok_or_else(|| VfsError::InvalidInput("timestamp overflows SMB FILETIME".to_owned()))?;
    if total_ticks <= 0 || total_ticks > i128::from(i64::MAX) {
        return Err(VfsError::InvalidInput(
            "timestamp is outside the valid SMB FILETIME range".to_owned(),
        ));
    }
    let raw = u64::try_from(total_ticks)
        .map_err(|_| VfsError::InvalidInput("timestamp overflows SMB FILETIME".to_owned()))?;
    Ok(FileTime(raw))
}

#[derive(Clone, Copy)]
struct RawNodeMeta {
    kind: NodeKind,
    size: u64,
    attributes: FileAttributes,
    atime: Timestamp,
    mtime: Timestamp,
    ctime: Timestamp,
}

fn build_node_attr(id: RemoteId, meta: RawNodeMeta) -> NodeAttr {
    let is_dir = meta.kind == NodeKind::Directory;
    NodeAttr {
        id,
        kind: meta.kind,
        size: if is_dir { 0 } else { meta.size },
        perm: mode_bits(meta.kind, meta.attributes),
        nlink: if is_dir { 2 } else { 1 },
        uid: 0,
        gid: 0,
        atime: meta.atime,
        mtime: meta.mtime,
        ctime: meta.ctime,
    }
}

pub fn attr_from_file_info(id: RemoteId, info: &FileInfo) -> NodeAttr {
    build_node_attr(
        id,
        RawNodeMeta {
            kind: classify_kind(info.is_directory, info.is_link()),
            size: info.size,
            attributes: info.attributes,
            atime: filetime_to_timestamp(info.accessed),
            mtime: filetime_to_timestamp(info.modified),
            ctime: filetime_to_timestamp(info.changed),
        },
    )
}

pub fn attr_from_dir_entry(id: RemoteId, entry: &DirectoryEntry) -> NodeAttr {
    let mtime = filetime_to_timestamp(entry.modified);
    build_node_attr(
        id,
        RawNodeMeta {
            kind: classify_kind(entry.is_directory, entry.is_link()),
            size: entry.size,
            attributes: entry.attributes,
            atime: mtime,
            mtime,
            ctime: filetime_to_timestamp(entry.changed),
        },
    )
}

pub fn attr_from_create_response(id: RemoteId, resp: &CreateResponse) -> NodeAttr {
    let attributes = FileAttributes::new(resp.file_attributes);
    build_node_attr(
        id,
        RawNodeMeta {
            kind: classify_kind(attributes.is_directory(), false),
            size: resp.end_of_file,
            attributes,
            atime: filetime_to_timestamp(resp.last_access_time),
            mtime: filetime_to_timestamp(resp.last_write_time),
            ctime: filetime_to_timestamp(resp.change_time),
        },
    )
}

pub fn fs_stats_from_info(info: &FsInfo) -> FsStats {
    let sector = u64::from(info.bytes_per_sector.max(MIN_SECTOR_SIZE));
    let sectors_per_unit = u64::from(info.sectors_per_unit.max(1));
    let cluster = sector.saturating_mul(sectors_per_unit);
    let bsize = u32::try_from(cluster).unwrap_or(DEFAULT_BLOCK_SIZE);
    let unit = u64::from(bsize);
    FsStats {
        blocks: info.total_bytes / unit,
        bfree: info.total_free_bytes / unit,
        bavail: info.free_bytes / unit,
        files: 0,
        ffree: 0,
        bsize,
        namelen: SMB_MAX_NAME_LEN,
        frsize: bsize,
    }
}

pub fn updated_readonly_attrs(current: FileAttributes, mode: u32) -> Option<FileAttributes> {
    let want_readonly = (mode & 0o222) == 0;
    if want_readonly == current.is_readonly() {
        return None;
    }
    let mut updated = current;
    if want_readonly {
        updated.set(FileAttributes::READONLY);
    } else {
        updated.clear(FileAttributes::READONLY);
    }
    Some(updated)
}

fn classify_kind(is_directory: bool, is_link: bool) -> NodeKind {
    if is_link {
        NodeKind::Symlink
    } else if is_directory {
        NodeKind::Directory
    } else {
        NodeKind::File
    }
}

fn mode_bits(kind: NodeKind, attributes: FileAttributes) -> u16 {
    let readonly = attributes.is_readonly();
    match (kind, readonly) {
        (NodeKind::Directory, true) => 0o555,
        (NodeKind::Directory, false) => 0o755,
        (NodeKind::File, true) => 0o444,
        (NodeKind::File, false) => 0o644,
        (NodeKind::Symlink, _) => 0o777,
    }
}
