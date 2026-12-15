use std::collections::HashMap;
use std::future::Future;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use async_trait::async_trait;
use bytes::Bytes;
use spiral_vfs_common::{AuthScope, Credentials, ExportEntry, PromptReply, PromptRequest};
use spiral_vfs_fuse::{
    BackendCapabilities, ConnectRequest, ConnectedBackend, DirEntry, FsStats, FuseConfig, NodeAttr,
    NodeKind, OpenHandle, PromptChannel, ReadHandle, RemoteId, SetAttr, SpoolConfig, SpoolFile,
    Timestamp, VfsBackend, VfsError, VfsResult, WorkerFactory, validate_entry_name,
};
use tokio::sync::Mutex as AsyncMutex;
use url::Url;

use crate::auth::AuthCredentials;
use crate::client::{DavClient, DavError, RequestBody, map_http_status};
use crate::path::{
    HrefRelation, base_url_from_remote, classify_href, decode_raw_path_segments, join_rel_path,
};
use crate::registry::PathRegistry;
use crate::tls::{CONNECT_TIMEOUT, PinnedCert, probe_peer_certificate};
use crate::xml::{
    DavResource, MAX_PROPFIND_BYTES, build_propfind_body, parse_multistatus, read_capped_body,
};

pub const MAX_AUTH_PROMPTS: usize = 3;

const STAT_BLOCK_SIZE: u32 = 4096;
const STAT_NAME_MAX: u32 = 255;
const READ_AHEAD_BYTES: u64 = 256 * 1024;
const MAX_UNRANGED_SKIP_BYTES: u64 = 64 * 1024 * 1024;
const TRANSFER_CHUNK_BYTES: usize = 64 * 1024;

#[async_trait]
pub trait DavPrompter: Send {
    async fn prompt(&mut self, request: PromptRequest) -> VfsResult<PromptReply>;
}

#[async_trait]
impl DavPrompter for &mut PromptChannel {
    async fn prompt(&mut self, request: PromptRequest) -> VfsResult<PromptReply> {
        PromptChannel::prompt(self, request)
            .await
            .map_err(|err| VfsError::Io(err.to_string()))
    }
}

#[async_trait]
impl<F, Fut> DavPrompter for F
where
    F: FnMut(PromptRequest) -> Fut + Send,
    Fut: Future<Output = VfsResult<PromptReply>> + Send,
{
    async fn prompt(&mut self, request: PromptRequest) -> VfsResult<PromptReply> {
        self(request).await
    }
}

pub struct DavFactory;

#[async_trait]
impl WorkerFactory for DavFactory {
    type Backend = DavBackend;

    async fn connect(
        &self,
        request: ConnectRequest,
        prompts: &mut PromptChannel,
    ) -> VfsResult<ConnectedBackend<Self::Backend>> {
        let backend = DavBackend::connect_with_prompt(request, prompts).await?;
        Ok(ConnectedBackend {
            backend,
            events: None,
            fuse_config: FuseConfig {
                flush_timeout: None,
                ..FuseConfig::default()
            },
        })
    }

    async fn list_exports(
        &self,
        _request: ConnectRequest,
        _prompts: &mut PromptChannel,
    ) -> VfsResult<Vec<ExportEntry>> {
        Err(VfsError::Unsupported)
    }
}

#[derive(Default)]
struct ReadAheadBuffer {
    start: u64,
    data: Vec<u8>,
    eof: bool,
    generation: u64,
}

impl ReadAheadBuffer {
    fn slice(&self, offset: u64, size: usize, generation: u64) -> Option<Bytes> {
        if self.generation != generation {
            return None;
        }
        let rel = offset.checked_sub(self.start)?;
        let start_idx = usize::try_from(rel).ok()?;
        if start_idx >= self.data.len() {
            return None;
        }
        let end_idx = start_idx.saturating_add(size);
        if end_idx > self.data.len() && !self.eof {
            return None;
        }
        Some(Bytes::copy_from_slice(
            &self.data[start_idx..end_idx.min(self.data.len())],
        ))
    }
}

struct ReadState {
    node_id: RemoteId,
    known_size: Option<u64>,
    cache: ReadAheadBuffer,
}

struct WriteState {
    node_id: RemoteId,
    spool: SpoolFile,
    dirty: bool,
    has_local_edits: bool,
    backed_by_remote_copy: bool,
    base_attr: NodeAttr,
}

struct ActiveWrite {
    handle: spiral_vfs_fuse::WriteHandle,
    node_id: RemoteId,
    state: Arc<AsyncMutex<WriteState>>,
}

struct OpenHandles {
    next_id: u64,
    reads: HashMap<ReadHandle, Arc<AsyncMutex<ReadState>>>,
    writes: Vec<ActiveWrite>,
}

impl OpenHandles {
    fn create() -> Self {
        Self {
            next_id: 1,
            reads: HashMap::new(),
            writes: Vec::new(),
        }
    }

    fn alloc_id(&mut self) -> VfsResult<u64> {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| VfsError::Io("open handle identifier space exhausted".to_owned()))?;
        Ok(id)
    }
}

pub struct DavBackend {
    client: DavClient,
    registry: PathRegistry,
    handles: Mutex<OpenHandles>,
    spool_dir: PathBuf,
    spool_config: SpoolConfig,
    propfind_limit: usize,
    write_generation: AtomicU64,
}

struct PropfindListing {
    self_resource: DavResource,
    children: Vec<(String, DavResource)>,
    has_non_self: bool,
}

impl DavBackend {
    fn from_connected(client: DavClient, spool_dir: PathBuf) -> Self {
        Self {
            client,
            registry: PathRegistry::create(),
            handles: Mutex::new(OpenHandles::create()),
            spool_dir,
            spool_config: SpoolConfig::default(),
            propfind_limit: MAX_PROPFIND_BYTES,
            write_generation: AtomicU64::new(0),
        }
    }

    fn current_write_generation(&self) -> u64 {
        self.write_generation.load(Ordering::Acquire)
    }

    fn bump_write_generation(&self) {
        self.write_generation.fetch_add(1, Ordering::Release);
    }

    fn insert_write_handle(&self, state: WriteState) -> VfsResult<spiral_vfs_fuse::WriteHandle> {
        let node_id = state.node_id.clone();
        let mut handles = self.lock_handles()?;
        let handle = spiral_vfs_fuse::WriteHandle(handles.alloc_id()?);
        handles.writes.push(ActiveWrite {
            handle,
            node_id,
            state: Arc::new(AsyncMutex::new(state)),
        });
        Ok(handle)
    }

    async fn stage_existing_file(
        &self,
        id: &RemoteId,
        path: &str,
        resource: &DavResource,
        truncate: bool,
    ) -> VfsResult<(NodeAttr, spiral_vfs_fuse::WriteHandle)> {
        if resource.kind == NodeKind::Directory {
            return Err(VfsError::IsDirectory);
        }
        let mut spool = SpoolFile::open(&self.spool_dir, self.spool_config)?;
        if !truncate && resource.size > 0 {
            spool = self.download_into_spool(path, spool).await?;
        }
        let attr = resource_to_attr(id.clone(), resource);
        let handle = self.insert_write_handle(WriteState {
            node_id: id.clone(),
            spool,
            dirty: truncate && resource.size > 0,
            has_local_edits: false,
            backed_by_remote_copy: false,
            base_attr: attr.clone(),
        })?;
        Ok((attr, handle))
    }

    /// Connects to a `WebDAV` or `WebDAVS` endpoint, resolving TLS pin and authentication challenges through `prompter`.
    pub async fn connect_with_prompt(
        request: ConnectRequest,
        mut prompter: impl DavPrompter,
    ) -> VfsResult<Self> {
        let (base_url, base_segments, https_only) = base_url_from_remote(&request.uri)?;
        let spool_dir = request
            .spool_dir
            .clone()
            .ok_or_else(|| VfsError::InvalidInput("missing spool directory".to_owned()))?;
        let mut username = initial_username(&request);
        let initial_creds = request.credentials.as_ref().and_then(to_auth_credentials);
        let mut client =
            DavClient::build(base_url, base_segments, https_only, initial_creds, None)?;
        let uri_text = request.uri.as_str().to_owned();
        let mut tls_prompted = false;
        let mut auth_prompts = 0_usize;
        loop {
            match propfind_resource(&client, "/", 0, MAX_PROPFIND_BYTES).await {
                Ok(listing) if listing.self_resource.kind == NodeKind::Directory => {
                    return Ok(Self::from_connected(client, spool_dir));
                }
                Ok(_) => return Err(VfsError::NotDirectory),
                Err(DavError::TlsCertificate { host, port, detail }) => {
                    client = handle_tls_prompt(
                        &client,
                        &uri_text,
                        &host,
                        port,
                        &detail,
                        &mut tls_prompted,
                        &mut prompter,
                    )
                    .await?;
                }
                Err(DavError::Unauthorized { realm }) => {
                    if auth_prompts >= MAX_AUTH_PROMPTS {
                        return Err(VfsError::PermissionDenied);
                    }
                    auth_prompts += 1;
                    let updated = request_credentials(
                        &uri_text,
                        realm.as_deref(),
                        &mut username,
                        &mut prompter,
                    )
                    .await?;
                    client.set_credentials(updated)?;
                }
                Err(DavError::Vfs(err)) => return Err(err),
            }
        }
    }

    #[must_use]
    pub const fn with_spool_config(mut self, config: SpoolConfig) -> Self {
        self.spool_config = config;
        self
    }

    #[must_use]
    pub const fn with_propfind_limit(mut self, limit: usize) -> Self {
        self.propfind_limit = limit;
        self
    }

    fn lock_handles(&self) -> VfsResult<std::sync::MutexGuard<'_, OpenHandles>> {
        self.handles
            .lock()
            .map_err(|_| VfsError::Io("open handle table lock poisoned".to_owned()))
    }

    fn active_write_for_node(
        &self,
        node_id: &RemoteId,
    ) -> VfsResult<Option<Arc<AsyncMutex<WriteState>>>> {
        let guard = self.lock_handles()?;
        Ok(guard
            .writes
            .iter()
            .rev()
            .find(|entry| &entry.node_id == node_id)
            .map(|entry| Arc::clone(&entry.state)))
    }

    fn read_state(&self, handle: ReadHandle) -> VfsResult<Arc<AsyncMutex<ReadState>>> {
        self.lock_handles()?
            .reads
            .get(&handle)
            .cloned()
            .ok_or_else(|| VfsError::InvalidInput(format!("unknown read handle {}", handle.0)))
    }

    fn write_state(
        &self,
        handle: spiral_vfs_fuse::WriteHandle,
    ) -> VfsResult<Arc<AsyncMutex<WriteState>>> {
        self.lock_handles()?
            .writes
            .iter()
            .find(|entry| entry.handle == handle)
            .map(|entry| Arc::clone(&entry.state))
            .ok_or_else(|| VfsError::InvalidInput(format!("unknown write handle {}", handle.0)))
    }

    async fn stat_path(&self, rel_path: &str) -> VfsResult<DavResource> {
        propfind_resource(&self.client, rel_path, 0, self.propfind_limit)
            .await
            .map(|listing| listing.self_resource)
            .map_err(DavError::into_vfs)
    }

    async fn download_into_spool(&self, rel_path: &str, spool: SpoolFile) -> VfsResult<SpoolFile> {
        let url = self.client.request_url(rel_path, false)?;
        let headers = vec![("Accept-Encoding".to_owned(), "identity".to_owned())];
        self.client
            .run_blocking(move |client| {
                let mut raw = client.send_blocking("GET", &url, &headers, RequestBody::Empty)?;
                let status = raw.response.status().as_u16();
                if !(200..300).contains(&status) {
                    return Err(DavError::Vfs(map_http_status(status, "GET")));
                }
                stream_reader_to_spool(raw.response.body_mut().as_reader(), spool)
                    .map_err(DavError::Vfs)
            })
            .await
            .map_err(DavError::into_vfs)
    }

    async fn materialize_remote_copy(&self, state: &mut WriteState) -> VfsResult<()> {
        if !state.backed_by_remote_copy {
            return Ok(());
        }
        let path = self.registry.path_for_id(&state.node_id)?;
        let fresh = SpoolFile::open(&self.spool_dir, self.spool_config)?;
        state.spool = self.download_into_spool(&path, fresh).await?;
        state.backed_by_remote_copy = false;
        Ok(())
    }

    async fn upload_spool(&self, rel_path: &str, spool: &SpoolFile) -> VfsResult<u64> {
        struct CancelOnDrop {
            flag: Arc<AtomicBool>,
            armed: bool,
        }
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                if self.armed {
                    self.flag.store(true, Ordering::Release);
                }
            }
        }

        let len = spool.len();
        let file = spool.reader()?;
        let url = self.client.request_url(rel_path, false)?;
        let cancel = Arc::new(AtomicBool::new(false));
        let mut guard = CancelOnDrop {
            flag: Arc::clone(&cancel),
            armed: true,
        };
        let result = self
            .client
            .run_blocking(move |client| {
                let raw = client.send_blocking(
                    "PUT",
                    &url,
                    &[],
                    RequestBody::File { file, len, cancel },
                )?;
                let status = raw.response.status().as_u16();
                if !(200..300).contains(&status) {
                    return Err(DavError::Vfs(map_http_status(status, "PUT")));
                }
                Ok(len)
            })
            .await
            .map_err(DavError::into_vfs);
        guard.armed = false;
        result
    }

    async fn send_transfer_method(
        &self,
        method: &'static str,
        source_path: &str,
        dest_path: &str,
        is_dir: bool,
        overwrite: bool,
    ) -> VfsResult<()> {
        let source_url = self.client.request_url(source_path, is_dir)?;
        let dest_url = self.client.request_url(dest_path, is_dir)?;
        let headers = vec![
            ("Destination".to_owned(), dest_url.to_string()),
            (
                "Overwrite".to_owned(),
                if overwrite { "T" } else { "F" }.to_owned(),
            ),
        ];
        self.client
            .run_blocking(move |client| {
                let raw =
                    client.send_blocking(method, &source_url, &headers, RequestBody::Empty)?;
                let status = raw.response.status().as_u16();
                if !(200..300).contains(&status) {
                    return Err(DavError::Vfs(map_http_status(status, method)));
                }
                Ok(())
            })
            .await
            .map_err(DavError::into_vfs)
    }
    async fn delete_remote(&self, rel_path: &str, trailing_slash: bool) -> VfsResult<()> {
        let url = self.client.request_url(rel_path, trailing_slash)?;
        self.client
            .run_blocking(move |client| {
                let raw = client.send_blocking("DELETE", &url, &[], RequestBody::Empty)?;
                let status = raw.response.status().as_u16();
                if !(200..300).contains(&status) {
                    return Err(DavError::Vfs(map_http_status(status, "DELETE")));
                }
                Ok(())
            })
            .await
            .map_err(DavError::into_vfs)?;
        self.registry.remove_subtree(rel_path)
    }
}

#[async_trait]
impl VfsBackend for DavBackend {
    fn root_id(&self) -> RemoteId {
        RemoteId::root()
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            can_copy_range: true,
            has_random_write: false,
            has_xattrs: false,
            is_read_only: false,
        }
    }

    async fn statfs(&self) -> VfsResult<FsStats> {
        let root = self.stat_path("/").await?;
        let block = u64::from(STAT_BLOCK_SIZE);
        let bavail = root.quota_available.map_or(0, |avail| avail / block);
        let used_blocks = root.quota_used.map_or(0, |used| used.div_ceil(block));
        Ok(FsStats {
            blocks: used_blocks.saturating_add(bavail),
            bfree: bavail,
            bavail,
            files: 0,
            ffree: 0,
            bsize: STAT_BLOCK_SIZE,
            namelen: STAT_NAME_MAX,
            frsize: STAT_BLOCK_SIZE,
        })
    }

    async fn lookup(&self, parent: &RemoteId, name: &str) -> VfsResult<NodeAttr> {
        let parent_path = self.registry.path_for_id(parent)?;
        let child_path = join_rel_path(&parent_path, name)?;
        let resource = self.stat_path(&child_path).await?;
        let id = self.registry.id_for_path(&child_path)?;
        Ok(resource_to_attr(id, &resource))
    }

    async fn getattr(&self, id: &RemoteId) -> VfsResult<NodeAttr> {
        if let Some(write_arc) = self.active_write_for_node(id)? {
            let state = write_arc.lock().await;
            let mut attr = state.base_attr.clone();
            if !state.backed_by_remote_copy {
                attr.size = state.spool.len();
            }
            return Ok(attr);
        }
        let path = self.registry.path_for_id(id)?;
        let resource = self.stat_path(&path).await?;
        Ok(resource_to_attr(id.clone(), &resource))
    }

    fn forget_node(&self, id: &RemoteId) {
        self.registry.forget_id(id);
    }

    async fn readdir(&self, id: &RemoteId) -> VfsResult<Vec<DirEntry>> {
        let dir_path = self.registry.path_for_id(id)?;
        let listing = propfind_resource(&self.client, &dir_path, 1, self.propfind_limit)
            .await
            .map_err(DavError::into_vfs)?;
        if listing.self_resource.kind != NodeKind::Directory {
            return Err(VfsError::NotDirectory);
        }
        let mut entries = Vec::with_capacity(listing.children.len());
        for (name, resource) in listing.children {
            let child_path = join_rel_path(&dir_path, &name)?;
            let child_id = self.registry.id_for_path(&child_path)?;
            entries.push(DirEntry {
                name,
                attr: resource_to_attr(child_id, &resource),
            });
        }
        Ok(entries)
    }

    async fn open_read(&self, id: &RemoteId) -> VfsResult<ReadHandle> {
        let known_size = if let Some(write_arc) = self.active_write_for_node(id)? {
            let state = write_arc.lock().await;
            Some(if state.backed_by_remote_copy {
                state.base_attr.size
            } else {
                state.spool.len()
            })
        } else {
            let path = self.registry.path_for_id(id)?;
            let resource = self.stat_path(&path).await?;
            if resource.kind == NodeKind::Directory {
                return Err(VfsError::IsDirectory);
            }
            Some(resource.size)
        };
        let mut handles = self.lock_handles()?;
        let handle = ReadHandle(handles.alloc_id()?);
        handles.reads.insert(
            handle,
            Arc::new(AsyncMutex::new(ReadState {
                node_id: id.clone(),
                known_size,
                cache: ReadAheadBuffer {
                    generation: self.current_write_generation(),
                    ..ReadAheadBuffer::default()
                },
            })),
        );
        Ok(handle)
    }

    async fn read(&self, handle: ReadHandle, offset: u64, size: u32) -> VfsResult<Bytes> {
        let requested = usize::try_from(size).unwrap_or(usize::MAX);
        if requested == 0 {
            return Ok(Bytes::new());
        }
        let read_arc = self.read_state(handle)?;
        let mut read_state = read_arc.lock().await;
        if let Some(write_arc) = self.active_write_for_node(&read_state.node_id)? {
            let write_state = write_arc.lock().await;
            if !write_state.backed_by_remote_copy {
                return write_state
                    .spool
                    .read_at(offset, requested)
                    .map(Bytes::from);
            }
        }
        let generation = self.current_write_generation();
        if let Some(cached) = read_state.cache.slice(offset, requested, generation) {
            return Ok(cached);
        }
        if read_state.cache.generation != generation {
            read_state.known_size = None;
        }
        let path = self.registry.path_for_id(&read_state.node_id)?;
        let url = self.client.request_url(&path, false)?;
        let fetch_len = u64::from(size).max(READ_AHEAD_BYTES);
        let end = compute_range_end(offset, fetch_len, read_state.known_size);
        let fetched = self
            .client
            .run_blocking(move |client| fetch_range(client, &url, offset, end, fetch_len))
            .await
            .map_err(DavError::into_vfs)?;
        if let Some(total) = fetched.total_size {
            read_state.known_size = Some(total);
        }
        let returned_len = requested.min(fetched.data.len());
        let reply = Bytes::copy_from_slice(&fetched.data[..returned_len]);
        read_state.cache = ReadAheadBuffer {
            start: fetched.start,
            data: fetched.data,
            eof: fetched.eof,
            generation,
        };
        Ok(reply)
    }

    async fn open_write(
        &self,
        id: &RemoteId,
        flags: u32,
    ) -> VfsResult<spiral_vfs_fuse::WriteHandle> {
        let path = self.registry.path_for_id(id)?;
        let resource = self.stat_path(&path).await?;
        let truncate = (flags.cast_signed() & libc::O_TRUNC) != 0;
        let (_, handle) = self
            .stage_existing_file(id, &path, &resource, truncate)
            .await?;
        Ok(handle)
    }

    async fn write(
        &self,
        handle: spiral_vfs_fuse::WriteHandle,
        offset: u64,
        data: Bytes,
    ) -> VfsResult<u32> {
        let write_arc = self.write_state(handle)?;
        let mut state = write_arc.lock().await;
        self.materialize_remote_copy(&mut state).await?;
        let written = state.spool.write_at(offset, &data)?;
        state.dirty = true;
        state.has_local_edits = true;
        u32::try_from(written)
            .map_err(|_| VfsError::InvalidInput("write length overflow".to_owned()))
    }

    async fn flush(&self, handle: spiral_vfs_fuse::WriteHandle) -> VfsResult<()> {
        let write_arc = self.write_state(handle)?;
        let mut state = write_arc.lock().await;
        if !state.dirty {
            return Ok(());
        }
        let path = self.registry.path_for_id(&state.node_id)?;
        let uploaded = self.upload_spool(&path, &state.spool).await?;
        state.dirty = false;
        state.base_attr.size = uploaded;
        state.base_attr.mtime = Timestamp::from(SystemTime::now());
        self.bump_write_generation();
        Ok(())
    }

    async fn fsync(&self, handle: spiral_vfs_fuse::WriteHandle, _datasync: bool) -> VfsResult<()> {
        self.flush(handle).await
    }

    async fn release(&self, handle: OpenHandle) -> VfsResult<()> {
        let mut handles = self.lock_handles()?;
        match handle {
            OpenHandle::Read(read) => {
                handles.reads.remove(&read);
            }
            OpenHandle::Write(write) => {
                handles.writes.retain(|entry| entry.handle != write);
            }
        }
        Ok(())
    }

    async fn create(
        &self,
        parent: &RemoteId,
        name: &str,
        _mode: u32,
        flags: u32,
    ) -> VfsResult<(NodeAttr, spiral_vfs_fuse::WriteHandle)> {
        let parent_path = self.registry.path_for_id(parent)?;
        let child_path = join_rel_path(&parent_path, name)?;
        let exclusive = (flags.cast_signed() & libc::O_EXCL) != 0;
        let truncate = (flags.cast_signed() & libc::O_TRUNC) != 0;
        if exclusive
            && let Some(existing) = self.registry.existing_id(&child_path)?
            && self.active_write_for_node(&existing)?.is_some()
        {
            return Err(VfsError::AlreadyExists);
        }
        if exclusive || !truncate {
            match self.stat_path(&child_path).await {
                Ok(_) if exclusive => return Err(VfsError::AlreadyExists),
                Ok(resource) => {
                    let id = self.registry.id_for_path(&child_path)?;
                    return self
                        .stage_existing_file(&id, &child_path, &resource, false)
                        .await;
                }
                Err(VfsError::NotFound) => {}
                Err(err) => return Err(err),
            }
        }
        let spool = SpoolFile::open(&self.spool_dir, self.spool_config)?;
        let id = self.registry.id_for_path(&child_path)?;
        let now = Timestamp::from(SystemTime::now());
        let attr = NodeAttr {
            id: id.clone(),
            kind: NodeKind::File,
            size: 0,
            perm: 0o644,
            nlink: 1,
            uid: 0,
            gid: 0,
            atime: now,
            mtime: now,
            ctime: now,
        };
        let handle = self.insert_write_handle(WriteState {
            node_id: id,
            spool,
            dirty: true,
            has_local_edits: false,
            backed_by_remote_copy: false,
            base_attr: attr.clone(),
        })?;
        Ok((attr, handle))
    }

    async fn setattr(&self, id: &RemoteId, attr: SetAttr) -> VfsResult<NodeAttr> {
        let Some(target_len) = attr.size else {
            return self.getattr(id).await;
        };
        if let Some(write_arc) = self.active_write_for_node(id)? {
            let mut state = write_arc.lock().await;
            if target_len == 0 {
                state.backed_by_remote_copy = false;
            } else {
                self.materialize_remote_copy(&mut state).await?;
            }
            state.spool.truncate(target_len)?;
            state.dirty = true;
            state.has_local_edits = true;
            let mut updated = state.base_attr.clone();
            updated.size = target_len;
            return Ok(updated);
        }
        let path = self.registry.path_for_id(id)?;
        let resource = self.stat_path(&path).await?;
        if resource.kind == NodeKind::Directory {
            return Err(VfsError::IsDirectory);
        }
        let mut spool = SpoolFile::open(&self.spool_dir, self.spool_config)?;
        if target_len > 0 && resource.size > 0 {
            spool = self.download_into_spool(&path, spool).await?;
        }
        spool.truncate(target_len)?;
        self.upload_spool(&path, &spool).await?;
        self.bump_write_generation();
        let mut updated = resource_to_attr(id.clone(), &resource);
        updated.size = target_len;
        updated.mtime = Timestamp::from(SystemTime::now());
        Ok(updated)
    }

    async fn unlink(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        let parent_path = self.registry.path_for_id(parent)?;
        let child_path = join_rel_path(&parent_path, name)?;
        let resource = self.stat_path(&child_path).await?;
        if resource.kind == NodeKind::Directory {
            return Err(VfsError::IsDirectory);
        }
        self.delete_remote(&child_path, false).await
    }

    async fn mkdir(&self, parent: &RemoteId, name: &str, _mode: u32) -> VfsResult<NodeAttr> {
        let parent_path = self.registry.path_for_id(parent)?;
        let child_path = join_rel_path(&parent_path, name)?;
        let url = self.client.request_url(&child_path, true)?;
        self.client
            .run_blocking(move |client| {
                let raw = client.send_blocking("MKCOL", &url, &[], RequestBody::Empty)?;
                let status = raw.response.status().as_u16();
                if status == 405 {
                    return Err(DavError::Vfs(VfsError::AlreadyExists));
                }
                if !(200..300).contains(&status) {
                    return Err(DavError::Vfs(map_http_status(status, "MKCOL")));
                }
                Ok(())
            })
            .await
            .map_err(DavError::into_vfs)?;
        let id = self.registry.id_for_path(&child_path)?;
        let resource = self.stat_path(&child_path).await?;
        Ok(resource_to_attr(id, &resource))
    }

    async fn rmdir(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        let parent_path = self.registry.path_for_id(parent)?;
        let child_path = join_rel_path(&parent_path, name)?;
        let listing = propfind_resource(&self.client, &child_path, 1, self.propfind_limit)
            .await
            .map_err(DavError::into_vfs)?;
        if listing.self_resource.kind != NodeKind::Directory {
            return Err(VfsError::NotDirectory);
        }
        // Reject even when a server lists entries whose names were filtered out.
        if listing.has_non_self {
            return Err(VfsError::DirectoryNotEmpty);
        }
        self.delete_remote(&child_path, true).await
    }

    async fn rename(
        &self,
        old_parent: &RemoteId,
        old_name: &str,
        new_parent: &RemoteId,
        new_name: &str,
        flags: u32,
    ) -> VfsResult<()> {
        if flags & !libc::RENAME_NOREPLACE != 0 {
            return Err(VfsError::Unsupported);
        }
        let source_parent = self.registry.path_for_id(old_parent)?;
        let dest_parent = self.registry.path_for_id(new_parent)?;
        let source_path = join_rel_path(&source_parent, old_name)?;
        let dest_path = join_rel_path(&dest_parent, new_name)?;
        let overwrite = (flags & libc::RENAME_NOREPLACE) == 0;
        let resource = self.stat_path(&source_path).await?;
        if source_path == dest_path {
            return if overwrite {
                Ok(())
            } else {
                Err(VfsError::AlreadyExists)
            };
        }
        let is_dir = resource.kind == NodeKind::Directory;
        self.send_transfer_method("MOVE", &source_path, &dest_path, is_dir, overwrite)
            .await?;
        self.registry.rename_subtree(&source_path, &dest_path)
    }

    async fn copy_file_range(
        &self,
        src: ReadHandle,
        src_off: u64,
        dst: spiral_vfs_fuse::WriteHandle,
        dst_off: u64,
        len: u64,
    ) -> VfsResult<u64> {
        if src_off != 0 || dst_off != 0 {
            return Err(VfsError::Unsupported);
        }
        let src_node_id = self.read_state(src)?.lock().await.node_id.clone();
        if let Some(src_write) = self.active_write_for_node(&src_node_id)?
            && src_write.lock().await.dirty
        {
            return Err(VfsError::Unsupported);
        }
        let src_path = self.registry.path_for_id(&src_node_id)?;
        let src_resource = self.stat_path(&src_path).await?;
        if src_resource.kind == NodeKind::Directory {
            return Err(VfsError::IsDirectory);
        }
        if len != src_resource.size {
            return Err(VfsError::Unsupported);
        }
        let dst_arc = self.write_state(dst)?;
        let mut dst_state = dst_arc.lock().await;
        if dst_state.has_local_edits {
            return Err(VfsError::Unsupported);
        }
        let dst_path = self.registry.path_for_id(&dst_state.node_id)?;
        if src_path == dst_path {
            return Err(VfsError::Unsupported);
        }
        self.send_transfer_method("COPY", &src_path, &dst_path, false, true)
            .await?;
        dst_state.dirty = false;
        dst_state.backed_by_remote_copy = true;
        dst_state.base_attr.size = src_resource.size;
        dst_state.base_attr.mtime = Timestamp::from(SystemTime::now());
        self.bump_write_generation();
        Ok(src_resource.size)
    }
}

async fn handle_tls_prompt(
    client: &DavClient,
    uri_text: &str,
    host: &str,
    port: u16,
    detail: &str,
    tls_prompted: &mut bool,
    prompter: &mut impl DavPrompter,
) -> VfsResult<DavClient> {
    let (origin_host, origin_port) = client.base_host_port();
    if *tls_prompted || host != origin_host || port != origin_port {
        return Err(VfsError::Io(format!(
            "TLS certificate verification failed for {host}:{port}: {detail}"
        )));
    }
    *tls_prompted = true;
    let probe_host = host.to_owned();
    let probed = tokio::task::spawn_blocking(move || {
        probe_peer_certificate(&probe_host, port, CONNECT_TIMEOUT)
    })
    .await
    .map_err(|err| VfsError::Io(format!("TLS certificate probe failed: {err}")))?;
    let Some(cert) = probed else {
        return Err(VfsError::Io(format!(
            "TLS certificate verification failed for {host}:{port}: {detail}"
        )));
    };
    let reply = prompter
        .prompt(PromptRequest::TlsCertificate {
            uri: uri_text.to_owned(),
            host: host.to_owned(),
            port,
            subject: host.to_owned(),
            issuer: "unverified certificate".to_owned(),
            sha256_fingerprint: cert.fingerprint,
            reason: detail.to_owned(),
        })
        .await?;
    match reply {
        PromptReply::Accept { .. } => client.with_pinned_cert(PinnedCert {
            host: host.to_owned(),
            port,
            sha256: cert.sha256,
        }),
        PromptReply::Retry => Ok(client.clone()),
        PromptReply::Cancel => Err(VfsError::Canceled),
        PromptReply::Credentials { .. } => Err(VfsError::PermissionDenied),
    }
}

async fn request_credentials(
    uri_text: &str,
    realm: Option<&str>,
    username: &mut String,
    prompter: &mut impl DavPrompter,
) -> VfsResult<Option<AuthCredentials>> {
    let message = match realm {
        Some(realm) => format!("Authentication required for {realm}"),
        None => "Authentication required".to_owned(),
    };
    let mut reply = prompter
        .prompt(PromptRequest::Credentials {
            uri: uri_text.to_owned(),
            message,
            username: username.clone(),
            domain: String::new(),
            allow_anonymous: true,
            show_domain: false,
            default_scope: AuthScope::Session,
        })
        .await?;
    match &mut reply {
        PromptReply::Credentials {
            username: reply_user,
            password,
            anonymous,
            ..
        } => {
            if !reply_user.is_empty() {
                username.clone_from(reply_user);
            }
            if *anonymous {
                Ok(None)
            } else {
                Ok(Some(AuthCredentials {
                    username: std::mem::take(reply_user),
                    password: std::mem::take(password),
                }))
            }
        }
        PromptReply::Cancel => Err(VfsError::Canceled),
        PromptReply::Retry => Ok(None),
        PromptReply::Accept { .. } => Err(VfsError::PermissionDenied),
    }
}

fn initial_username(request: &ConnectRequest) -> String {
    if let Some(creds) = &request.credentials
        && !creds.username.is_empty()
    {
        return creds.username.clone();
    }
    request.uri.username().unwrap_or_default().to_owned()
}

fn to_auth_credentials(creds: &Credentials) -> Option<AuthCredentials> {
    if creds.anonymous {
        return None;
    }
    Some(AuthCredentials {
        username: creds.username.clone(),
        password: creds.password.clone(),
    })
}

async fn propfind_resource(
    client: &DavClient,
    rel_path: &str,
    depth: u8,
    body_limit: usize,
) -> Result<PropfindListing, DavError> {
    let trailing_slash = rel_path == "/" || depth == 1;
    let url = client.request_url(rel_path, trailing_slash)?;
    let xml_body = build_propfind_body()?;
    let headers = vec![
        ("Depth".to_owned(), depth.to_string()),
        (
            "Content-Type".to_owned(),
            "application/xml; charset=utf-8".to_owned(),
        ),
    ];
    let (final_url, resources) = client
        .run_blocking(move |dav| {
            let mut raw =
                dav.send_blocking("PROPFIND", &url, &headers, RequestBody::Bytes(xml_body))?;
            let status = raw.response.status().as_u16();
            if status != 207 && !(200..300).contains(&status) {
                return Err(DavError::Vfs(map_http_status(status, "PROPFIND")));
            }
            let bytes = read_capped_body(raw.response.body_mut().as_reader(), body_limit)?;
            let parsed = parse_multistatus(&bytes)?;
            Ok((raw.final_url, parsed))
        })
        .await?;
    build_propfind_listing(&final_url, resources).map_err(DavError::Vfs)
}

fn build_propfind_listing(
    final_url: &Url,
    resources: Vec<DavResource>,
) -> VfsResult<PropfindListing> {
    let requested_segments = decode_raw_path_segments(final_url.path())
        .ok_or_else(|| VfsError::Io("invalid canonical WebDAV response path".to_owned()))?;
    let mut self_resource = None;
    let mut children = Vec::new();
    let mut has_non_self = false;
    for resource in resources {
        match classify_href(&resource.href, final_url, &requested_segments) {
            HrefRelation::SelfEntry => {
                if self_resource.is_none() {
                    self_resource = Some(resource);
                }
            }
            HrefRelation::Child(name) => {
                has_non_self = true;
                if validate_entry_name(&name).is_ok() {
                    children.push((name, resource));
                }
            }
            HrefRelation::Other => {
                has_non_self = true;
            }
        }
    }
    let self_resource = self_resource.ok_or(VfsError::NotFound)?;
    Ok(PropfindListing {
        self_resource,
        children,
        has_non_self,
    })
}

struct FetchedRange {
    start: u64,
    data: Vec<u8>,
    total_size: Option<u64>,
    eof: bool,
}

fn compute_range_end(offset: u64, fetch_len: u64, known_size: Option<u64>) -> u64 {
    let raw_end = offset.saturating_add(fetch_len).saturating_sub(1);
    match known_size {
        Some(total) if offset < total => raw_end.min(total - 1),
        _ => raw_end,
    }
}

fn compute_eof(start: u64, read_len: usize, fetch_len: u64, total_size: Option<u64>) -> bool {
    let received = read_len as u64;
    match total_size {
        Some(total) => start.saturating_add(received) >= total,
        None => received < fetch_len,
    }
}

fn fetch_range(
    client: &DavClient,
    url: &Url,
    offset: u64,
    end: u64,
    fetch_len: u64,
) -> Result<FetchedRange, DavError> {
    let headers = vec![
        ("Range".to_owned(), format!("bytes={offset}-{end}")),
        ("Accept-Encoding".to_owned(), "identity".to_owned()),
    ];
    let mut raw = client.send_blocking("GET", url, &headers, RequestBody::Empty)?;
    match raw.response.status().as_u16() {
        416 => Ok(FetchedRange {
            start: offset,
            data: Vec::new(),
            total_size: None,
            eof: true,
        }),
        206 => {
            let header = raw
                .response
                .headers()
                .get("content-range")
                .and_then(|value| value.to_str().ok());
            let (start, total_size) = parse_content_range(header, offset)?;
            read_bounded_window(
                &mut raw.response,
                offset - start,
                offset,
                fetch_len,
                total_size,
            )
        }
        200 => {
            let total_size = raw
                .response
                .headers()
                .get("content-length")
                .and_then(|value| value.to_str().ok())
                .and_then(|text| text.trim().parse::<u64>().ok());
            read_bounded_window(&mut raw.response, offset, offset, fetch_len, total_size)
        }
        status => Err(DavError::Vfs(map_http_status(status, "GET"))),
    }
}

fn read_bounded_window(
    response: &mut ureq::http::Response<ureq::Body>,
    skip: u64,
    offset: u64,
    fetch_len: u64,
    total_size: Option<u64>,
) -> Result<FetchedRange, DavError> {
    let mut reader = response.body_mut().as_reader();
    if !skip_bounded(&mut reader, skip, MAX_UNRANGED_SKIP_BYTES)? {
        return Ok(FetchedRange {
            start: offset,
            data: Vec::new(),
            total_size,
            eof: true,
        });
    }
    let data = read_up_to(reader, fetch_len)?;
    let eof = compute_eof(offset, data.len(), fetch_len, total_size);
    Ok(FetchedRange {
        start: offset,
        data,
        total_size,
        eof,
    })
}

fn parse_content_range(
    header: Option<&str>,
    requested_offset: u64,
) -> Result<(u64, Option<u64>), DavError> {
    let Some(header) = header else {
        return Ok((requested_offset, None));
    };
    let rest = header.trim().strip_prefix("bytes ").ok_or_else(|| {
        DavError::Vfs(VfsError::Io(format!("unsupported Content-Range: {header}")))
    })?;
    let (range_part, total_part) = rest
        .split_once('/')
        .ok_or_else(|| DavError::Vfs(VfsError::Io(format!("malformed Content-Range: {header}"))))?;
    let (start_text, _) = range_part
        .split_once('-')
        .ok_or_else(|| DavError::Vfs(VfsError::Io(format!("malformed Content-Range: {header}"))))?;
    let start = start_text
        .trim()
        .parse::<u64>()
        .map_err(|_| DavError::Vfs(VfsError::Io(format!("malformed Content-Range: {header}"))))?;
    if start > requested_offset {
        return Err(DavError::Vfs(VfsError::Io(format!(
            "Content-Range starts at {start}, past requested offset {requested_offset}"
        ))));
    }
    let total = match total_part.trim() {
        "*" => None,
        digits => digits.parse::<u64>().ok(),
    };
    Ok((start, total))
}

fn skip_bounded(reader: &mut impl Read, mut remaining: u64, limit: u64) -> Result<bool, DavError> {
    if remaining > limit {
        return Err(DavError::Vfs(VfsError::Unsupported));
    }
    let mut discard = [0_u8; 16 * 1024];
    while remaining > 0 {
        let step = usize::try_from(remaining).map_or(discard.len(), |rem| rem.min(discard.len()));
        let count = reader.read(&mut discard[..step]).map_err(|err| {
            DavError::Vfs(VfsError::Io(format!("failed skipping GET response: {err}")))
        })?;
        if count == 0 {
            return Ok(false);
        }
        remaining -= count as u64;
    }
    Ok(true)
}

fn read_up_to(reader: impl Read, limit: u64) -> Result<Vec<u8>, DavError> {
    let mut data = Vec::new();
    reader.take(limit).read_to_end(&mut data).map_err(|err| {
        DavError::Vfs(VfsError::Io(format!("failed reading GET response: {err}")))
    })?;
    Ok(data)
}

fn stream_reader_to_spool(mut reader: impl Read, mut spool: SpoolFile) -> VfsResult<SpoolFile> {
    let mut chunk = vec![0_u8; TRANSFER_CHUNK_BYTES];
    let mut offset = 0_u64;
    loop {
        let count = reader
            .read(&mut chunk)
            .map_err(|err| VfsError::Io(format!("failed downloading file to spool: {err}")))?;
        if count == 0 {
            break;
        }
        spool.write_at(offset, &chunk[..count])?;
        offset = offset.checked_add(count as u64).ok_or(VfsError::NoSpace)?;
    }
    Ok(spool)
}

fn resource_to_attr(id: RemoteId, resource: &DavResource) -> NodeAttr {
    let (perm, nlink) = match resource.kind {
        NodeKind::Directory => (0o755, 2),
        NodeKind::File | NodeKind::Symlink => (0o644, 1),
    };
    NodeAttr {
        id,
        kind: resource.kind,
        size: resource.size,
        perm,
        nlink,
        uid: 0,
        gid: 0,
        atime: resource.mtime,
        mtime: resource.mtime,
        ctime: resource.ctime,
    }
}
