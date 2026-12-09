use std::collections::{HashMap, HashSet};

use spiral_vfs_fuse::{
    NodeAttr, NodeKind, RemoteId, Timestamp, VfsError, VfsResult, validate_entry_name,
};
use tracing::warn;

use crate::session::{MtpObject, MtpStorage};

const TAG_ROOT: u8 = 0x01;
const TAG_STORAGE: u8 = 0x02;
const TAG_OBJECT: u8 = 0x03;
const TAG_PENDING: u8 = 0x04;

const ROOT_DIR_PERM: u16 = 0o555;
const WRITABLE_DIR_PERM: u16 = 0o755;
const WRITABLE_FILE_PERM: u16 = 0o644;
const READ_ONLY_FILE_PERM: u16 = 0o444;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeId {
    Root,
    Storage(u32),
    Object { storage_id: u32, handle: u32 },
    Pending(u64),
}

impl NodeId {
    pub fn to_remote_id(self) -> RemoteId {
        match self {
            Self::Root => RemoteId::from_bytes(vec![TAG_ROOT]),
            Self::Storage(storage_id) => {
                let mut bytes = Vec::with_capacity(5);
                bytes.push(TAG_STORAGE);
                bytes.extend_from_slice(&storage_id.to_le_bytes());
                RemoteId::from_bytes(bytes)
            }
            Self::Object { storage_id, handle } => {
                let mut bytes = Vec::with_capacity(9);
                bytes.push(TAG_OBJECT);
                bytes.extend_from_slice(&storage_id.to_le_bytes());
                bytes.extend_from_slice(&handle.to_le_bytes());
                RemoteId::from_bytes(bytes)
            }
            Self::Pending(token) => {
                let mut bytes = Vec::with_capacity(9);
                bytes.push(TAG_PENDING);
                bytes.extend_from_slice(&token.to_le_bytes());
                RemoteId::from_bytes(bytes)
            }
        }
    }

    pub fn from_remote_id(remote_id: &RemoteId) -> VfsResult<Self> {
        let bytes = remote_id.as_bytes();
        match bytes {
            [TAG_ROOT] => Ok(Self::Root),
            [TAG_STORAGE, s0, s1, s2, s3] => {
                Ok(Self::Storage(u32::from_le_bytes([*s0, *s1, *s2, *s3])))
            }
            [TAG_OBJECT, s0, s1, s2, s3, h0, h1, h2, h3] => Ok(Self::Object {
                storage_id: u32::from_le_bytes([*s0, *s1, *s2, *s3]),
                handle: u32::from_le_bytes([*h0, *h1, *h2, *h3]),
            }),
            [TAG_PENDING, p0, p1, p2, p3, p4, p5, p6, p7] => {
                Ok(Self::Pending(u64::from_le_bytes([
                    *p0, *p1, *p2, *p3, *p4, *p5, *p6, *p7,
                ])))
            }
            _ => Err(VfsError::InvalidInput(
                "malformed MTP node identifier".to_owned(),
            )),
        }
    }
}

pub const fn parent_node_id(storage_id: u32, parent_handle: u32) -> NodeId {
    if parent_handle == 0 || parent_handle == u32::MAX {
        NodeId::Storage(storage_id)
    } else {
        NodeId::Object {
            storage_id,
            handle: parent_handle,
        }
    }
}

pub fn assign_storage_names(storages: &[MtpStorage]) -> Vec<(String, MtpStorage)> {
    let mut candidates = Vec::with_capacity(storages.len());
    let mut counts: HashMap<String, usize> = HashMap::new();
    for storage in storages {
        let base = raw_storage_label(storage);
        if validate_entry_name(&base).is_err() {
            warn!(
                storage_id = storage.id,
                name = ?base,
                "dropped MTP storage with invalid directory name"
            );
            continue;
        }
        *counts.entry(base.clone()).or_insert(0) += 1;
        candidates.push((base, storage.clone()));
    }

    let mut used = HashSet::with_capacity(candidates.len());
    let mut assigned = Vec::with_capacity(candidates.len());
    for (base, storage) in candidates {
        let preferred = if counts.get(&base).copied().unwrap_or(0) > 1 {
            format!("{base} ({:08x})", storage.id)
        } else {
            base
        };
        let unique = deduplicate_label(&preferred, &mut used);
        assigned.push((unique, storage));
    }
    assigned
}

fn raw_storage_label(storage: &MtpStorage) -> String {
    let description = storage.description.trim();
    if !description.is_empty() {
        return description.to_owned();
    }
    let volume = storage.volume_identifier.trim();
    if !volume.is_empty() {
        return volume.to_owned();
    }
    format!("Storage {:08x}", storage.id)
}

fn deduplicate_label(preferred: &str, used: &mut HashSet<String>) -> String {
    if used.insert(preferred.to_owned()) {
        return preferred.to_owned();
    }
    let mut index = 2_u32;
    loop {
        let candidate = format!("{preferred}-{index}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        index = index.saturating_add(1);
    }
}

pub fn root_attr() -> NodeAttr {
    dir_attr(
        NodeId::Root,
        ROOT_DIR_PERM,
        Timestamp::default(),
        Timestamp::default(),
    )
}

pub fn storage_attr(storage: &MtpStorage) -> NodeAttr {
    let perm = if storage.is_writable {
        WRITABLE_DIR_PERM
    } else {
        ROOT_DIR_PERM
    };
    dir_attr(
        NodeId::Storage(storage.id),
        perm,
        Timestamp::default(),
        Timestamp::default(),
    )
}

pub fn object_attr(object: &MtpObject, storage_writable: bool) -> NodeAttr {
    let node = NodeId::Object {
        storage_id: object.storage_id,
        handle: object.handle,
    };
    let ctime = object.created.unwrap_or(object.modified);
    if object.is_dir {
        let perm = if storage_writable {
            WRITABLE_DIR_PERM
        } else {
            ROOT_DIR_PERM
        };
        dir_attr(node, perm, object.modified, ctime)
    } else {
        let perm = if storage_writable {
            WRITABLE_FILE_PERM
        } else {
            READ_ONLY_FILE_PERM
        };
        file_attr(node, object.size, perm, object.modified, ctime)
    }
}

pub fn pending_attr(token: u64, size: u64, modified: Timestamp) -> NodeAttr {
    file_attr(
        NodeId::Pending(token),
        size,
        WRITABLE_FILE_PERM,
        modified,
        modified,
    )
}

fn dir_attr(id: NodeId, perm: u16, mtime: Timestamp, ctime: Timestamp) -> NodeAttr {
    NodeAttr {
        id: id.to_remote_id(),
        kind: NodeKind::Directory,
        size: 0,
        perm,
        nlink: 2,
        uid: 0,
        gid: 0,
        atime: mtime,
        mtime,
        ctime,
    }
}

pub fn file_attr(id: NodeId, size: u64, perm: u16, mtime: Timestamp, ctime: Timestamp) -> NodeAttr {
    NodeAttr {
        id: id.to_remote_id(),
        kind: NodeKind::File,
        size,
        perm,
        nlink: 1,
        uid: 0,
        gid: 0,
        atime: mtime,
        mtime,
        ctime,
    }
}
