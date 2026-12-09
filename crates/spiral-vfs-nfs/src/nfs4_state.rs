use std::collections::HashMap;

use bytes::Bytes;
use nfs_rs::{WriteCommitted, WriteOutcome};
use spiral_vfs_fuse::{OpenHandle, ReadHandle, VfsError, VfsResult, WriteHandle};

use crate::handle::WRITE_VERF_MISMATCH_MSG;

pub const MAX_PENDING_WRITES_PER_HANDLE: usize = 1024;
const MAX_PARENT_HINTS: usize = 16_384;
pub const INITIAL_MOUNT_GEN: u64 = 1;
pub const RECONNECT_DIRTY_MSG: &str =
    "NFSv4 session reconnected before uncommitted writes were flushed";

#[derive(Clone)]
pub struct V4ReadEntry {
    pub fh: Bytes,
    pub open_gen: Option<u64>,
}

pub struct V4WriteTarget {
    pub fh: Bytes,
    pub open_gen: Option<u64>,
    pub sync_write: bool,
}

pub struct V4PendingCommit {
    pub fh: Bytes,
    pub batch: Vec<WriteOutcome>,
    pub end_seq: u64,
    pub mount_gen: u64,
}

pub struct V4ReleaseTarget {
    pub fh: Bytes,
    pub open_gen: Option<u64>,
    pub prior_error: Option<VfsError>,
}

struct V4WriteEntry {
    fh: Bytes,
    open_gen: Option<u64>,
    sync_write: bool,
    expected_verf: Option<[u8; 8]>,
    base_seq: u64,
    pending_writes: Vec<WriteOutcome>,
    verf_error: Option<VfsError>,
}

impl V4WriteEntry {
    const fn new(fh: Bytes, open_gen: Option<u64>, sync_write: bool) -> Self {
        Self {
            fh,
            open_gen,
            sync_write,
            expected_verf: None,
            base_seq: 0,
            pending_writes: Vec::new(),
            verf_error: None,
        }
    }

    fn flag_if_verifier_changed(&mut self, verf: [u8; 8]) {
        if self.verf_error.is_none()
            && !self.pending_writes.is_empty()
            && self.expected_verf.is_some_and(|expected| expected != verf)
        {
            self.verf_error = Some(VfsError::Io(WRITE_VERF_MISMATCH_MSG.to_owned()));
        }
    }

    fn clear_pending(&mut self) {
        let cleared = u64::try_from(self.pending_writes.len()).unwrap_or(u64::MAX);
        self.base_seq = self.base_seq.saturating_add(cleared);
        self.pending_writes.clear();
        self.expected_verf = None;
    }
}

pub struct Nfs4HandleTable {
    next_id: u64,
    current_gen: u64,
    reads: HashMap<ReadHandle, V4ReadEntry>,
    writes: HashMap<WriteHandle, V4WriteEntry>,
}

impl Default for Nfs4HandleTable {
    fn default() -> Self {
        Self {
            next_id: 0,
            current_gen: INITIAL_MOUNT_GEN,
            reads: HashMap::new(),
            writes: HashMap::new(),
        }
    }
}

impl Nfs4HandleTable {
    fn allocate_id(&mut self) -> VfsResult<u64> {
        let next = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| VfsError::Io("NFSv4 open handle table exhausted".to_owned()))?;
        self.next_id = next;
        Ok(next)
    }

    fn filter_open_gen(&self, open_gen: Option<u64>) -> (Option<u64>, bool) {
        match open_gen {
            Some(mount_gen) if mount_gen == self.current_gen => (Some(mount_gen), false),
            Some(_) => (None, true),
            None => (None, false),
        }
    }

    pub fn insert_read(
        &mut self,
        fh: Bytes,
        open_gen: Option<u64>,
    ) -> VfsResult<(ReadHandle, bool)> {
        let handle = ReadHandle(self.allocate_id()?);
        let (recorded_gen, stale_open) = self.filter_open_gen(open_gen);
        self.reads.insert(
            handle,
            V4ReadEntry {
                fh,
                open_gen: recorded_gen,
            },
        );
        Ok((handle, stale_open))
    }

    pub fn insert_write(
        &mut self,
        fh: Bytes,
        open_gen: Option<u64>,
        sync_write: bool,
    ) -> VfsResult<(WriteHandle, bool)> {
        let handle = WriteHandle(self.allocate_id()?);
        let (recorded_gen, stale_open) = self.filter_open_gen(open_gen);
        self.writes
            .insert(handle, V4WriteEntry::new(fh, recorded_gen, sync_write));
        Ok((handle, stale_open))
    }

    pub fn read_entry(&self, handle: ReadHandle) -> VfsResult<V4ReadEntry> {
        self.reads
            .get(&handle)
            .cloned()
            .ok_or_else(|| VfsError::InvalidInput("unknown NFSv4 read handle".to_owned()))
    }

    pub fn write_target(&self, handle: WriteHandle) -> VfsResult<V4WriteTarget> {
        let entry = self.write_entry(handle)?;
        if let Some(err) = &entry.verf_error {
            return Err(err.clone());
        }
        Ok(V4WriteTarget {
            fh: entry.fh.clone(),
            open_gen: entry.open_gen,
            sync_write: entry.sync_write,
        })
    }

    pub fn observe_server_verf(&mut self, verf: [u8; 8]) {
        for entry in self.writes.values_mut() {
            entry.flag_if_verifier_changed(verf);
        }
    }

    pub fn record_write(
        &mut self,
        handle: WriteHandle,
        write_gen: u64,
        outcome: WriteOutcome,
    ) -> VfsResult<bool> {
        let stale_session = write_gen != self.current_gen;
        if !stale_session && let Some(verf) = outcome.verifier {
            self.observe_server_verf(verf);
        }
        let entry = self.write_entry_mut(handle)?;
        if let Some(err) = &entry.verf_error {
            return Err(err.clone());
        }
        if outcome.committed != WriteCommitted::FileSync {
            if stale_session {
                let err = VfsError::Io(RECONNECT_DIRTY_MSG.to_owned());
                entry.verf_error = Some(err.clone());
                entry.clear_pending();
                return Err(err);
            }
            if let Some(verf) = outcome.verifier {
                entry.expected_verf.get_or_insert(verf);
            }
            entry.pending_writes.push(outcome);
        }
        Ok(entry.pending_writes.len() >= MAX_PENDING_WRITES_PER_HANDLE)
    }

    pub fn prepare_commit(
        &self,
        handle: WriteHandle,
        force: bool,
    ) -> VfsResult<Option<V4PendingCommit>> {
        let entry = self.write_entry(handle)?;
        if let Some(err) = &entry.verf_error {
            return Err(err.clone());
        }
        if !force && entry.pending_writes.is_empty() {
            return Ok(None);
        }
        let pending_len = u64::try_from(entry.pending_writes.len()).unwrap_or(u64::MAX);
        Ok(Some(V4PendingCommit {
            fh: entry.fh.clone(),
            batch: entry.pending_writes.clone(),
            end_seq: entry.base_seq.saturating_add(pending_len),
            mount_gen: self.current_gen,
        }))
    }

    pub fn complete_commit(
        &mut self,
        handle: WriteHandle,
        end_seq: u64,
        outcome: Result<(), VfsError>,
    ) -> VfsResult<()> {
        let entry = self.write_entry_mut(handle)?;
        match outcome {
            Ok(()) => {
                let drain_len = usize::try_from(end_seq.saturating_sub(entry.base_seq))
                    .unwrap_or(entry.pending_writes.len())
                    .min(entry.pending_writes.len());
                entry.pending_writes.drain(..drain_len);
                let drained_u64 = u64::try_from(drain_len).unwrap_or(u64::MAX);
                entry.base_seq = entry.base_seq.saturating_add(drained_u64);
                if entry.pending_writes.is_empty() {
                    entry.expected_verf = None;
                }
                entry.verf_error.clone().map_or(Ok(()), Err)
            }
            Err(err) => {
                entry.verf_error.get_or_insert_with(|| err.clone());
                Err(err)
            }
        }
    }

    pub fn mark_reconnected(&mut self, new_gen: u64) {
        self.current_gen = new_gen;
        for entry in self.reads.values_mut() {
            entry.open_gen = None;
        }
        for entry in self.writes.values_mut() {
            entry.open_gen = None;
            if !entry.pending_writes.is_empty() && entry.verf_error.is_none() {
                entry.verf_error = Some(VfsError::Io(RECONNECT_DIRTY_MSG.to_owned()));
                entry.clear_pending();
            }
        }
    }

    pub fn remove(&mut self, handle: OpenHandle) -> Option<V4ReleaseTarget> {
        match handle {
            OpenHandle::Read(read) => self.reads.remove(&read).map(|entry| V4ReleaseTarget {
                fh: entry.fh,
                open_gen: entry.open_gen,
                prior_error: None,
            }),
            OpenHandle::Write(write) => self.writes.remove(&write).map(|entry| V4ReleaseTarget {
                fh: entry.fh,
                open_gen: entry.open_gen,
                prior_error: entry.verf_error,
            }),
        }
    }

    fn write_entry(&self, handle: WriteHandle) -> VfsResult<&V4WriteEntry> {
        self.writes
            .get(&handle)
            .ok_or_else(|| VfsError::InvalidInput("unknown NFSv4 write handle".to_owned()))
    }

    fn write_entry_mut(&mut self, handle: WriteHandle) -> VfsResult<&mut V4WriteEntry> {
        self.writes
            .get_mut(&handle)
            .ok_or_else(|| VfsError::InvalidInput("unknown NFSv4 write handle".to_owned()))
    }
}

#[derive(Default)]
pub struct ParentHints {
    by_fh: HashMap<Bytes, (Bytes, Vec<u8>)>,
}

impl ParentHints {
    pub fn record(&mut self, fh: Bytes, parent: Bytes, name: &[u8]) {
        if !self.by_fh.contains_key(&fh) && self.by_fh.len() >= MAX_PARENT_HINTS {
            self.by_fh.clear();
        }
        self.by_fh.insert(fh, (parent, name.to_vec()));
    }

    pub fn get(&self, fh: &Bytes) -> Option<(Bytes, Vec<u8>)> {
        self.by_fh.get(fh).cloned()
    }

    pub fn remove_handle(&mut self, fh: &Bytes) {
        self.by_fh.remove(fh);
    }

    pub fn remove_entry(&mut self, parent: &Bytes, name: &[u8]) {
        self.by_fh
            .retain(|_, (entry_parent, entry_name)| entry_parent != parent || entry_name != name);
    }

    pub fn rename_entry(
        &mut self,
        old_parent: &Bytes,
        old_name: &[u8],
        new_parent: &Bytes,
        new_name: &[u8],
    ) {
        self.remove_entry(new_parent, new_name);
        for (entry_parent, entry_name) in self.by_fh.values_mut() {
            if entry_parent == old_parent && entry_name == old_name {
                *entry_parent = new_parent.clone();
                *entry_name = new_name.to_vec();
            }
        }
    }
}
