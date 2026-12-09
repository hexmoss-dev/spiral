use std::collections::HashMap;

use bytes::Bytes;
use nfs3_client::nfs3_types::nfs3::{NFS3_FHSIZE, nfs_fh3, stable_how, writeverf3};
use nfs3_client::nfs3_types::xdr_codec::BoundedOpaque;
use spiral_vfs_fuse::{OpenHandle, ReadHandle, RemoteId, VfsError, VfsResult, WriteHandle};

pub const HANDLE_TAG_V3: u8 = 3;
pub const HANDLE_TAG_V4: u8 = 4;
pub const NFS4_FHSIZE: usize = 128;

pub const WRITE_VERF_MISMATCH_MSG: &str =
    "NFS server write verifier changed before uncommitted writes were flushed";

pub fn encode_tagged_handle(tag: u8, max_len: usize, raw: &[u8]) -> VfsResult<RemoteId> {
    validate_handle_len(raw.len(), max_len)?;
    let mut tagged = Vec::with_capacity(1 + raw.len());
    tagged.push(tag);
    tagged.extend_from_slice(raw);
    Ok(RemoteId::from_bytes(tagged))
}

pub fn decode_tagged_handle(expected_tag: u8, max_len: usize, id: &RemoteId) -> VfsResult<&[u8]> {
    let Some((&tag, raw)) = id.as_bytes().split_first() else {
        return Err(VfsError::InvalidInput("empty NFS file handle".to_owned()));
    };
    if tag != expected_tag {
        return Err(VfsError::InvalidInput(format!(
            "unexpected NFS file handle tag {tag}; expected {expected_tag}"
        )));
    }
    validate_handle_len(raw.len(), max_len)?;
    Ok(raw)
}

pub fn encode_v4_handle(raw: &[u8]) -> VfsResult<RemoteId> {
    encode_tagged_handle(HANDLE_TAG_V4, NFS4_FHSIZE, raw)
}

pub fn decode_v4_handle(id: &RemoteId) -> VfsResult<Bytes> {
    decode_tagged_handle(HANDLE_TAG_V4, NFS4_FHSIZE, id).map(Bytes::copy_from_slice)
}

pub fn fh_to_remote_id(fh: &nfs_fh3) -> VfsResult<RemoteId> {
    encode_tagged_handle(HANDLE_TAG_V3, NFS3_FHSIZE, fh.data.as_ref())
}

pub fn remote_id_to_fh(id: &RemoteId) -> VfsResult<nfs_fh3> {
    let raw = decode_tagged_handle(HANDLE_TAG_V3, NFS3_FHSIZE, id)?;
    let bounded = BoundedOpaque::from_slice(raw)
        .map_err(|err| VfsError::InvalidInput(format!("invalid NFS file handle: {err}")))?
        .into_owned();
    Ok(nfs_fh3 { data: bounded })
}

fn validate_handle_len(len: usize, max_len: usize) -> VfsResult<()> {
    if len == 0 || len > max_len {
        return Err(VfsError::InvalidInput(format!(
            "NFS file handle length {len} is outside 1..={max_len}"
        )));
    }
    Ok(())
}

pub const fn stability_from_open_flags(flags: u32) -> stable_how {
    let signed = flags.cast_signed();
    if signed & libc::O_SYNC != 0 {
        stable_how::FILE_SYNC
    } else if signed & libc::O_DSYNC != 0 {
        stable_how::DATA_SYNC
    } else {
        stable_how::UNSTABLE
    }
}

pub struct WriteTarget {
    pub fh: nfs_fh3,
    pub stability: stable_how,
}

pub struct PendingCommit {
    pub fh: nfs_fh3,
    pub generation: u64,
}

struct WriteHandleState {
    fh: nfs_fh3,
    stability: stable_how,
    dirty_unstable: bool,
    expected_verf: Option<writeverf3>,
    write_gen: u64,
    verf_error: Option<VfsError>,
}

impl WriteHandleState {
    const fn new(fh: nfs_fh3, stability: stable_how) -> Self {
        Self {
            fh,
            stability,
            dirty_unstable: false,
            expected_verf: None,
            write_gen: 0,
            verf_error: None,
        }
    }

    fn flag_if_verifier_changed(&mut self, verf: writeverf3) {
        if self.verf_error.is_none()
            && self.dirty_unstable
            && self.expected_verf.is_some_and(|expected| expected != verf)
        {
            self.verf_error = Some(VfsError::Io(WRITE_VERF_MISMATCH_MSG.to_owned()));
        }
    }
}

#[derive(Default)]
pub struct HandleTable {
    next_id: u64,
    reads: HashMap<ReadHandle, nfs_fh3>,
    writes: HashMap<WriteHandle, WriteHandleState>,
}

impl HandleTable {
    fn allocate_id(&mut self) -> VfsResult<u64> {
        let next = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| VfsError::Io("NFS open handle table exhausted".to_owned()))?;
        self.next_id = next;
        Ok(next)
    }

    pub fn insert_read(&mut self, fh: nfs_fh3) -> VfsResult<ReadHandle> {
        let handle = ReadHandle(self.allocate_id()?);
        self.reads.insert(handle, fh);
        Ok(handle)
    }

    pub fn insert_write(&mut self, fh: nfs_fh3, stability: stable_how) -> VfsResult<WriteHandle> {
        let handle = WriteHandle(self.allocate_id()?);
        self.writes
            .insert(handle, WriteHandleState::new(fh, stability));
        Ok(handle)
    }

    pub fn read_fh(&self, handle: ReadHandle) -> VfsResult<nfs_fh3> {
        self.reads
            .get(&handle)
            .cloned()
            .ok_or_else(|| VfsError::InvalidInput("unknown NFS read handle".to_owned()))
    }

    pub fn write_target(&self, handle: WriteHandle) -> VfsResult<WriteTarget> {
        let state = self.write_state(handle)?;
        if let Some(err) = &state.verf_error {
            return Err(err.clone());
        }
        Ok(WriteTarget {
            fh: state.fh.clone(),
            stability: state.stability,
        })
    }

    pub fn observe_server_verf(&mut self, verf: writeverf3) {
        for state in self.writes.values_mut() {
            state.flag_if_verifier_changed(verf);
        }
    }

    pub fn record_write(
        &mut self,
        handle: WriteHandle,
        committed: stable_how,
        verf: writeverf3,
    ) -> VfsResult<()> {
        self.observe_server_verf(verf);
        let state = self.write_state_mut(handle)?;
        if let Some(err) = &state.verf_error {
            return Err(err.clone());
        }
        if committed == stable_how::UNSTABLE {
            state.dirty_unstable = true;
            state.expected_verf.get_or_insert(verf);
            state.write_gen = state.write_gen.wrapping_add(1);
        }
        Ok(())
    }

    pub fn prepare_commit(
        &self,
        handle: WriteHandle,
        force: bool,
    ) -> VfsResult<Option<PendingCommit>> {
        let state = self.write_state(handle)?;
        if let Some(err) = &state.verf_error {
            return Err(err.clone());
        }
        if !force && !state.dirty_unstable {
            return Ok(None);
        }
        Ok(Some(PendingCommit {
            fh: state.fh.clone(),
            generation: state.write_gen,
        }))
    }

    pub fn record_commit(
        &mut self,
        handle: WriteHandle,
        snapshot_gen: u64,
        verf: writeverf3,
    ) -> VfsResult<()> {
        self.observe_server_verf(verf);
        let state = self.write_state_mut(handle)?;
        if let Some(err) = &state.verf_error {
            state.dirty_unstable = false;
            state.expected_verf = None;
            return Err(err.clone());
        }
        if state.write_gen == snapshot_gen {
            state.dirty_unstable = false;
            state.expected_verf = None;
        }
        Ok(())
    }

    pub fn remove(&mut self, handle: OpenHandle) -> VfsResult<()> {
        match handle {
            OpenHandle::Read(read) => {
                self.reads.remove(&read);
                Ok(())
            }
            OpenHandle::Write(write) => self
                .writes
                .remove(&write)
                .and_then(|state| state.verf_error)
                .map_or(Ok(()), Err),
        }
    }

    fn write_state(&self, handle: WriteHandle) -> VfsResult<&WriteHandleState> {
        self.writes
            .get(&handle)
            .ok_or_else(|| VfsError::InvalidInput("unknown NFS write handle".to_owned()))
    }

    fn write_state_mut(&mut self, handle: WriteHandle) -> VfsResult<&mut WriteHandleState> {
        self.writes
            .get_mut(&handle)
            .ok_or_else(|| VfsError::InvalidInput("unknown NFS write handle".to_owned()))
    }
}
