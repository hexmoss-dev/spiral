mod transfer;
mod vfs_ops;

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use spiral_vfs_common::{ExportEntry, PromptReply, PromptRequest};
use spiral_vfs_fuse::{
    ConnectRequest, ConnectedBackend, FuseConfig, NodeAttr, NodeKind, PromptChannel, ReadHandle,
    RemoteId, SpoolConfig, SpoolFile, VfsError, VfsResult, WorkerFactory,
};
use tokio::sync::Mutex as AsyncMutex;

use self::transfer::{
    handle_tls_prompt, initial_username, propfind_resource, request_credentials, resource_to_attr,
    stream_reader_to_spool, to_auth_credentials,
};
use crate::client::{DavClient, DavError, RequestBody, map_http_status};
use crate::path::base_url_from_remote;
use crate::registry::PathRegistry;
use crate::xml::{DavResource, MAX_PROPFIND_BYTES};

pub const MAX_AUTH_PROMPTS: usize = 3;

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
        let mut client = DavClient::build(
            base_url,
            base_segments,
            https_only,
            request.resolved_addrs.clone(),
            initial_creds,
            None,
        )?;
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
