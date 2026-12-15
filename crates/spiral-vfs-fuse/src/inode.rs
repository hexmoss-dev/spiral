use std::collections::HashMap;

use crate::backend::{NodeAttr, ReadHandle, RemoteId, WriteHandle};
use crate::error::{VfsError, VfsResult};

pub const ROOT_INO: u64 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeEntry {
    pub ino: u64,
    pub remote_id: RemoteId,
    pub parent: u64,
    pub name: String,
    pub lookups: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenFileState {
    pub inode: u64,
    pub readable: bool,
    pub read: Option<ReadHandle>,
    pub write: Option<WriteHandle>,
}

#[derive(Debug, Clone)]
pub(crate) struct DirSnapshotEntry {
    pub ino: u64,
    pub name: String,
    pub attr: NodeAttr,
    pub offset: i64,
}

pub struct InodeTable {
    next_ino: u64,
    next_fh: u64,
    next_dir_fh: u64,
    by_ino: HashMap<u64, NodeEntry>,
    by_remote: HashMap<RemoteId, u64>,
    by_parent_name: HashMap<(u64, String), u64>,
    open_files: HashMap<u64, OpenFileState>,
    open_dirs: HashMap<u64, Option<Vec<DirSnapshotEntry>>>,
}

impl InodeTable {
    pub fn new(root_id: RemoteId) -> Self {
        let mut by_ino = HashMap::new();
        let mut by_remote = HashMap::new();
        by_ino.insert(
            ROOT_INO,
            NodeEntry {
                ino: ROOT_INO,
                remote_id: root_id.clone(),
                parent: ROOT_INO,
                name: String::new(),
                lookups: 1,
            },
        );
        by_remote.insert(root_id, ROOT_INO);
        Self {
            next_ino: ROOT_INO + 1,
            next_fh: 1,
            next_dir_fh: 1,
            by_ino,
            by_remote,
            by_parent_name: HashMap::new(),
            open_files: HashMap::new(),
            open_dirs: HashMap::new(),
        }
    }

    pub fn get(&self, ino: u64) -> VfsResult<NodeEntry> {
        self.by_ino.get(&ino).cloned().ok_or(VfsError::Stale)
    }

    pub fn ino_for_remote(&self, id: &RemoteId) -> Option<u64> {
        self.by_remote.get(id).copied()
    }

    pub fn upsert(&mut self, parent: u64, name: &str, remote_id: RemoteId) -> VfsResult<u64> {
        if let Some(&existing_ino) = self.by_remote.get(&remote_id) {
            if let Some(entry) = self.by_ino.get_mut(&existing_ino) {
                if existing_ino != ROOT_INO && (entry.parent != parent || entry.name != name) {
                    self.by_parent_name
                        .remove(&(entry.parent, entry.name.clone()));
                    entry.parent = parent;
                    name.clone_into(&mut entry.name);
                }
                if existing_ino != ROOT_INO
                    && let Some(previous) = self
                        .by_parent_name
                        .insert((parent, name.to_owned()), existing_ino)
                    && previous != existing_ino
                {
                    self.detach_remote_index(previous);
                }
            }
            return Ok(existing_ino);
        }
        let ino = self.next_ino;
        self.next_ino = self
            .next_ino
            .checked_add(1)
            .ok_or_else(|| VfsError::Io("inode allocator exhausted".to_owned()))?;
        let owned_name = name.to_owned();
        if let Some(previous) = self
            .by_parent_name
            .insert((parent, owned_name.clone()), ino)
        {
            self.detach_remote_index(previous);
        }
        self.by_remote.insert(remote_id.clone(), ino);
        self.by_ino.insert(
            ino,
            NodeEntry {
                ino,
                remote_id,
                parent,
                name: owned_name,
                lookups: 0,
            },
        );
        Ok(ino)
    }

    pub fn inc_lookup(&mut self, ino: u64) {
        if ino == ROOT_INO {
            return;
        }
        if let Some(entry) = self.by_ino.get_mut(&ino) {
            entry.lookups = entry.lookups.saturating_add(1);
        }
    }

    /// Decrements kernel lookup references for `ino` and evicts it if no lookups or open file
    /// handles remain, returning its remote identifier for backend cleanup.
    pub fn forget(&mut self, ino: u64, nlookup: u64) -> Option<RemoteId> {
        if ino == ROOT_INO {
            return None;
        }
        if let Some(entry) = self.by_ino.get_mut(&ino) {
            entry.lookups = entry.lookups.saturating_sub(nlookup);
        }
        self.evict_if_unreferenced(ino)
    }

    /// Evicts `ino` if its kernel lookup count reached zero and no open file handles remain.
    pub fn evict_if_unreferenced(&mut self, ino: u64) -> Option<RemoteId> {
        if ino == ROOT_INO || self.open_files.values().any(|f| f.inode == ino) {
            return None;
        }
        if self.by_ino.get(&ino).is_none_or(|entry| entry.lookups > 0) {
            return None;
        }
        let entry = self.by_ino.remove(&ino)?;
        if self.by_remote.get(&entry.remote_id) == Some(&ino) {
            self.by_remote.remove(&entry.remote_id);
        }
        let key = (entry.parent, entry.name);
        if self.by_parent_name.get(&key) == Some(&ino) {
            self.by_parent_name.remove(&key);
        }
        Some(entry.remote_id)
    }

    /// Removes the directory link and reverse remote-ID index while retaining the inode entry
    /// so open handles stay mapped and inode numbers are never reused.
    pub fn remove_link(&mut self, parent: u64, name: &str) -> Option<u64> {
        let ino = self.by_parent_name.remove(&(parent, name.to_owned()))?;
        self.detach_remote_index(ino);
        Some(ino)
    }

    pub fn rename_link(
        &mut self,
        old_parent: u64,
        old_name: &str,
        new_parent: u64,
        new_name: &str,
    ) -> Option<u64> {
        let displaced = self.remove_link(new_parent, new_name);
        if let Some(moved_ino) = self
            .by_parent_name
            .remove(&(old_parent, old_name.to_owned()))
        {
            if let Some(entry) = self.by_ino.get_mut(&moved_ino) {
                entry.parent = new_parent;
                new_name.clone_into(&mut entry.name);
            }
            self.by_parent_name
                .insert((new_parent, new_name.to_owned()), moved_ino);
        }
        displaced
    }

    pub fn exchange_links(
        &mut self,
        first_parent: u64,
        first_name: &str,
        second_parent: u64,
        second_name: &str,
    ) {
        let first = self
            .by_parent_name
            .remove(&(first_parent, first_name.to_owned()));
        let second = self
            .by_parent_name
            .remove(&(second_parent, second_name.to_owned()));
        if let Some(ino) = first {
            if let Some(entry) = self.by_ino.get_mut(&ino) {
                entry.parent = second_parent;
                second_name.clone_into(&mut entry.name);
            }
            self.by_parent_name
                .insert((second_parent, second_name.to_owned()), ino);
        }
        if let Some(ino) = second {
            if let Some(entry) = self.by_ino.get_mut(&ino) {
                entry.parent = first_parent;
                first_name.clone_into(&mut entry.name);
            }
            self.by_parent_name
                .insert((first_parent, first_name.to_owned()), ino);
        }
    }

    fn detach_remote_index(&mut self, ino: u64) {
        if let Some(entry) = self.by_ino.get(&ino)
            && self.by_remote.get(&entry.remote_id) == Some(&ino)
        {
            self.by_remote.remove(&entry.remote_id);
        }
    }

    pub fn insert_file_handle(
        &mut self,
        inode: u64,
        readable: bool,
        read: Option<ReadHandle>,
        write: Option<WriteHandle>,
    ) -> u64 {
        let fh = self.next_fh;
        self.next_fh = self.next_fh.wrapping_add(1).max(1);
        self.open_files.insert(
            fh,
            OpenFileState {
                inode,
                readable,
                read,
                write,
            },
        );
        fh
    }

    pub fn file_handle(&self, fh: u64) -> VfsResult<OpenFileState> {
        self.open_files
            .get(&fh)
            .copied()
            .ok_or_else(|| VfsError::InvalidInput(format!("unknown file handle {fh}")))
    }

    /// Stores `read` if the slot has none yet, returning `Ok(None)` on install or `Ok(Some(existing))`
    /// when a concurrent reader already installed one.
    pub fn install_read_handle(
        &mut self,
        fh: u64,
        read: ReadHandle,
    ) -> VfsResult<Option<ReadHandle>> {
        let state = self
            .open_files
            .get_mut(&fh)
            .ok_or_else(|| VfsError::InvalidInput(format!("unknown file handle {fh}")))?;
        if let Some(existing) = state.read {
            return Ok(Some(existing));
        }
        state.read = Some(read);
        Ok(None)
    }

    pub fn remove_file_handle(&mut self, fh: u64) -> Option<OpenFileState> {
        self.open_files.remove(&fh)
    }

    pub(crate) fn insert_dir_handle(&mut self) -> u64 {
        let fh = self.next_dir_fh;
        self.next_dir_fh = self.next_dir_fh.wrapping_add(1).max(1);
        self.open_dirs.insert(fh, None);
        fh
    }

    pub(crate) fn set_dir_entries(&mut self, fh: u64, entries: Vec<DirSnapshotEntry>) {
        if let Some(slot) = self.open_dirs.get_mut(&fh) {
            *slot = Some(entries);
        }
    }

    pub(crate) fn dir_entries(&self, fh: u64) -> Option<Vec<DirSnapshotEntry>> {
        self.open_dirs.get(&fh).and_then(Clone::clone)
    }

    pub(crate) fn remove_dir_handle(&mut self, fh: u64) {
        self.open_dirs.remove(&fh);
    }
}
