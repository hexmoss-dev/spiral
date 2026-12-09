use nfs_rs::{Attr as Nfs4Attr, FSStat as Nfs4FsStat, Time as Nfs4Time};
use nfs3_client::nfs3_types::nfs3::{
    FSINFO3resok, FSSTAT3resok, Nfs3Option, diropargs3, fattr3, filename3, ftype3, nfs_fh3,
    nfstime3, sattr3, set_atime, set_mtime,
};
use nfs3_client::nfs3_types::xdr_codec::{Pack, Unpack};
use spiral_vfs_fuse::{
    FsStats, NodeAttr, NodeKind, RemoteId, SetAttr, Timestamp, VfsError, VfsResult,
};

const DEFAULT_TRANSFER_CHUNK: u32 = 64 * 1024;
const MAX_TRANSFER_CHUNK: u32 = 1024 * 1024;
const MIN_DIR_COUNT: u32 = 4 * 1024;
const DEFAULT_DIR_COUNT: u32 = 32 * 1024;
const MAX_DIR_COUNT: u32 = 128 * 1024;
const FS_BLOCK_SIZE: u32 = 4096;
pub const DEFAULT_NAME_MAX: u32 = 255;

pub const NF4REG: u32 = 1;
pub const NF4DIR: u32 = 2;
pub const NF4LNK: u32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferLimits {
    pub read_chunk: u32,
    pub write_chunk: u32,
    pub dir_pref: u32,
    pub dir_max: u32,
}

impl Default for TransferLimits {
    fn default() -> Self {
        Self {
            read_chunk: DEFAULT_TRANSFER_CHUNK,
            write_chunk: DEFAULT_TRANSFER_CHUNK,
            dir_pref: DEFAULT_DIR_COUNT,
            dir_max: DEFAULT_DIR_COUNT * 2,
        }
    }
}

impl TransferLimits {
    pub fn from_fsinfo(info: &FSINFO3resok) -> Self {
        let dir_pref = if info.dtpref == 0 {
            DEFAULT_DIR_COUNT
        } else {
            info.dtpref.clamp(MIN_DIR_COUNT, MAX_DIR_COUNT)
        };
        let dir_max = dir_pref
            .saturating_mul(2)
            .clamp(MIN_DIR_COUNT, MAX_DIR_COUNT);
        Self {
            read_chunk: choose_chunk(info.rtpref, info.rtmax),
            write_chunk: choose_chunk(info.wtpref, info.wtmax),
            dir_pref,
            dir_max,
        }
    }
}

fn choose_chunk(preferred: u32, maximum: u32) -> u32 {
    match (preferred, maximum) {
        (0, 0) => DEFAULT_TRANSFER_CHUNK,
        (pref, 0) => pref.min(MAX_TRANSFER_CHUNK),
        (0, max) => max.min(MAX_TRANSFER_CHUNK),
        (pref, max) => pref.min(max).min(MAX_TRANSFER_CHUNK),
    }
}

pub fn fattr_to_node_attr(id: RemoteId, attr: &fattr3) -> Option<NodeAttr> {
    let kind = match attr.type_ {
        ftype3::NF3REG => NodeKind::File,
        ftype3::NF3DIR => NodeKind::Directory,
        ftype3::NF3LNK => NodeKind::Symlink,
        ftype3::NF3BLK | ftype3::NF3CHR | ftype3::NF3SOCK | ftype3::NF3FIFO => return None,
    };
    let perm = mask_perm(attr.mode);
    Some(NodeAttr {
        id,
        kind,
        size: attr.size,
        perm,
        nlink: attr.nlink,
        uid: attr.uid,
        gid: attr.gid,
        atime: nfstime_parts_to_timestamp(attr.atime.seconds, attr.atime.nseconds),
        mtime: nfstime_parts_to_timestamp(attr.mtime.seconds, attr.mtime.nseconds),
        ctime: nfstime_parts_to_timestamp(attr.ctime.seconds, attr.ctime.nseconds),
    })
}

pub fn require_node_attr(id: RemoteId, attr: &fattr3) -> VfsResult<NodeAttr> {
    fattr_to_node_attr(id, attr).ok_or(VfsError::Unsupported)
}

pub fn nfs4_attr_to_node_attr(id: RemoteId, attr: &Nfs4Attr) -> Option<NodeAttr> {
    let kind = match attr.type_ {
        NF4REG => NodeKind::File,
        NF4DIR => NodeKind::Directory,
        NF4LNK => NodeKind::Symlink,
        _ => return None,
    };
    Some(NodeAttr {
        id,
        kind,
        size: attr.filesize,
        perm: mask_perm(attr.file_mode),
        nlink: attr.nlink,
        uid: attr.uid,
        gid: attr.gid,
        atime: nfstime_parts_to_timestamp(attr.atime.seconds, attr.atime.nseconds),
        mtime: nfstime_parts_to_timestamp(attr.mtime.seconds, attr.mtime.nseconds),
        ctime: nfstime_parts_to_timestamp(attr.ctime.seconds, attr.ctime.nseconds),
    })
}

pub fn require_nfs4_node_attr(id: RemoteId, attr: &Nfs4Attr) -> VfsResult<NodeAttr> {
    nfs4_attr_to_node_attr(id, attr).ok_or(VfsError::Unsupported)
}

fn mask_perm(mode: u32) -> u16 {
    u16::try_from(mode & 0o7777).expect("12-bit permission mask fits in u16")
}

pub fn nfstime_parts_to_timestamp(seconds: u32, nseconds: u32) -> Timestamp {
    Timestamp::new(i64::from(seconds), nseconds.min(999_999_999))
}

fn timestamp_to_u32_parts(ts: Timestamp) -> VfsResult<(u32, u32)> {
    if ts.nanos >= 1_000_000_000 {
        return Err(VfsError::InvalidInput(format!(
            "timestamp nanoseconds out of range: {}",
            ts.nanos
        )));
    }
    let seconds = u32::try_from(ts.secs).map_err(|_| {
        VfsError::InvalidInput(format!("timestamp seconds {} outside NFS range", ts.secs))
    })?;
    Ok((seconds, ts.nanos))
}

pub fn timestamp_to_nfs4_time(ts: Timestamp) -> VfsResult<Nfs4Time> {
    let (seconds, nseconds) = timestamp_to_u32_parts(ts)?;
    Ok(Nfs4Time { seconds, nseconds })
}

pub fn setattr_to_sattr3(attr: SetAttr) -> VfsResult<sattr3> {
    let atime = match attr.atime {
        Some(ts) => {
            let (seconds, nseconds) = timestamp_to_u32_parts(ts)?;
            set_atime::SET_TO_CLIENT_TIME(nfstime3 { seconds, nseconds })
        }
        None => set_atime::DONT_CHANGE,
    };
    let mtime = match attr.mtime {
        Some(ts) => {
            let (seconds, nseconds) = timestamp_to_u32_parts(ts)?;
            set_mtime::SET_TO_CLIENT_TIME(nfstime3 { seconds, nseconds })
        }
        None => set_mtime::DONT_CHANGE,
    };
    Ok(sattr3 {
        mode: to_nfs3_option(attr.mode.map(|mode| mode & 0o7777)),
        uid: to_nfs3_option(attr.uid),
        gid: to_nfs3_option(attr.gid),
        size: to_nfs3_option(attr.size),
        atime,
        mtime,
    })
}

pub fn mode_sattr3(mode: u32) -> sattr3 {
    sattr3 {
        mode: Nfs3Option::Some(mode & 0o7777),
        ..sattr3::default()
    }
}

pub fn fsstat_to_fs_stats(stat: &FSSTAT3resok, namelen: u32) -> FsStats {
    fsstat_values_to_fs_stats(
        stat.tbytes,
        stat.fbytes,
        stat.abytes,
        stat.tfiles,
        stat.ffiles,
        namelen,
    )
}

pub fn nfs4_fsstat_to_fs_stats(stat: &Nfs4FsStat, namelen: u32) -> FsStats {
    fsstat_values_to_fs_stats(
        stat.tbytes,
        stat.fbytes,
        stat.abytes,
        stat.tfiles,
        stat.ffiles,
        namelen,
    )
}

fn fsstat_values_to_fs_stats(
    tbytes: u64,
    fbytes: u64,
    abytes: u64,
    tfiles: u64,
    ffiles: u64,
    namelen: u32,
) -> FsStats {
    let block = u64::from(FS_BLOCK_SIZE);
    FsStats {
        blocks: tbytes / block,
        bfree: fbytes / block,
        bavail: abytes / block,
        files: tfiles,
        ffree: ffiles,
        bsize: FS_BLOCK_SIZE,
        namelen: if namelen == 0 {
            DEFAULT_NAME_MAX
        } else {
            namelen
        },
        frsize: FS_BLOCK_SIZE,
    }
}

pub fn owned_diropargs(dir: nfs_fh3, name: &str) -> diropargs3<'static> {
    diropargs3 {
        dir,
        name: filename3::from(name.as_bytes().to_vec()),
    }
}

fn to_nfs3_option<T: Pack + Unpack>(value: Option<T>) -> Nfs3Option<T> {
    match value {
        Some(inner) => Nfs3Option::Some(inner),
        None => Nfs3Option::None,
    }
}
