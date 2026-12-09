use std::fs::File;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bytes::Bytes;
use spiral_vfs_fuse::{BackendEvent, EventSender, VfsError, VfsResult};
use tokio::sync::{Notify, mpsc, oneshot};

use crate::session::{MtpObject, MtpSession, MtpStorage, SessionCapabilities, UploadSpec};

const META_QUEUE_CAPACITY: usize = 64;
const BULK_QUEUE_CAPACITY: usize = 32;

type Reply<T> = oneshot::Sender<VfsResult<T>>;

enum MetaCommand {
    Storages {
        reply: Reply<Vec<MtpStorage>>,
    },
    ListObjects {
        storage_id: u32,
        parent_handle: Option<u32>,
        reply: Reply<Vec<MtpObject>>,
    },
    ObjectInfo {
        storage_id: u32,
        handle: u32,
        reply: Reply<MtpObject>,
    },
    CreateFolder {
        storage_id: u32,
        parent_handle: Option<u32>,
        name: String,
        reply: Reply<u32>,
    },
    DeleteObject {
        storage_id: u32,
        handle: u32,
        reply: Reply<()>,
    },
    MoveObject {
        storage_id: u32,
        handle: u32,
        new_storage_id: u32,
        new_parent_handle: Option<u32>,
        reply: Reply<()>,
    },
    RenameObject {
        storage_id: u32,
        handle: u32,
        new_name: String,
        reply: Reply<()>,
    },
    UploadBegin {
        storage_id: u32,
        parent_handle: Option<u32>,
        spec: UploadSpec,
        chunk_bytes: u32,
        reply: Reply<Option<u64>>,
    },
    UploadFinish {
        upload_id: u64,
        reply: Reply<u32>,
    },
    UploadAbort {
        upload_id: u64,
    },
}

enum BulkCommand {
    ReadPartial {
        storage_id: u32,
        handle: u32,
        offset: u64,
        len: u32,
        reply: Reply<Bytes>,
    },
    UploadChunk {
        upload_id: u64,
        chunk: Bytes,
        reply: Reply<()>,
    },
    UploadWhole {
        storage_id: u32,
        parent_handle: Option<u32>,
        spec: UploadSpec,
        file: File,
        chunk_bytes: u32,
        reply: Reply<u32>,
    },
}

enum QueuedCommand {
    Meta(MetaCommand),
    Bulk(BulkCommand),
}

impl MetaCommand {
    fn is_canceled(&self) -> bool {
        match self {
            Self::Storages { reply } => reply.is_closed(),
            Self::ListObjects { reply, .. } => reply.is_closed(),
            Self::ObjectInfo { reply, .. } => reply.is_closed(),
            Self::CreateFolder { reply, .. } | Self::UploadFinish { reply, .. } => {
                reply.is_closed()
            }
            Self::DeleteObject { reply, .. }
            | Self::MoveObject { reply, .. }
            | Self::RenameObject { reply, .. } => reply.is_closed(),
            Self::UploadBegin { reply, .. } => reply.is_closed(),
            Self::UploadAbort { .. } => false,
        }
    }

    fn fail_no_device(self) {
        match self {
            Self::Storages { reply } => {
                let _ = reply.send(Err(VfsError::NoDevice));
            }
            Self::ListObjects { reply, .. } => {
                let _ = reply.send(Err(VfsError::NoDevice));
            }
            Self::ObjectInfo { reply, .. } => {
                let _ = reply.send(Err(VfsError::NoDevice));
            }
            Self::CreateFolder { reply, .. } | Self::UploadFinish { reply, .. } => {
                let _ = reply.send(Err(VfsError::NoDevice));
            }
            Self::DeleteObject { reply, .. }
            | Self::MoveObject { reply, .. }
            | Self::RenameObject { reply, .. } => {
                let _ = reply.send(Err(VfsError::NoDevice));
            }
            Self::UploadBegin { reply, .. } => {
                let _ = reply.send(Err(VfsError::NoDevice));
            }
            Self::UploadAbort { .. } => {}
        }
    }
}

impl BulkCommand {
    fn is_canceled(&self) -> bool {
        match self {
            Self::ReadPartial { reply, .. } => reply.is_closed(),
            Self::UploadChunk { reply, .. } => reply.is_closed(),
            Self::UploadWhole { reply, .. } => reply.is_closed(),
        }
    }

    fn fail_no_device(self) {
        match self {
            Self::ReadPartial { reply, .. } => {
                let _ = reply.send(Err(VfsError::NoDevice));
            }
            Self::UploadChunk { reply, .. } => {
                let _ = reply.send(Err(VfsError::NoDevice));
            }
            Self::UploadWhole { reply, .. } => {
                let _ = reply.send(Err(VfsError::NoDevice));
            }
        }
    }
}

impl QueuedCommand {
    fn is_canceled(&self) -> bool {
        match self {
            Self::Meta(cmd) => cmd.is_canceled(),
            Self::Bulk(cmd) => cmd.is_canceled(),
        }
    }

    fn fail_no_device(self) {
        match self {
            Self::Meta(cmd) => cmd.fail_no_device(),
            Self::Bulk(cmd) => cmd.fail_no_device(),
        }
    }
}

struct QueueInner {
    meta_tx: mpsc::Sender<MetaCommand>,
    bulk_tx: mpsc::Sender<BulkCommand>,
    disconnected: AtomicBool,
    stopped: AtomicBool,
    fatal_sent: AtomicBool,
    stop_notify: Notify,
    event_tx: EventSender,
    capabilities: SessionCapabilities,
    device_name: String,
}

impl QueueInner {
    fn should_stop(&self) -> bool {
        self.disconnected.load(Ordering::Acquire) || self.stopped.load(Ordering::Acquire)
    }

    fn trigger_disconnect(&self, reason: impl Into<String>) {
        self.disconnected.store(true, Ordering::Release);
        self.stop_notify.notify_waiters();
        if !self.fatal_sent.swap(true, Ordering::AcqRel) {
            let _ = self.event_tx.send(BackendEvent::FatalDisconnect {
                reason: reason.into(),
            });
        }
    }
}

/// Serializes every MTP bulk transaction through one async task, preferring metadata over bulk slices.
#[derive(Clone)]
pub struct SessionQueue {
    inner: Arc<QueueInner>,
}

impl SessionQueue {
    pub fn spawn<S: MtpSession>(session: S, event_tx: EventSender) -> Self {
        let (meta_tx, meta_rx) = mpsc::channel(META_QUEUE_CAPACITY);
        let (bulk_tx, bulk_rx) = mpsc::channel(BULK_QUEUE_CAPACITY);
        let inner = Arc::new(QueueInner {
            meta_tx,
            bulk_tx,
            disconnected: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            fatal_sent: AtomicBool::new(false),
            stop_notify: Notify::new(),
            event_tx,
            capabilities: session.capabilities(),
            device_name: session.device_name(),
        });
        tokio::spawn(actor_loop(session, Arc::clone(&inner), meta_rx, bulk_rx));
        Self { inner }
    }

    pub fn device_name(&self) -> &str {
        &self.inner.device_name
    }

    pub fn capabilities(&self) -> SessionCapabilities {
        self.inner.capabilities
    }

    pub fn trigger_disconnect(&self, reason: impl Into<String>) {
        self.inner.trigger_disconnect(reason);
    }

    pub fn shutdown(&self) {
        self.inner.stopped.store(true, Ordering::Release);
        self.inner.stop_notify.notify_waiters();
    }

    pub async fn storages(&self) -> VfsResult<Vec<MtpStorage>> {
        self.call_meta(|reply| MetaCommand::Storages { reply })
            .await
    }

    pub async fn list_objects(
        &self,
        storage_id: u32,
        parent_handle: Option<u32>,
    ) -> VfsResult<Vec<MtpObject>> {
        self.call_meta(|reply| MetaCommand::ListObjects {
            storage_id,
            parent_handle,
            reply,
        })
        .await
    }

    pub async fn object_info(&self, storage_id: u32, handle: u32) -> VfsResult<MtpObject> {
        self.call_meta(|reply| MetaCommand::ObjectInfo {
            storage_id,
            handle,
            reply,
        })
        .await
    }

    pub async fn read_partial(
        &self,
        storage_id: u32,
        handle: u32,
        offset: u64,
        len: u32,
    ) -> VfsResult<Bytes> {
        self.call_bulk(|reply| BulkCommand::ReadPartial {
            storage_id,
            handle,
            offset,
            len,
            reply,
        })
        .await
    }

    pub async fn create_folder(
        &self,
        storage_id: u32,
        parent_handle: Option<u32>,
        name: String,
    ) -> VfsResult<u32> {
        self.call_meta(|reply| MetaCommand::CreateFolder {
            storage_id,
            parent_handle,
            name,
            reply,
        })
        .await
    }

    pub async fn delete_object(&self, storage_id: u32, handle: u32) -> VfsResult<()> {
        self.call_meta(|reply| MetaCommand::DeleteObject {
            storage_id,
            handle,
            reply,
        })
        .await
    }

    pub async fn move_object(
        &self,
        storage_id: u32,
        handle: u32,
        new_storage_id: u32,
        new_parent_handle: Option<u32>,
    ) -> VfsResult<()> {
        self.call_meta(|reply| MetaCommand::MoveObject {
            storage_id,
            handle,
            new_storage_id,
            new_parent_handle,
            reply,
        })
        .await
    }

    pub async fn rename_object(
        &self,
        storage_id: u32,
        handle: u32,
        new_name: String,
    ) -> VfsResult<()> {
        self.call_meta(|reply| MetaCommand::RenameObject {
            storage_id,
            handle,
            new_name,
            reply,
        })
        .await
    }

    pub async fn upload_begin(
        &self,
        storage_id: u32,
        parent_handle: Option<u32>,
        spec: UploadSpec,
        chunk_bytes: u32,
    ) -> VfsResult<Option<u64>> {
        self.call_meta(|reply| MetaCommand::UploadBegin {
            storage_id,
            parent_handle,
            spec,
            chunk_bytes,
            reply,
        })
        .await
    }

    pub async fn upload_chunk(&self, upload_id: u64, chunk: Bytes) -> VfsResult<()> {
        self.call_bulk(|reply| BulkCommand::UploadChunk {
            upload_id,
            chunk,
            reply,
        })
        .await
    }

    pub async fn upload_finish(&self, upload_id: u64) -> VfsResult<u32> {
        self.call_meta(|reply| MetaCommand::UploadFinish { upload_id, reply })
            .await
    }

    pub fn try_abort_upload(&self, upload_id: u64) {
        if !self.inner.should_stop() {
            let _ = self
                .inner
                .meta_tx
                .try_send(MetaCommand::UploadAbort { upload_id });
        }
    }

    pub async fn upload_whole(
        &self,
        storage_id: u32,
        parent_handle: Option<u32>,
        spec: UploadSpec,
        file: File,
        chunk_bytes: u32,
    ) -> VfsResult<u32> {
        self.call_bulk(|reply| BulkCommand::UploadWhole {
            storage_id,
            parent_handle,
            spec,
            file,
            chunk_bytes,
            reply,
        })
        .await
    }

    async fn call_meta<T>(&self, build: impl FnOnce(Reply<T>) -> MetaCommand) -> VfsResult<T> {
        send_command(&self.inner, &self.inner.meta_tx, build).await
    }

    async fn call_bulk<T>(&self, build: impl FnOnce(Reply<T>) -> BulkCommand) -> VfsResult<T> {
        send_command(&self.inner, &self.inner.bulk_tx, build).await
    }
}

async fn send_command<C, T>(
    inner: &QueueInner,
    sender: &mpsc::Sender<C>,
    build: impl FnOnce(Reply<T>) -> C,
) -> VfsResult<T> {
    if inner.should_stop() {
        return Err(VfsError::NoDevice);
    }
    let (reply_tx, reply_rx) = oneshot::channel();
    sender
        .send(build(reply_tx))
        .await
        .map_err(|_| VfsError::NoDevice)?;
    reply_rx.await.map_err(|_| VfsError::NoDevice)?
}

async fn actor_loop<S: MtpSession>(
    mut session: S,
    inner: Arc<QueueInner>,
    mut meta_rx: mpsc::Receiver<MetaCommand>,
    mut bulk_rx: mpsc::Receiver<BulkCommand>,
) {
    while let Some(command) = next_command(&inner, &mut meta_rx, &mut bulk_rx).await {
        if command.is_canceled() {
            continue;
        }
        let stopped = run_until_stop(&mut session, &inner, command).await;
        if stopped {
            break;
        }
    }
    drain_queues(&mut meta_rx, &mut bulk_rx);
}

async fn next_command(
    inner: &QueueInner,
    meta_rx: &mut mpsc::Receiver<MetaCommand>,
    bulk_rx: &mut mpsc::Receiver<BulkCommand>,
) -> Option<QueuedCommand> {
    let notified = inner.stop_notify.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    if inner.should_stop() {
        return None;
    }
    match meta_rx.try_recv() {
        Ok(cmd) => return Some(QueuedCommand::Meta(cmd)),
        Err(mpsc::error::TryRecvError::Disconnected) => return None,
        Err(mpsc::error::TryRecvError::Empty) => {}
    }
    tokio::select! {
        biased;
        () = &mut notified => None,
        meta = meta_rx.recv() => meta.map(QueuedCommand::Meta),
        bulk = bulk_rx.recv() => bulk.map(QueuedCommand::Bulk),
    }
}

async fn run_until_stop<S: MtpSession>(
    session: &mut S,
    inner: &QueueInner,
    command: QueuedCommand,
) -> bool {
    let notified = inner.stop_notify.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    if inner.should_stop() {
        command.fail_no_device();
        return true;
    }
    tokio::select! {
        biased;
        () = &mut notified => true,
        disconnected = dispatch_command(session, command) => {
            if disconnected {
                inner.trigger_disconnect("MTP device disconnected");
                return true;
            }
            false
        }
    }
}

async fn dispatch_command<S: MtpSession>(session: &mut S, command: QueuedCommand) -> bool {
    match command {
        QueuedCommand::Meta(meta) => dispatch_meta(session, meta).await,
        QueuedCommand::Bulk(bulk) => dispatch_bulk(session, bulk).await,
    }
}

async fn dispatch_meta<S: MtpSession>(session: &mut S, command: MetaCommand) -> bool {
    match command {
        MetaCommand::Storages { reply } => finish(reply, session.storages().await),
        MetaCommand::ListObjects {
            storage_id,
            parent_handle,
            reply,
        } => finish(reply, session.list_objects(storage_id, parent_handle).await),
        MetaCommand::ObjectInfo {
            storage_id,
            handle,
            reply,
        } => finish(reply, session.object_info(storage_id, handle).await),
        MetaCommand::CreateFolder {
            storage_id,
            parent_handle,
            name,
            reply,
        } => finish(
            reply,
            session
                .create_folder(storage_id, parent_handle, &name)
                .await,
        ),
        MetaCommand::DeleteObject {
            storage_id,
            handle,
            reply,
        } => finish(reply, session.delete_object(storage_id, handle).await),
        MetaCommand::MoveObject {
            storage_id,
            handle,
            new_storage_id,
            new_parent_handle,
            reply,
        } => finish(
            reply,
            session
                .move_object(storage_id, handle, new_storage_id, new_parent_handle)
                .await,
        ),
        MetaCommand::RenameObject {
            storage_id,
            handle,
            new_name,
            reply,
        } => finish(
            reply,
            session.rename_object(storage_id, handle, &new_name).await,
        ),
        MetaCommand::UploadBegin {
            storage_id,
            parent_handle,
            spec,
            chunk_bytes,
            reply,
        } => finish(
            reply,
            session
                .upload_begin(storage_id, parent_handle, spec, chunk_bytes)
                .await,
        ),
        MetaCommand::UploadFinish { upload_id, reply } => {
            finish(reply, session.upload_finish(upload_id).await)
        }
        MetaCommand::UploadAbort { upload_id } => {
            matches!(
                session.upload_abort(upload_id).await,
                Err(VfsError::NoDevice)
            )
        }
    }
}

async fn dispatch_bulk<S: MtpSession>(session: &mut S, command: BulkCommand) -> bool {
    match command {
        BulkCommand::ReadPartial {
            storage_id,
            handle,
            offset,
            len,
            reply,
        } => finish(
            reply,
            session.read_partial(storage_id, handle, offset, len).await,
        ),
        BulkCommand::UploadChunk {
            upload_id,
            chunk,
            reply,
        } => finish(reply, session.upload_chunk(upload_id, chunk).await),
        BulkCommand::UploadWhole {
            storage_id,
            parent_handle,
            spec,
            file,
            chunk_bytes,
            reply,
        } => finish(
            reply,
            session
                .upload_whole(storage_id, parent_handle, spec, file, chunk_bytes)
                .await,
        ),
    }
}

fn finish<T>(reply: Reply<T>, outcome: VfsResult<T>) -> bool {
    let disconnected = matches!(outcome, Err(VfsError::NoDevice));
    let _ = reply.send(outcome);
    disconnected
}

fn drain_queues(
    meta_rx: &mut mpsc::Receiver<MetaCommand>,
    bulk_rx: &mut mpsc::Receiver<BulkCommand>,
) {
    meta_rx.close();
    bulk_rx.close();
    while let Ok(cmd) = meta_rx.try_recv() {
        cmd.fail_no_device();
    }
    while let Ok(cmd) = bulk_rx.try_recv() {
        cmd.fail_no_device();
    }
}
