use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::ops::ControlFlow;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::stream;
use mtp_rs::{
    ByteRange, Capabilities, DEFAULT_CANCEL_TIMEOUT, DateTime, DeviceEvent, DeviceInfo,
    DownloadPacing, Error as MtpError, FileUpload, MtpDevice, NewObjectInfo, ObjectHandle,
    ObjectInfo, Storage, StorageId, StorageInfo, UploadError, UploadPacing, UtcOffset,
};
use nusb::MaybeFuture;
use spiral_vfs_fuse::{Timestamp, VfsError, VfsResult};
use tracing::{debug, warn};

use crate::uri::DeviceTarget;

const USB_IO_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_STREAM_READ_SLICE: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionCapabilities {
    pub can_upload: bool,
    pub can_delete: bool,
    pub can_rename: bool,
    pub can_move: bool,
    pub can_create_folder: bool,
    pub supports_partial_download: bool,
    pub supports_windowed_upload: bool,
}

impl From<&Capabilities> for SessionCapabilities {
    fn from(caps: &Capabilities) -> Self {
        Self {
            can_upload: caps.can_upload,
            can_delete: caps.can_delete,
            can_rename: caps.can_rename,
            can_move: caps.can_move,
            can_create_folder: caps.can_create_folder,
            supports_partial_download: caps.supports_partial_download,
            supports_windowed_upload: caps.supports_windowed_upload,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MtpStorage {
    pub id: u32,
    pub description: String,
    pub volume_identifier: String,
    pub total_capacity: u64,
    pub free_space: u64,
    pub is_writable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MtpObject {
    pub handle: u32,
    pub storage_id: u32,
    pub parent_handle: u32,
    pub filename: String,
    pub size: u64,
    pub is_dir: bool,
    pub created: Option<Timestamp>,
    pub modified: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadSpec {
    pub filename: String,
    pub size: u64,
    pub modified: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MtpEvent {
    StoreAdded(u32),
    StoreRemoved(u32),
    StorageInfoChanged(u32),
    ObjectAdded(u32),
    ObjectRemoved(u32),
    ObjectInfoChanged(u32),
    DeviceReset,
}

#[async_trait]
pub trait MtpSession: Send + 'static {
    fn device_name(&self) -> String;
    fn capabilities(&self) -> SessionCapabilities;
    async fn storages(&mut self) -> VfsResult<Vec<MtpStorage>>;
    async fn list_objects(
        &mut self,
        storage_id: u32,
        parent_handle: Option<u32>,
    ) -> VfsResult<Vec<MtpObject>>;
    async fn object_info(&mut self, storage_id: u32, handle: u32) -> VfsResult<MtpObject>;
    async fn read_partial(
        &mut self,
        storage_id: u32,
        handle: u32,
        offset: u64,
        len: u32,
    ) -> VfsResult<Bytes>;
    async fn create_folder(
        &mut self,
        storage_id: u32,
        parent_handle: Option<u32>,
        name: &str,
    ) -> VfsResult<u32>;
    async fn delete_object(&mut self, storage_id: u32, handle: u32) -> VfsResult<()>;
    async fn move_object(
        &mut self,
        storage_id: u32,
        handle: u32,
        new_storage_id: u32,
        new_parent_handle: Option<u32>,
    ) -> VfsResult<()>;
    async fn rename_object(
        &mut self,
        storage_id: u32,
        handle: u32,
        new_name: &str,
    ) -> VfsResult<()>;
    async fn upload_begin(
        &mut self,
        storage_id: u32,
        parent_handle: Option<u32>,
        spec: UploadSpec,
        chunk_bytes: u32,
    ) -> VfsResult<Option<u64>>;
    async fn upload_chunk(&mut self, upload_id: u64, chunk: Bytes) -> VfsResult<()>;
    async fn upload_finish(&mut self, upload_id: u64) -> VfsResult<u32>;
    async fn upload_abort(&mut self, upload_id: u64) -> VfsResult<()>;
    async fn upload_whole(
        &mut self,
        storage_id: u32,
        parent_handle: Option<u32>,
        spec: UploadSpec,
        file: File,
        chunk_bytes: u32,
    ) -> VfsResult<u32>;
}

#[async_trait]
pub trait MtpEventSource: Send + 'static {
    async fn next_event(&mut self) -> VfsResult<MtpEvent>;
}

struct ActiveUpload {
    storage_id: u32,
    upload: FileUpload,
}

pub struct UsbMtpSession {
    device: MtpDevice,
    device_name: String,
    capabilities: SessionCapabilities,
    storages: HashMap<u32, Storage>,
    next_upload_id: u64,
    active_uploads: HashMap<u64, ActiveUpload>,
}

pub struct UsbMtpEventSource {
    device: MtpDevice,
}

pub async fn open_usb_target(
    target: DeviceTarget,
    fallback_name: String,
) -> VfsResult<(UsbMtpSession, UsbMtpEventSource)> {
    let (usb_device, usb_label) = tokio::time::timeout(
        USB_IO_TIMEOUT,
        tokio::task::spawn_blocking(move || find_and_open_usb(&target)),
    )
    .await
    .map_err(|_| VfsError::TimedOut)?
    .map_err(|err| VfsError::Io(format!("USB open task failed: {err}")))??;
    let device = tokio::time::timeout(
        USB_IO_TIMEOUT,
        MtpDevice::builder()
            .timeout(USB_IO_TIMEOUT)
            .use_object_prop_list(true)
            .open_nusb_device(usb_device),
    )
    .await
    .map_err(|_| VfsError::TimedOut)?
    .map_err(|err| map_mtp_error(&err))?;
    let device_name =
        format_device_name(device.device_info(), usb_label.as_deref(), &fallback_name);
    let capabilities = SessionCapabilities::from(device.capabilities());
    let events = UsbMtpEventSource {
        device: device.clone(),
    };
    let session = UsbMtpSession {
        device,
        device_name,
        capabilities,
        storages: HashMap::new(),
        next_upload_id: 1,
        active_uploads: HashMap::new(),
    };
    Ok((session, events))
}

fn find_and_open_usb(target: &DeviceTarget) -> VfsResult<(nusb::Device, Option<String>)> {
    // Wait synchronously inside spawn_blocking because nusb MaybeFuture wraps blocking usbfs ioctls.
    let mut devices = nusb::list_devices()
        .wait()
        .map_err(|err| map_nusb_error(&err))?;
    let matched = devices
        .find(|info| target.matches(info.busnum(), info.device_address(), info.serial_number()))
        .ok_or(VfsError::NoDevice)?;
    let label = join_label(matched.manufacturer_string(), matched.product_string());
    let opened = matched.open().wait().map_err(|err| map_nusb_error(&err))?;
    Ok((opened, label))
}

fn format_device_name(info: &DeviceInfo, usb_label: Option<&str>, fallback: &str) -> String {
    join_label(Some(&info.manufacturer), Some(&info.model))
        .or_else(|| usb_label.map(str::to_owned))
        .unwrap_or_else(|| fallback.to_owned())
}

fn join_label(manufacturer: Option<&str>, model: Option<&str>) -> Option<String> {
    let maker = manufacturer.map(str::trim).unwrap_or_default();
    let product = model.map(str::trim).unwrap_or_default();
    match (maker.is_empty(), product.is_empty()) {
        (true, true) => None,
        (false, true) => Some(maker.to_owned()),
        (true, false) => Some(product.to_owned()),
        (false, false) if product.starts_with(maker) => Some(product.to_owned()),
        (false, false) => Some(format!("{maker} {product}")),
    }
}

impl UsbMtpSession {
    async fn refresh_storages(&mut self) -> VfsResult<Vec<MtpStorage>> {
        let fetched = self
            .device
            .storages()
            .await
            .map_err(|err| map_mtp_error(&err))?;
        self.storages.clear();
        let mut list = Vec::with_capacity(fetched.len());
        for storage in fetched {
            let entry = convert_storage(storage.info())?;
            self.storages.insert(entry.id, storage);
            list.push(entry);
        }
        Ok(list)
    }

    async fn resolve_storage(&mut self, storage_id: u32) -> VfsResult<&Storage> {
        if storage_id == 0 {
            if self.storages.is_empty() {
                let _ = self.refresh_storages().await?;
            }
            return self.storages.values().next().ok_or(VfsError::NotFound);
        }
        if !self.storages.contains_key(&storage_id) {
            let storage = self
                .device
                .storage(StorageId(u64::from(storage_id)))
                .await
                .map_err(|err| map_mtp_error(&err))?;
            self.storages.insert(storage_id, storage);
        }
        self.storages.get(&storage_id).ok_or(VfsError::NotFound)
    }

    async fn finish_upload_error(&mut self, storage_id: u32, err: UploadError) -> VfsError {
        let mapped = map_mtp_error(&err.source);
        if !err.source.is_disconnected() {
            self.cleanup_partial(storage_id, err.partial).await;
        }
        mapped
    }

    async fn cleanup_partial(&mut self, storage_id: u32, partial: Option<ObjectHandle>) {
        let Some(handle) = partial else {
            return;
        };
        if let Ok(storage) = self.resolve_storage(storage_id).await
            && let Err(err) = storage.delete(handle).await
        {
            debug!(storage_id, handle = handle.0, %err, "failed to remove partial MTP upload");
        }
    }
}

#[async_trait]
impl MtpSession for UsbMtpSession {
    fn device_name(&self) -> String {
        self.device_name.clone()
    }

    fn capabilities(&self) -> SessionCapabilities {
        self.capabilities
    }

    async fn storages(&mut self) -> VfsResult<Vec<MtpStorage>> {
        self.refresh_storages().await
    }

    async fn list_objects(
        &mut self,
        storage_id: u32,
        parent_handle: Option<u32>,
    ) -> VfsResult<Vec<MtpObject>> {
        let storage = self.resolve_storage(storage_id).await?;
        let parent = parent_handle.map(|handle| ObjectHandle(u64::from(handle)));
        let raw = storage
            .list_objects(parent)
            .await
            .map_err(|err| map_mtp_error(&err))?;
        raw.iter().map(convert_object).collect()
    }

    async fn object_info(&mut self, storage_id: u32, handle: u32) -> VfsResult<MtpObject> {
        let storage = self.resolve_storage(storage_id).await?;
        let info = storage
            .get_object_info(ObjectHandle(u64::from(handle)))
            .await
            .map_err(|err| map_mtp_error(&err))?;
        convert_object(&info)
    }

    async fn read_partial(
        &mut self,
        storage_id: u32,
        handle: u32,
        offset: u64,
        len: u32,
    ) -> VfsResult<Bytes> {
        let supports_partial = self.capabilities.supports_partial_download;
        let storage = self.resolve_storage(storage_id).await?;
        let object = ObjectHandle(u64::from(handle));
        if supports_partial {
            match storage.read_range(object, offset, len).await {
                Ok(bytes) => return Ok(Bytes::from(bytes)),
                Err(MtpError::Unsupported) => {}
                Err(err) => return Err(map_mtp_error(&err)),
            }
        }
        read_via_full_download(storage, object, offset, len).await
    }

    async fn create_folder(
        &mut self,
        storage_id: u32,
        parent_handle: Option<u32>,
        name: &str,
    ) -> VfsResult<u32> {
        let storage = self.resolve_storage(storage_id).await?;
        let parent = parent_handle.map(|handle| ObjectHandle(u64::from(handle)));
        let handle = storage
            .create_folder(parent, name)
            .await
            .map_err(|err| map_mtp_error(&err))?;
        narrow_u32(handle.0, "object handle")
    }

    async fn delete_object(&mut self, storage_id: u32, handle: u32) -> VfsResult<()> {
        let storage = self.resolve_storage(storage_id).await?;
        storage
            .delete(ObjectHandle(u64::from(handle)))
            .await
            .map_err(|err| map_mtp_error(&err))
    }

    async fn move_object(
        &mut self,
        storage_id: u32,
        handle: u32,
        new_storage_id: u32,
        new_parent_handle: Option<u32>,
    ) -> VfsResult<()> {
        let storage = self.resolve_storage(storage_id).await?;
        let parent = new_parent_handle.map_or(ObjectHandle::ROOT, |id| ObjectHandle(u64::from(id)));
        storage
            .move_object(
                ObjectHandle(u64::from(handle)),
                parent,
                Some(StorageId(u64::from(new_storage_id))),
            )
            .await
            .map_err(|err| map_mtp_error(&err))
    }

    async fn rename_object(
        &mut self,
        storage_id: u32,
        handle: u32,
        new_name: &str,
    ) -> VfsResult<()> {
        let storage = self.resolve_storage(storage_id).await?;
        storage
            .rename(ObjectHandle(u64::from(handle)), new_name)
            .await
            .map_err(|err| map_mtp_error(&err))
    }

    async fn upload_begin(
        &mut self,
        storage_id: u32,
        parent_handle: Option<u32>,
        spec: UploadSpec,
        chunk_bytes: u32,
    ) -> VfsResult<Option<u64>> {
        if !self.capabilities.supports_windowed_upload || spec.size == 0 {
            return Ok(None);
        }
        let parent = parent_handle.map(|handle| ObjectHandle(u64::from(handle)));
        // Omit modification time on windowed starts so mtp-rs does not downgrade to a held-open send.
        let info = build_new_object_info(&spec, false);
        let started = {
            let storage = self.resolve_storage(storage_id).await?;
            storage
                .start_upload(parent, info, UploadPacing::FixedWindow(chunk_bytes))
                .await
        };
        let upload = match started {
            Ok(upload) => upload,
            Err(err) => return Err(self.finish_upload_error(storage_id, err).await),
        };
        if !upload.is_windowed() {
            let partial = upload.cancel().await;
            self.cleanup_partial(storage_id, partial).await;
            return Ok(None);
        }
        let upload_id = self.next_upload_id;
        self.next_upload_id = self.next_upload_id.wrapping_add(1);
        self.active_uploads
            .insert(upload_id, ActiveUpload { storage_id, upload });
        Ok(Some(upload_id))
    }

    async fn upload_chunk(&mut self, upload_id: u64, chunk: Bytes) -> VfsResult<()> {
        let active = self
            .active_uploads
            .get_mut(&upload_id)
            .ok_or_else(|| VfsError::InvalidInput("unknown active MTP upload".to_owned()))?;
        let storage_id = active.storage_id;
        if let Err(err) = active.upload.write_chunk(chunk).await {
            self.active_uploads.remove(&upload_id);
            return Err(self.finish_upload_error(storage_id, err).await);
        }
        Ok(())
    }

    async fn upload_finish(&mut self, upload_id: u64) -> VfsResult<u32> {
        let active = self
            .active_uploads
            .remove(&upload_id)
            .ok_or_else(|| VfsError::InvalidInput("unknown active MTP upload".to_owned()))?;
        match active.upload.finish().await {
            Ok(handle) => narrow_u32(handle.0, "object handle"),
            Err(err) => Err(self.finish_upload_error(active.storage_id, err).await),
        }
    }

    async fn upload_abort(&mut self, upload_id: u64) -> VfsResult<()> {
        let Some(active) = self.active_uploads.remove(&upload_id) else {
            return Ok(());
        };
        let partial = active.upload.cancel().await;
        self.cleanup_partial(active.storage_id, partial).await;
        Ok(())
    }

    async fn upload_whole(
        &mut self,
        storage_id: u32,
        parent_handle: Option<u32>,
        spec: UploadSpec,
        file: File,
        chunk_bytes: u32,
    ) -> VfsResult<u32> {
        let parent = parent_handle.map(|handle| ObjectHandle(u64::from(handle)));
        let slice_len = usize::try_from(chunk_bytes)
            .unwrap_or(MAX_STREAM_READ_SLICE)
            .clamp(1, MAX_STREAM_READ_SLICE);
        let data_stream = file_chunk_stream(file, spec.size, slice_len);
        let info = build_new_object_info(&spec, true);
        let outcome = {
            let storage = self.resolve_storage(storage_id).await?;
            storage
                .upload_with_pacing(parent, info, data_stream, UploadPacing::HeldOpen, |_| {
                    ControlFlow::Continue(())
                })
                .await
        };
        match outcome {
            Ok(handle) => narrow_u32(handle.0, "object handle"),
            Err(err) => Err(self.finish_upload_error(storage_id, err).await),
        }
    }
}

#[async_trait]
impl MtpEventSource for UsbMtpEventSource {
    async fn next_event(&mut self) -> VfsResult<MtpEvent> {
        loop {
            let raw = self
                .device
                .next_event()
                .await
                .map_err(|err| map_mtp_error(&err))?;
            if let Some(event) = convert_event(&raw) {
                return Ok(event);
            }
        }
    }
}

async fn read_via_full_download(
    storage: &Storage,
    object: ObjectHandle,
    offset: u64,
    len: u32,
) -> VfsResult<Bytes> {
    let want = usize::try_from(len).unwrap_or(usize::MAX);
    if want == 0 {
        return Ok(Bytes::new());
    }
    let mut download = storage
        .download_with_pacing(object, ByteRange::Full, DownloadPacing::HeldOpen)
        .await
        .map_err(|err| map_mtp_error(&err))?;
    let mut cursor = 0_u64;
    let mut collected = Vec::new();
    let mut reached_eof = true;
    while let Some(chunk_result) = download.next_chunk().await {
        let chunk = chunk_result.map_err(|err| map_mtp_error(&err))?;
        let chunk_len = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        let chunk_end = cursor.saturating_add(chunk_len);
        if chunk_end > offset {
            let start = usize::try_from(offset.saturating_sub(cursor)).unwrap_or(chunk.len());
            let take = (want - collected.len()).min(chunk.len().saturating_sub(start));
            collected.extend_from_slice(&chunk[start..start + take]);
        }
        cursor = chunk_end;
        if collected.len() >= want {
            reached_eof = false;
            break;
        }
    }
    if !reached_eof && let Err(err) = download.cancel(DEFAULT_CANCEL_TIMEOUT).await {
        warn!(handle = object.0, %err, "failed to cancel trailing MTP download stream");
        if err.is_disconnected() {
            return Err(VfsError::NoDevice);
        }
    }
    Ok(Bytes::from(collected))
}

fn file_chunk_stream(
    file: File,
    total_size: u64,
    slice_len: usize,
) -> impl futures_util::Stream<Item = io::Result<Bytes>> + Unpin + Send + 'static {
    Box::pin(stream::unfold(
        (file, total_size),
        move |(mut reader, remaining)| async move {
            if remaining == 0 {
                return None;
            }
            let target = usize::try_from(remaining).map_or(slice_len, |left| left.min(slice_len));
            let mut buf = vec![0_u8; target];
            match reader.read(&mut buf) {
                Ok(0) => Some((
                    Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "spool file truncated during upload",
                    )),
                    (reader, 0),
                )),
                Ok(count) => {
                    buf.truncate(count);
                    let next_remaining =
                        remaining.saturating_sub(u64::try_from(count).unwrap_or(0));
                    Some((Ok(Bytes::from(buf)), (reader, next_remaining)))
                }
                Err(err) => Some((Err(err), (reader, 0))),
            }
        },
    ))
}

fn build_new_object_info(spec: &UploadSpec, include_modified: bool) -> NewObjectInfo {
    let info = NewObjectInfo::file(spec.filename.clone(), spec.size);
    if !include_modified {
        return info;
    }
    match spec
        .modified
        .and_then(|ts| DateTime::from_unix_seconds(ts.secs, UtcOffset::UTC))
    {
        Some(modified) => info.with_modified(modified),
        None => info,
    }
}

fn convert_storage(info: &StorageInfo) -> VfsResult<MtpStorage> {
    Ok(MtpStorage {
        id: narrow_u32(info.id.0, "storage ID")?,
        description: info.description.clone(),
        volume_identifier: info.volume_identifier.clone(),
        total_capacity: info.total_capacity,
        free_space: info.free_space,
        is_writable: info.is_writable,
    })
}

fn convert_object(info: &ObjectInfo) -> VfsResult<MtpObject> {
    let created = info.created.and_then(convert_datetime);
    let modified = info.modified.and_then(convert_datetime).unwrap_or_default();
    Ok(MtpObject {
        handle: narrow_u32(info.handle.0, "object handle")?,
        storage_id: narrow_u32(info.storage_id.0, "storage ID")?,
        parent_handle: narrow_u32(info.parent.0, "parent handle")?,
        filename: info.filename.clone(),
        size: info.size,
        is_dir: info.is_folder(),
        created,
        modified,
    })
}

fn convert_event(event: &DeviceEvent) -> Option<MtpEvent> {
    let to_u32 = |raw: u64, kind: &str| {
        if let Ok(value) = u32::try_from(raw) {
            Some(value)
        } else {
            warn!(raw, kind, "ignored out-of-range MTP event identifier");
            None
        }
    };
    match event {
        DeviceEvent::StoreAdded { storage_id } => {
            to_u32(storage_id.0, "storage").map(MtpEvent::StoreAdded)
        }
        DeviceEvent::StoreRemoved { storage_id } => {
            to_u32(storage_id.0, "storage").map(MtpEvent::StoreRemoved)
        }
        DeviceEvent::StorageInfoChanged { storage_id } => {
            to_u32(storage_id.0, "storage").map(MtpEvent::StorageInfoChanged)
        }
        DeviceEvent::ObjectAdded { handle } => {
            to_u32(handle.0, "object").map(MtpEvent::ObjectAdded)
        }
        DeviceEvent::ObjectRemoved { handle } => {
            to_u32(handle.0, "object").map(MtpEvent::ObjectRemoved)
        }
        DeviceEvent::ObjectInfoChanged { handle } => {
            to_u32(handle.0, "object").map(MtpEvent::ObjectInfoChanged)
        }
        DeviceEvent::DeviceReset => Some(MtpEvent::DeviceReset),
        _ => None,
    }
}

fn convert_datetime(date: DateTime) -> Option<Timestamp> {
    date.to_unix_seconds_with_fallback(UtcOffset::UTC)
        .map(|secs| Timestamp::new(secs, 0))
}

fn narrow_u32(value: u64, label: &str) -> VfsResult<u32> {
    u32::try_from(value)
        .map_err(|_| VfsError::Io(format!("MTP {label} {value:#x} exceeds 32-bit range")))
}

fn map_nusb_error(err: &nusb::Error) -> VfsError {
    match err.kind() {
        nusb::ErrorKind::Busy => {
            VfsError::Io("MTP device is held exclusively by another process".to_owned())
        }
        nusb::ErrorKind::PermissionDenied => VfsError::PermissionDenied,
        nusb::ErrorKind::Disconnected | nusb::ErrorKind::NotFound => VfsError::NoDevice,
        nusb::ErrorKind::Unsupported => VfsError::Unsupported,
        _ => VfsError::Io(err.to_string()),
    }
}

pub fn map_mtp_error(err: &MtpError) -> VfsError {
    match err {
        MtpError::NotFound => VfsError::NotFound,
        MtpError::StaleHandle => VfsError::Stale,
        MtpError::AccessDenied | MtpError::PermissionDenied => VfsError::PermissionDenied,
        MtpError::Unsupported => VfsError::Unsupported,
        MtpError::StorageFull => VfsError::NoSpace,
        MtpError::Cancelled => VfsError::Canceled,
        MtpError::Disconnected | MtpError::NoDevice => VfsError::NoDevice,
        MtpError::Timeout | MtpError::NoAnswer | MtpError::NoAnswerAfterData => VfsError::TimedOut,
        MtpError::AlreadyExists => VfsError::AlreadyExists,
        MtpError::NameTooLong { units } => VfsError::InvalidInput(format!(
            "entry name length {units} exceeds MTP 254 UTF-16 code unit limit"
        )),
        MtpError::InvalidData { message } => VfsError::InvalidInput(message.clone()),
        MtpError::ExclusiveAccess => {
            VfsError::Io("MTP device is held exclusively by another process".to_owned())
        }
        _ => VfsError::Io(err.to_string()),
    }
}
