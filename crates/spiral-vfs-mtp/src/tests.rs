use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use spiral_vfs_common::{PromptReply, PromptRequest, RemoteUri};
use spiral_vfs_fuse::{
    BackendEvent, EventReceiver, OpenHandle, RemoteId, SetAttr, SpoolConfig, Timestamp, VfsBackend,
    VfsError, VfsResult, event_channel,
};
use tempfile::TempDir;
use tokio::sync::{Notify, mpsc};
use tokio::time::timeout;

use crate::backend::MtpBackend;
use crate::node::{NodeId, assign_storage_names};
use crate::prompt::{PromptResponder, ensure_storages_or_prompt};
use crate::queue::SessionQueue;
use crate::session::{
    MtpEvent, MtpEventSource, MtpObject, MtpSession, MtpStorage, SessionCapabilities, UploadSpec,
};
use crate::uri::{DeviceTarget, parse_authority, parse_device_target};

#[derive(Clone)]
struct StoredObject {
    meta: MtpObject,
    bytes: Vec<u8>,
}

struct PendingUpload {
    storage_id: u32,
    parent_handle: u32,
    spec: UploadSpec,
    buffer: Vec<u8>,
}

struct ReadGate {
    entered: Arc<Notify>,
    release: Arc<Notify>,
    armed: bool,
}

struct FakeState {
    storages: Vec<MtpStorage>,
    objects: HashMap<u32, StoredObject>,
    uploads: HashMap<u64, PendingUpload>,
    next_handle: u32,
    next_upload: u64,
    active_ops: AtomicUsize,
    max_concurrent: AtomicUsize,
    trace: Vec<String>,
    read_gate: Option<ReadGate>,
    upload_chunk_gate: Option<ReadGate>,
    fail_upload_with: Option<VfsError>,
    fail_read_with: Option<VfsError>,
    fail_move_with: Option<VfsError>,
    oversized_read: bool,
    fail_upload_after_chunks: Option<usize>,
    upload_chunks_seen: usize,
    recorded_uploads: Vec<(String, u64, usize)>,
}

impl FakeState {
    fn new(storages: Vec<MtpStorage>) -> Self {
        Self {
            storages,
            objects: HashMap::new(),
            uploads: HashMap::new(),
            next_handle: 100,
            next_upload: 1,
            active_ops: AtomicUsize::new(0),
            max_concurrent: AtomicUsize::new(0),
            trace: Vec::new(),
            read_gate: None,
            upload_chunk_gate: None,
            fail_upload_with: None,
            fail_read_with: None,
            fail_move_with: None,
            oversized_read: false,
            fail_upload_after_chunks: None,
            upload_chunks_seen: 0,
            recorded_uploads: Vec::new(),
        }
    }

    fn insert_file(
        &mut self,
        storage_id: u32,
        parent_handle: u32,
        handle: u32,
        name: &str,
        data: &[u8],
    ) {
        self.objects.insert(
            handle,
            StoredObject {
                meta: MtpObject {
                    handle,
                    storage_id,
                    parent_handle,
                    filename: name.to_owned(),
                    size: u64::try_from(data.len()).expect("length fits u64"),
                    is_dir: false,
                    created: None,
                    modified: Timestamp::new(1_700_000_000, 0),
                },
                bytes: data.to_vec(),
            },
        );
    }

    fn insert_dir(&mut self, storage_id: u32, parent_handle: u32, handle: u32, name: &str) {
        self.objects.insert(
            handle,
            StoredObject {
                meta: MtpObject {
                    handle,
                    storage_id,
                    parent_handle,
                    filename: name.to_owned(),
                    size: 0,
                    is_dir: true,
                    created: None,
                    modified: Timestamp::new(1_700_000_000, 0),
                },
                bytes: Vec::new(),
            },
        );
    }
}

struct ConcurrencyGuard {
    state: Arc<Mutex<FakeState>>,
}

impl ConcurrencyGuard {
    fn enter(state: &Arc<Mutex<FakeState>>) -> Self {
        let guard = state.lock().expect("fake state lock");
        let now = guard.active_ops.fetch_add(1, Ordering::SeqCst) + 1;
        guard.max_concurrent.fetch_max(now, Ordering::SeqCst);
        drop(guard);
        Self {
            state: Arc::clone(state),
        }
    }
}

impl Drop for ConcurrencyGuard {
    fn drop(&mut self) {
        let guard = self.state.lock().expect("fake state lock");
        guard.active_ops.fetch_sub(1, Ordering::SeqCst);
    }
}

struct FakeSession {
    name: String,
    caps: SessionCapabilities,
    state: Arc<Mutex<FakeState>>,
}

impl FakeSession {
    fn new(state: Arc<Mutex<FakeState>>, windowed_upload: bool) -> Self {
        Self {
            name: "Sample Phone".to_owned(),
            caps: SessionCapabilities {
                can_upload: true,
                can_delete: true,
                can_rename: true,
                can_move: true,
                can_create_folder: true,
                supports_partial_download: true,
                supports_windowed_upload: windowed_upload,
            },
            state,
        }
    }

    async fn wait_gate(&self, pick: fn(&mut FakeState) -> &mut Option<ReadGate>) {
        let pair = {
            let mut state = self.state.lock().expect("fake state lock");
            pick(&mut state).as_mut().and_then(|gate| {
                if !gate.armed {
                    return None;
                }
                gate.armed = false;
                Some((Arc::clone(&gate.entered), Arc::clone(&gate.release)))
            })
        };
        if let Some((entered, release)) = pair {
            entered.notify_waiters();
            release.notified().await;
        }
    }
}

#[async_trait]
impl MtpSession for FakeSession {
    fn device_name(&self) -> String {
        self.name.clone()
    }

    fn capabilities(&self) -> SessionCapabilities {
        self.caps
    }

    async fn storages(&mut self) -> VfsResult<Vec<MtpStorage>> {
        let _active = ConcurrencyGuard::enter(&self.state);
        tokio::task::yield_now().await;
        let mut state = self.state.lock().expect("fake state lock");
        state.trace.push("meta:storages".to_owned());
        Ok(state.storages.clone())
    }

    async fn list_objects(
        &mut self,
        storage_id: u32,
        parent_handle: Option<u32>,
    ) -> VfsResult<Vec<MtpObject>> {
        let _active = ConcurrencyGuard::enter(&self.state);
        tokio::task::yield_now().await;
        let mut state = self.state.lock().expect("fake state lock");
        state
            .trace
            .push(format!("meta:list:{storage_id}:{parent_handle:?}"));
        let expected_parent = parent_handle.unwrap_or(0);
        Ok(state
            .objects
            .values()
            .filter(|entry| {
                entry.meta.storage_id == storage_id && entry.meta.parent_handle == expected_parent
            })
            .map(|entry| entry.meta.clone())
            .collect())
    }

    async fn object_info(&mut self, _storage_id: u32, handle: u32) -> VfsResult<MtpObject> {
        let _active = ConcurrencyGuard::enter(&self.state);
        let state = self.state.lock().expect("fake state lock");
        state
            .objects
            .get(&handle)
            .map(|entry| entry.meta.clone())
            .ok_or(VfsError::NotFound)
    }

    async fn read_partial(
        &mut self,
        _storage_id: u32,
        handle: u32,
        offset: u64,
        len: u32,
    ) -> VfsResult<Bytes> {
        let _active = ConcurrencyGuard::enter(&self.state);
        {
            let mut state = self.state.lock().expect("fake state lock");
            state.trace.push(format!("bulk:read:{offset}:{len}"));
        }
        self.wait_gate(|state| &mut state.read_gate).await;
        tokio::task::yield_now().await;
        let state = self.state.lock().expect("fake state lock");
        if let Some(err) = state.fail_read_with.clone() {
            return Err(err);
        }
        let object = state.objects.get(&handle).ok_or(VfsError::NotFound)?;
        if state.oversized_read {
            let extra = usize::try_from(len).expect("len fits usize") + 1;
            return Ok(Bytes::from(vec![b'x'; extra]));
        }
        let start = usize::try_from(offset).unwrap_or(object.bytes.len());
        if start >= object.bytes.len() {
            return Ok(Bytes::new());
        }
        let end = start.saturating_add(usize::try_from(len).expect("len fits usize"));
        Ok(Bytes::copy_from_slice(
            &object.bytes[start..end.min(object.bytes.len())],
        ))
    }

    async fn create_folder(
        &mut self,
        storage_id: u32,
        parent_handle: Option<u32>,
        name: &str,
    ) -> VfsResult<u32> {
        let _active = ConcurrencyGuard::enter(&self.state);
        let mut state = self.state.lock().expect("fake state lock");
        let handle = state.next_handle;
        state.next_handle += 1;
        state.insert_dir(storage_id, parent_handle.unwrap_or(0), handle, name);
        Ok(handle)
    }

    async fn delete_object(&mut self, _storage_id: u32, handle: u32) -> VfsResult<()> {
        let _active = ConcurrencyGuard::enter(&self.state);
        let mut state = self.state.lock().expect("fake state lock");
        state.objects.remove(&handle).ok_or(VfsError::NotFound)?;
        Ok(())
    }

    async fn move_object(
        &mut self,
        _storage_id: u32,
        handle: u32,
        new_storage_id: u32,
        new_parent_handle: Option<u32>,
    ) -> VfsResult<()> {
        let _active = ConcurrencyGuard::enter(&self.state);
        let mut state = self.state.lock().expect("fake state lock");
        if let Some(err) = state.fail_move_with.clone() {
            return Err(err);
        }
        let entry = state.objects.get_mut(&handle).ok_or(VfsError::NotFound)?;
        entry.meta.storage_id = new_storage_id;
        entry.meta.parent_handle = new_parent_handle.unwrap_or(0);
        Ok(())
    }

    async fn rename_object(
        &mut self,
        _storage_id: u32,
        handle: u32,
        new_name: &str,
    ) -> VfsResult<()> {
        let _active = ConcurrencyGuard::enter(&self.state);
        let mut state = self.state.lock().expect("fake state lock");
        let entry = state.objects.get_mut(&handle).ok_or(VfsError::NotFound)?;
        entry.meta.filename = new_name.to_owned();
        Ok(())
    }

    async fn upload_begin(
        &mut self,
        storage_id: u32,
        parent_handle: Option<u32>,
        spec: UploadSpec,
        _chunk_bytes: u32,
    ) -> VfsResult<Option<u64>> {
        let _active = ConcurrencyGuard::enter(&self.state);
        if !self.caps.supports_windowed_upload || spec.size == 0 {
            return Ok(None);
        }
        let mut state = self.state.lock().expect("fake state lock");
        let id = state.next_upload;
        state.next_upload += 1;
        state.uploads.insert(
            id,
            PendingUpload {
                storage_id,
                parent_handle: parent_handle.unwrap_or(0),
                spec,
                buffer: Vec::new(),
            },
        );
        Ok(Some(id))
    }

    async fn upload_chunk(&mut self, upload_id: u64, chunk: Bytes) -> VfsResult<()> {
        let _active = ConcurrencyGuard::enter(&self.state);
        let chunk_len = chunk.len();
        {
            let mut state = self.state.lock().expect("fake state lock");
            state.upload_chunks_seen += 1;
            state.trace.push(format!("bulk:upload:{chunk_len}"));
        }
        self.wait_gate(|state| &mut state.upload_chunk_gate).await;
        let mut state = self.state.lock().expect("fake state lock");
        if let Some(limit) = state.fail_upload_after_chunks
            && state.upload_chunks_seen >= limit
        {
            state.uploads.remove(&upload_id);
            return Err(state.fail_upload_with.clone().unwrap_or(VfsError::NoSpace));
        }
        let pending = state
            .uploads
            .get_mut(&upload_id)
            .ok_or_else(|| VfsError::InvalidInput("missing upload".to_owned()))?;
        pending.buffer.extend_from_slice(&chunk);
        Ok(())
    }

    async fn upload_finish(&mut self, upload_id: u64) -> VfsResult<u32> {
        let _active = ConcurrencyGuard::enter(&self.state);
        let mut state = self.state.lock().expect("fake state lock");
        if let Some(err) = state.fail_upload_with.clone() {
            state.uploads.remove(&upload_id);
            return Err(err);
        }
        let pending = state
            .uploads
            .remove(&upload_id)
            .ok_or_else(|| VfsError::InvalidInput("missing upload".to_owned()))?;
        let handle = state.next_handle;
        state.next_handle += 1;
        state.recorded_uploads.push((
            pending.spec.filename.clone(),
            pending.spec.size,
            pending.buffer.len(),
        ));
        state.insert_file(
            pending.storage_id,
            pending.parent_handle,
            handle,
            &pending.spec.filename,
            &pending.buffer,
        );
        Ok(handle)
    }

    async fn upload_abort(&mut self, upload_id: u64) -> VfsResult<()> {
        let _active = ConcurrencyGuard::enter(&self.state);
        self.state
            .lock()
            .expect("fake state lock")
            .uploads
            .remove(&upload_id);
        Ok(())
    }

    async fn upload_whole(
        &mut self,
        storage_id: u32,
        parent_handle: Option<u32>,
        spec: UploadSpec,
        mut file: File,
        _chunk_bytes: u32,
    ) -> VfsResult<u32> {
        let _active = ConcurrencyGuard::enter(&self.state);
        let mut buf = Vec::new();
        file.read_to_end(&mut buf)
            .map_err(|err| VfsError::from_io(&err))?;
        let mut state = self.state.lock().expect("fake state lock");
        if let Some(err) = state.fail_upload_with.clone() {
            return Err(err);
        }
        let handle = state.next_handle;
        state.next_handle += 1;
        state
            .recorded_uploads
            .push((spec.filename.clone(), spec.size, buf.len()));
        state.insert_file(
            storage_id,
            parent_handle.unwrap_or(0),
            handle,
            &spec.filename,
            &buf,
        );
        Ok(handle)
    }
}

struct ChannelEventSource {
    rx: mpsc::UnboundedReceiver<VfsResult<MtpEvent>>,
}

#[async_trait]
impl MtpEventSource for ChannelEventSource {
    async fn next_event(&mut self) -> VfsResult<MtpEvent> {
        match self.rx.recv().await {
            Some(event) => event,
            None => std::future::pending().await,
        }
    }
}

struct ScriptedPrompts {
    replies: VecDeque<PromptReply>,
    seen: Vec<PromptRequest>,
    on_prompt: Option<Box<dyn FnMut(usize) + Send>>,
}

#[async_trait]
impl PromptResponder for ScriptedPrompts {
    async fn ask(&mut self, request: PromptRequest) -> VfsResult<PromptReply> {
        self.seen.push(request);
        if let Some(hook) = self.on_prompt.as_mut() {
            hook(self.seen.len());
        }
        Ok(self.replies.pop_front().unwrap_or(PromptReply::Cancel))
    }
}

fn storage(id: u32, description: &str, volume_identifier: &str, is_writable: bool) -> MtpStorage {
    MtpStorage {
        id,
        description: description.to_owned(),
        volume_identifier: volume_identifier.to_owned(),
        total_capacity: 64 * 1024 * 1024,
        free_space: 32 * 1024 * 1024,
        is_writable,
    }
}

struct Harness {
    backend: Arc<MtpBackend>,
    state: Arc<Mutex<FakeState>>,
    event_tx: mpsc::UnboundedSender<VfsResult<MtpEvent>>,
    backend_events: EventReceiver,
    _spool_dir: TempDir,
}

fn build_harness(storages: Vec<MtpStorage>, windowed_upload: bool, chunk_bytes: u32) -> Harness {
    let state = Arc::new(Mutex::new(FakeState::new(storages.clone())));
    let session = FakeSession::new(Arc::clone(&state), windowed_upload);
    let (vfs_event_tx, vfs_event_rx) = event_channel();
    let (raw_event_tx, raw_event_rx) = mpsc::unbounded_channel();
    let queue = SessionQueue::spawn(session, vfs_event_tx.clone());
    let spool_dir = tempfile::tempdir().expect("create spool tempdir");
    let backend = MtpBackend::with_config(
        queue,
        Some(ChannelEventSource { rx: raw_event_rx }),
        vfs_event_tx,
        Some(storages),
        spool_dir.path().to_path_buf(),
        SpoolConfig {
            max_bytes: 16 * 1024 * 1024,
            min_free_bytes: 0,
        },
        chunk_bytes,
    );
    Harness {
        backend: Arc::new(backend),
        state,
        event_tx: raw_event_tx,
        backend_events: vfs_event_rx,
        _spool_dir: spool_dir,
    }
}

async fn recv_event_matching(
    rx: &mut EventReceiver,
    predicate: impl Fn(&BackendEvent) -> bool,
) -> BackendEvent {
    timeout(Duration::from_secs(2), async {
        while let Some(event) = rx.recv().await {
            if predicate(&event) {
                return event;
            }
        }
        panic!("backend event channel closed before expected event");
    })
    .await
    .expect("timed out waiting for backend event")
}

#[test]
fn parses_bus_address_and_serial_authorities() {
    let padded = RemoteUri::parse("mtp://usb-001-012/").expect("valid padded uri");
    assert_eq!(
        parse_device_target(&padded).expect("bus/address target"),
        DeviceTarget::BusAddress {
            bus: 1,
            address: 12
        }
    );

    let decimal = RemoteUri::parse("mtp://usb-2-7").expect("valid decimal uri");
    let target = parse_device_target(&decimal).expect("decimal target");
    assert_eq!(target, DeviceTarget::BusAddress { bus: 2, address: 7 });
    assert!(target.matches(2, 7, None));
    assert!(!target.matches(2, 8, None));

    let serial_uri = RemoteUri::parse("mtp://SN1234ABCD/").expect("valid serial uri");
    let serial_target = parse_device_target(&serial_uri).expect("serial target");
    assert_eq!(serial_target, DeviceTarget::Serial("sn1234abcd".to_owned()));
    assert!(serial_target.matches(1, 2, Some("SN1234ABCD")));
    assert!(!serial_target.matches(1, 2, Some("OTHER")));

    for bad in [
        "",
        ".",
        "..",
        "usb-",
        "usb-0-1",
        "usb-1-0",
        "usb-256-1",
        "usb-1-256",
        "usb-1-abc",
        "usb-+1-2",
        "usb-1-2-3",
        "bad/host",
        "bad:80",
    ] {
        assert!(
            matches!(parse_authority(bad), Err(VfsError::InvalidInput(_))),
            "expected InvalidInput for authority {bad:?}"
        );
    }

    for bad_uri in [
        "sftp://usb-001-002/",
        "mtp://alice@usb-001-002/",
        "mtp://usb-001-002:1234/",
        "mtp://usb-001-002/Internal",
    ] {
        let parsed = RemoteUri::parse(bad_uri).expect("syntactic uri");
        assert!(
            matches!(parse_device_target(&parsed), Err(VfsError::InvalidInput(_))),
            "expected InvalidInput for URI {bad_uri:?}"
        );
    }
}

#[test]
fn round_trips_node_remote_ids_and_rejects_malformed_bytes() {
    let nodes = [
        NodeId::Root,
        NodeId::Storage(0x0001_0001),
        NodeId::Object {
            storage_id: 0x0002_0001,
            handle: 0xDEAD_BEEF,
        },
        NodeId::Pending(42),
    ];
    for node in nodes {
        let encoded = node.to_remote_id();
        assert_eq!(NodeId::from_remote_id(&encoded).expect("decode node"), node);
    }
    for bad in [
        &[][..],
        &[0x01, 0x00],
        &[0x02, 1, 2],
        &[0x03, 1, 2, 3],
        &[0x99],
    ] {
        assert!(matches!(
            NodeId::from_remote_id(&RemoteId::from_bytes(bad)),
            Err(VfsError::InvalidInput(_))
        ));
    }
}

#[test]
fn disambiguates_duplicate_storages_and_rejects_traversal_names() {
    let inputs = vec![
        storage(0x0001_0001, "SD Card", "", true),
        storage(0x0002_0001, "SD Card", "", true),
        storage(0x0003_0001, "SD Card (00010001)", "", true),
        storage(0x0004_0001, "   ", "VOL_A", true),
        storage(0x0005_0001, "", "", false),
        storage(0x0006_0001, "..", "", true),
        storage(0x0007_0001, ".", "", true),
        storage(0x0008_0001, "bad/name", "", true),
        storage(0x0009_0001, "bad\0name", "", true),
    ];
    let assigned = assign_storage_names(&inputs);
    let names: Vec<&str> = assigned.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "SD Card (00010001)",
            "SD Card (00020001)",
            "SD Card (00010001)-2",
            "VOL_A",
            "Storage 00050001",
        ]
    );
}

#[tokio::test]
async fn filters_invalid_object_names_in_readdir_and_lookup() {
    let harness = build_harness(vec![storage(1, "Internal", "", true)], true, 64);
    {
        let mut state = harness.state.lock().expect("fake state lock");
        state.insert_file(1, 0, 10, "photo.jpg", b"ok");
        state.insert_file(1, 0, 11, "..", b"bad");
        state.insert_file(1, 0, 12, "dir/escape", b"bad");
        state.insert_file(1, 0, 13, "nul\0byte", b"bad");
    }
    let storage_id = NodeId::Storage(1).to_remote_id();
    let entries = harness.backend.readdir(&storage_id).await.expect("readdir");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "photo.jpg");
    assert!(matches!(
        harness.backend.lookup(&storage_id, "../secret").await,
        Err(VfsError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn serializes_operations_and_prioritizes_metadata_over_bulk_reads() {
    let harness = build_harness(vec![storage(1, "Internal", "", true)], true, 4);
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    {
        let mut state = harness.state.lock().expect("fake state lock");
        state.insert_file(1, 0, 10, "video.bin", b"0123456789ab");
        state.read_gate = Some(ReadGate {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
            armed: true,
        });
    }
    let file_id = NodeId::Object {
        storage_id: 1,
        handle: 10,
    }
    .to_remote_id();
    let rh = harness
        .backend
        .open_read(&file_id)
        .await
        .expect("open_read");

    let backend_read = Arc::clone(&harness.backend);
    let read_task = tokio::spawn(async move { backend_read.read(rh, 0, 12).await });

    entered.notified().await;

    let backend_bulk = Arc::clone(&harness.backend);
    let second_bulk = tokio::spawn(async move { backend_bulk.read(rh, 8, 4).await });
    tokio::task::yield_now().await;

    let backend_meta = Arc::clone(&harness.backend);
    let storage_id = NodeId::Storage(1).to_remote_id();
    let meta_task = tokio::spawn(async move { backend_meta.readdir(&storage_id).await });
    tokio::task::yield_now().await;

    release.notify_waiters();

    let payload = read_task.await.expect("join read").expect("read bytes");
    assert_eq!(payload.as_ref(), b"0123456789ab");
    assert_eq!(
        second_bulk
            .await
            .expect("join bulk")
            .expect("bulk bytes")
            .as_ref(),
        b"89ab"
    );
    assert_eq!(
        meta_task.await.expect("join meta").expect("readdir").len(),
        1
    );

    let state = harness.state.lock().expect("fake state lock");
    assert_eq!(state.max_concurrent.load(Ordering::SeqCst), 1);
    let first_read_pos = state
        .trace
        .iter()
        .position(|item| item == "bulk:read:0:4")
        .expect("first read logged");
    let meta_pos = state
        .trace
        .iter()
        .position(|item| item == "meta:list:1:None")
        .expect("metadata call logged");
    let second_bulk_pos = state
        .trace
        .iter()
        .position(|item| item == "bulk:read:8:4")
        .expect("second bulk call logged");
    assert!(first_read_pos < meta_pos);
    assert!(meta_pos < second_bulk_pos, "trace was {:?}", state.trace);
}

#[tokio::test]
async fn empty_storage_prompts_device_trust_and_store_added_refreshes_root() {
    let uri = RemoteUri::parse("mtp://usb-001-002/").expect("uri");
    let state = Arc::new(Mutex::new(FakeState::new(Vec::new())));
    let (event_tx, _event_rx) = event_channel();
    let queue = SessionQueue::spawn(FakeSession::new(Arc::clone(&state), true), event_tx);

    let state_hook = Arc::clone(&state);
    let mut prompts = ScriptedPrompts {
        replies: VecDeque::from([PromptReply::Retry]),
        seen: Vec::new(),
        on_prompt: Some(Box::new(move |_| {
            state_hook
                .lock()
                .expect("fake state lock")
                .storages
                .push(storage(1, "Internal Storage", "", true));
        })),
    };
    let unlocked = ensure_storages_or_prompt(&queue, &uri, &mut prompts)
        .await
        .expect("storages after retry");
    assert_eq!(unlocked.len(), 1);
    assert!(matches!(prompts.seen[0], PromptRequest::DeviceTrust { .. }));
    queue.shutdown();

    let mut harness = build_harness(Vec::new(), true, 64);
    let root = harness.backend.root_id();
    assert_eq!(
        harness.backend.readdir(&root).await.expect("empty root"),
        Vec::new()
    );

    harness
        .state
        .lock()
        .expect("fake state lock")
        .storages
        .push(storage(7, "Internal Storage", "", true));
    harness
        .event_tx
        .send(Ok(MtpEvent::StoreAdded(7)))
        .expect("send StoreAdded");
    recv_event_matching(
        &mut harness.backend_events,
        |event| matches!(event, BackendEvent::InvalidateDir { id } if *id == root),
    )
    .await;

    let refreshed = harness
        .backend
        .readdir(&root)
        .await
        .expect("refreshed root");
    assert_eq!(refreshed.len(), 1);
    assert_eq!(refreshed[0].name, "Internal Storage");
}

#[tokio::test]
async fn spool_commit_sends_exact_length_and_replaces_existing_object() {
    let harness = build_harness(vec![storage(1, "Internal", "", true)], true, 5);
    let storage_id = NodeId::Storage(1).to_remote_id();

    let (created, wh) = harness
        .backend
        .create(
            &storage_id,
            "notes.txt",
            0o644,
            libc::O_CREAT.cast_unsigned(),
        )
        .await
        .expect("create");
    harness
        .backend
        .write(wh, 0, Bytes::from_static(b"hello world!"))
        .await
        .expect("write");
    harness.backend.flush(wh).await.expect("flush upload");
    harness
        .backend
        .release(OpenHandle::Write(wh))
        .await
        .expect("release");

    {
        let state = harness.state.lock().expect("fake state lock");
        assert_eq!(
            state.recorded_uploads,
            vec![("notes.txt".to_owned(), 12, 12)]
        );
    }
    let committed_attr = harness
        .backend
        .getattr(&created.id)
        .await
        .expect("getattr via alias");
    assert_eq!(committed_attr.size, 12);

    // Replace existing object with shorter content using O_TRUNC and verify the alias tracks it.
    let replace_wh = harness
        .backend
        .open_write(&created.id, libc::O_TRUNC.cast_unsigned())
        .await
        .expect("open_write");
    harness
        .backend
        .write(replace_wh, 0, Bytes::from_static(b"tiny"))
        .await
        .expect("rewrite");
    harness
        .backend
        .flush(replace_wh)
        .await
        .expect("flush replace");
    harness
        .backend
        .release(OpenHandle::Write(replace_wh))
        .await
        .expect("release replace");

    let rh = harness
        .backend
        .open_read(&created.id)
        .await
        .expect("open_read replaced");
    assert_eq!(
        harness
            .backend
            .read(rh, 0, 16)
            .await
            .expect("read replaced")
            .as_ref(),
        b"tiny"
    );
}

#[tokio::test]
async fn spool_flush_surfaces_upload_error_and_drops_pending_entry() {
    let harness = build_harness(vec![storage(1, "Internal", "", true)], true, 5);
    let storage_id = NodeId::Storage(1).to_remote_id();
    {
        let mut state = harness.state.lock().expect("fake state lock");
        state.fail_upload_after_chunks = Some(1);
        state.fail_upload_with = Some(VfsError::NoSpace);
    }

    let (_, failing_wh) = harness
        .backend
        .create(
            &storage_id,
            "full.bin",
            0o644,
            libc::O_CREAT.cast_unsigned(),
        )
        .await
        .expect("create failing file");
    harness
        .backend
        .write(failing_wh, 0, Bytes::from_static(b"123456"))
        .await
        .expect("spool write");
    assert_eq!(
        harness.backend.flush(failing_wh).await,
        Err(VfsError::NoSpace)
    );
    harness
        .backend
        .release(OpenHandle::Write(failing_wh))
        .await
        .expect("release failing");
    assert_eq!(
        harness.backend.lookup(&storage_id, "full.bin").await,
        Err(VfsError::NotFound)
    );
}

#[tokio::test]
async fn rejects_mutations_in_virtual_root_and_read_only_storage() {
    let harness = build_harness(
        vec![
            storage(1, "Internal", "", true),
            storage(2, "Camera ROM", "", false),
        ],
        true,
        64,
    );
    harness
        .state
        .lock()
        .expect("fake state lock")
        .insert_dir(1, 0, 20, "Photos");
    harness
        .state
        .lock()
        .expect("fake state lock")
        .insert_file(1, 20, 21, "img.jpg", b"x");

    let root = harness.backend.root_id();
    let writable = NodeId::Storage(1).to_remote_id();
    let read_only = NodeId::Storage(2).to_remote_id();

    assert_eq!(
        harness.backend.create(&root, "a", 0o644, 0).await,
        Err(VfsError::ReadOnly)
    );
    assert_eq!(
        harness.backend.mkdir(&root, "dir", 0o755).await,
        Err(VfsError::ReadOnly)
    );
    assert_eq!(
        harness.backend.unlink(&root, "Internal").await,
        Err(VfsError::ReadOnly)
    );
    assert_eq!(
        harness.backend.rmdir(&root, "Internal").await,
        Err(VfsError::ReadOnly)
    );
    assert_eq!(
        harness
            .backend
            .rename(&root, "Internal", &root, "Other", 0)
            .await,
        Err(VfsError::ReadOnly)
    );
    assert_eq!(
        harness
            .backend
            .setattr(
                &root,
                SetAttr {
                    size: Some(0),
                    ..SetAttr::default()
                }
            )
            .await,
        Err(VfsError::ReadOnly)
    );
    assert_eq!(
        harness.backend.open_write(&root, 0).await,
        Err(VfsError::ReadOnly)
    );
    assert_eq!(
        harness.backend.create(&read_only, "a", 0o644, 0).await,
        Err(VfsError::ReadOnly)
    );
    assert_eq!(
        harness.backend.rmdir(&writable, "Photos").await,
        Err(VfsError::DirectoryNotEmpty)
    );
}

#[tokio::test]
async fn no_device_fails_queued_commands_and_emits_fatal_disconnect() {
    let mut harness = build_harness(vec![storage(1, "Internal", "", true)], true, 4);
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    {
        let mut state = harness.state.lock().expect("fake state lock");
        state.insert_file(1, 0, 10, "clip.mp4", b"abcdefgh");
        state.read_gate = Some(ReadGate {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
            armed: true,
        });
        state.fail_read_with = Some(VfsError::NoDevice);
    }
    let file_id = NodeId::Object {
        storage_id: 1,
        handle: 10,
    }
    .to_remote_id();
    let rh = harness
        .backend
        .open_read(&file_id)
        .await
        .expect("open_read");

    let b1 = Arc::clone(&harness.backend);
    let first = tokio::spawn(async move { b1.read(rh, 0, 4).await });
    entered.notified().await;

    let b2 = Arc::clone(&harness.backend);
    let storage_id = NodeId::Storage(1).to_remote_id();
    let queued_storage = storage_id.clone();
    let queued = tokio::spawn(async move { b2.readdir(&queued_storage).await });
    tokio::task::yield_now().await;

    release.notify_waiters();

    assert_eq!(first.await.expect("join first"), Err(VfsError::NoDevice));
    assert_eq!(queued.await.expect("join queued"), Err(VfsError::NoDevice));
    assert_eq!(
        harness.backend.readdir(&storage_id).await,
        Err(VfsError::NoDevice)
    );
    recv_event_matching(&mut harness.backend_events, |event| {
        matches!(event, BackendEvent::FatalDisconnect { .. })
    })
    .await;
}

#[tokio::test]
async fn prioritizes_metadata_between_windowed_upload_chunks() {
    let harness = build_harness(vec![storage(1, "Internal", "", true)], true, 4);
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    harness
        .state
        .lock()
        .expect("fake state lock")
        .upload_chunk_gate = Some(ReadGate {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        armed: true,
    });
    let storage_id = NodeId::Storage(1).to_remote_id();
    let (_, wh) = harness
        .backend
        .create(
            &storage_id,
            "movie.bin",
            0o644,
            libc::O_CREAT.cast_unsigned(),
        )
        .await
        .expect("create");
    harness
        .backend
        .write(wh, 0, Bytes::from_static(b"abcdefgh"))
        .await
        .expect("write");

    let backend_flush = Arc::clone(&harness.backend);
    harness.state.lock().expect("fake state lock").trace.clear();
    let flush_task = tokio::spawn(async move { backend_flush.flush(wh).await });
    entered.notified().await;

    let backend_meta = Arc::clone(&harness.backend);
    let meta_storage = storage_id.clone();
    let meta_task = tokio::spawn(async move { backend_meta.readdir(&meta_storage).await });
    tokio::task::yield_now().await;

    release.notify_waiters();
    flush_task.await.expect("join flush").expect("flush ok");
    meta_task.await.expect("join meta").expect("readdir ok");

    let state = harness.state.lock().expect("fake state lock");
    assert_eq!(state.max_concurrent.load(Ordering::SeqCst), 1);
    let first_chunk = state
        .trace
        .iter()
        .position(|item| item == "bulk:upload:4")
        .expect("first upload chunk");
    let meta_pos = state
        .trace
        .iter()
        .position(|item| item == "meta:list:1:None")
        .expect("metadata call");
    let second_chunk = state
        .trace
        .iter()
        .rposition(|item| item == "bulk:upload:4")
        .expect("second upload chunk");
    assert!(
        first_chunk < meta_pos && meta_pos < second_chunk,
        "trace was {:?}",
        state.trace
    );
}

#[tokio::test]
async fn forwards_object_events_and_event_stream_disconnect() {
    let mut harness = build_harness(vec![storage(1, "Internal", "", true)], true, 64);
    let storage_node = NodeId::Storage(1).to_remote_id();
    let added_node = NodeId::Object {
        storage_id: 1,
        handle: 55,
    }
    .to_remote_id();
    harness
        .state
        .lock()
        .expect("fake state lock")
        .insert_file(1, 0, 55, "shot.jpg", b"jpeg");
    harness
        .event_tx
        .send(Ok(MtpEvent::ObjectAdded(55)))
        .expect("send ObjectAdded");
    recv_event_matching(
        &mut harness.backend_events,
        |event| matches!(event, BackendEvent::InvalidateDir { id } if *id == storage_node),
    )
    .await;
    recv_event_matching(
        &mut harness.backend_events,
        |event| matches!(event, BackendEvent::InvalidateInode { id } if *id == added_node),
    )
    .await;

    harness
        .state
        .lock()
        .expect("fake state lock")
        .objects
        .remove(&55);
    harness
        .event_tx
        .send(Ok(MtpEvent::ObjectRemoved(55)))
        .expect("send ObjectRemoved");
    recv_event_matching(
        &mut harness.backend_events,
        |event| matches!(event, BackendEvent::InvalidateInode { id } if *id == added_node),
    )
    .await;

    harness
        .event_tx
        .send(Err(VfsError::NoDevice))
        .expect("send disconnect");
    recv_event_matching(&mut harness.backend_events, |event| {
        matches!(event, BackendEvent::FatalDisconnect { .. })
    })
    .await;
    assert_eq!(
        harness.backend.readdir(&storage_node).await,
        Err(VfsError::NoDevice)
    );
}

#[tokio::test]
async fn device_trust_prompt_handles_cancel_and_accept_while_empty() {
    let uri = RemoteUri::parse("mtp://usb-001-002/").expect("uri");
    let state = Arc::new(Mutex::new(FakeState::new(Vec::new())));
    let (event_tx, _event_rx) = event_channel();
    let queue = SessionQueue::spawn(FakeSession::new(state, false), event_tx);

    let mut cancel_prompts = ScriptedPrompts {
        replies: VecDeque::from([PromptReply::Cancel]),
        seen: Vec::new(),
        on_prompt: None,
    };
    assert_eq!(
        ensure_storages_or_prompt(&queue, &uri, &mut cancel_prompts).await,
        Err(VfsError::Canceled)
    );

    let mut accept_prompts = ScriptedPrompts {
        replies: VecDeque::from([PromptReply::Accept { remember: false }]),
        seen: Vec::new(),
        on_prompt: None,
    };
    let empty = ensure_storages_or_prompt(&queue, &uri, &mut accept_prompts)
        .await
        .expect("accept mounts empty root");
    assert_eq!(empty, Vec::new());
    queue.shutdown();
}

#[tokio::test]
async fn rename_while_open_dirty_flushes_to_moved_destination() {
    let harness = build_harness(vec![storage(1, "Internal", "", true)], true, 16);
    {
        let mut state = harness.state.lock().expect("fake state lock");
        state.insert_file(1, 0, 10, "draft.txt", b"initial");
        state.insert_dir(1, 0, 20, "Archive");
    }
    let root_storage = NodeId::Storage(1).to_remote_id();
    let archive_dir = NodeId::Object {
        storage_id: 1,
        handle: 20,
    }
    .to_remote_id();
    let file_id = NodeId::Object {
        storage_id: 1,
        handle: 10,
    }
    .to_remote_id();

    let wh = harness
        .backend
        .open_write(&file_id, libc::O_TRUNC.cast_unsigned())
        .await
        .expect("open_write");
    harness
        .backend
        .write(wh, 0, Bytes::from_static(b"revised body"))
        .await
        .expect("write dirty bytes");
    harness
        .backend
        .rename(&root_storage, "draft.txt", &archive_dir, "saved.txt", 0)
        .await
        .expect("rename open dirty file");
    harness.backend.flush(wh).await.expect("flush moved file");
    harness
        .backend
        .release(OpenHandle::Write(wh))
        .await
        .expect("release");

    assert_eq!(
        harness.backend.lookup(&root_storage, "draft.txt").await,
        Err(VfsError::NotFound)
    );
    let moved_attr = harness
        .backend
        .lookup(&archive_dir, "saved.txt")
        .await
        .expect("moved entry exists");
    assert_eq!(moved_attr.size, 12);
    let rh = harness
        .backend
        .open_read(&moved_attr.id)
        .await
        .expect("open_read moved");
    assert_eq!(
        harness
            .backend
            .read(rh, 0, 32)
            .await
            .expect("read moved")
            .as_ref(),
        b"revised body"
    );
}

#[tokio::test]
async fn oversized_read_chunk_returns_io_error() {
    let harness = build_harness(vec![storage(1, "Internal", "", true)], true, 4);
    {
        let mut state = harness.state.lock().expect("fake state lock");
        state.insert_file(1, 0, 10, "blob.bin", b"0123456789ab");
        state.oversized_read = true;
    }
    let file_id = NodeId::Object {
        storage_id: 1,
        handle: 10,
    }
    .to_remote_id();
    let rh = harness
        .backend
        .open_read(&file_id)
        .await
        .expect("open_read");
    assert!(matches!(
        harness.backend.read(rh, 0, 4).await,
        Err(VfsError::Io(_))
    ));
    assert!(matches!(
        harness.backend.read(rh, 0, 12).await,
        Err(VfsError::Io(_))
    ));
}

#[tokio::test]
async fn failed_overwrite_flush_preserves_existing_mtp_object() {
    let harness = build_harness(vec![storage(1, "Internal", "", true)], true, 8);
    {
        let mut state = harness.state.lock().expect("fake state lock");
        state.insert_file(1, 0, 10, "photo.jpg", b"original-photo-bytes");
        state.fail_upload_with = Some(VfsError::NoSpace);
    }
    let root = NodeId::Storage(1).to_remote_id();
    let file_id = NodeId::Object {
        storage_id: 1,
        handle: 10,
    }
    .to_remote_id();
    let wh = harness
        .backend
        .open_write(&file_id, libc::O_TRUNC.cast_unsigned())
        .await
        .expect("open_write");
    harness
        .backend
        .write(wh, 0, Bytes::from_static(b"replacement-bytes"))
        .await
        .expect("write");
    assert_eq!(harness.backend.flush(wh).await, Err(VfsError::NoSpace));
    let _ = harness.backend.release(OpenHandle::Write(wh)).await;

    let kept = harness
        .backend
        .lookup(&root, "photo.jpg")
        .await
        .expect("original file must still exist after failed upload");
    let rh = harness.backend.open_read(&kept.id).await.expect("open");
    assert_eq!(
        harness
            .backend
            .read(rh, 0, 64)
            .await
            .expect("read")
            .as_ref(),
        b"original-photo-bytes"
    );
}

#[tokio::test]
async fn failed_truncate_preserves_existing_mtp_object() {
    let harness = build_harness(vec![storage(1, "Internal", "", true)], true, 8);
    {
        let mut state = harness.state.lock().expect("fake state lock");
        state.insert_file(1, 0, 10, "notes.txt", b"important-notes");
        state.fail_upload_with = Some(VfsError::NoSpace);
    }
    let root = NodeId::Storage(1).to_remote_id();
    let file_id = NodeId::Object {
        storage_id: 1,
        handle: 10,
    }
    .to_remote_id();
    let err = harness
        .backend
        .setattr(
            &file_id,
            SetAttr {
                size: Some(4),
                ..SetAttr::default()
            },
        )
        .await
        .expect_err("truncate upload should fail");
    assert_eq!(err, VfsError::NoSpace);

    let kept = harness
        .backend
        .lookup(&root, "notes.txt")
        .await
        .expect("original file must still exist after failed truncate");
    let rh = harness.backend.open_read(&kept.id).await.expect("open");
    assert_eq!(
        harness
            .backend
            .read(rh, 0, 64)
            .await
            .expect("read")
            .as_ref(),
        b"important-notes"
    );
}

#[tokio::test]
async fn failed_rename_over_existing_preserves_target_mtp_object() {
    let harness = build_harness(vec![storage(1, "Internal", "", true)], true, 8);
    {
        let mut state = harness.state.lock().expect("fake state lock");
        state.insert_dir(1, 0, 20, "Inbox");
        state.insert_file(1, 20, 10, "draft.txt", b"new-draft");
        state.insert_file(1, 0, 11, "final.txt", b"precious-final");
        state.fail_move_with = Some(VfsError::Io("simulated move failure".to_owned()));
    }
    let root = NodeId::Storage(1).to_remote_id();
    let inbox = NodeId::Object {
        storage_id: 1,
        handle: 20,
    }
    .to_remote_id();
    assert!(
        harness
            .backend
            .rename(&inbox, "draft.txt", &root, "final.txt", 0)
            .await
            .is_err()
    );
    let kept = harness
        .backend
        .lookup(&root, "final.txt")
        .await
        .expect("target file must survive failed move");
    let rh = harness.backend.open_read(&kept.id).await.expect("open");
    assert_eq!(
        harness
            .backend
            .read(rh, 0, 64)
            .await
            .expect("read")
            .as_ref(),
        b"precious-final"
    );
}
