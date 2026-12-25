use std::sync::{Arc, Mutex};
use std::time::Duration;

use spiral_vfs_fuse::{BackendEvent, EventSender, VfsError};
use tokio::sync::watch;
use tracing::{debug, warn};

use super::BackendState;
use crate::node::{NodeId, parent_node_id};
use crate::queue::SessionQueue;
use crate::session::{MtpEvent, MtpEventSource};

const EVENT_ERROR_BACKOFF: Duration = Duration::from_millis(500);
const MAX_CONSECUTIVE_EVENT_ERRORS: u8 = 5;

pub(super) async fn event_loop<E: MtpEventSource>(
    mut source: E,
    queue: SessionQueue,
    state: Arc<Mutex<BackendState>>,
    events: EventSender,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut consecutive_errors = 0_u8;
    loop {
        if *shutdown.borrow() {
            break;
        }
        let event = tokio::select! {
            biased;
            _ = shutdown.changed() => break,
            () = events.closed() => break,
            next = source.next_event() => next,
        };
        match event {
            Ok(MtpEvent::DeviceReset) => {
                queue.trigger_disconnect("MTP device reset session");
                break;
            }
            Ok(device_event) => {
                consecutive_errors = 0;
                apply_mtp_event(device_event, &queue, &state, &events).await;
            }
            Err(VfsError::NoDevice) => {
                queue.trigger_disconnect("MTP USB device removed");
                break;
            }
            Err(VfsError::Unsupported) => {
                debug!("MTP device does not expose an interrupt event stream");
                break;
            }
            Err(VfsError::TimedOut | VfsError::Canceled) => {
                consecutive_errors = 0;
            }
            Err(err) => {
                consecutive_errors = consecutive_errors.saturating_add(1);
                warn!(%err, consecutive_errors, "MTP interrupt event read failed");
                if consecutive_errors >= MAX_CONSECUTIVE_EVENT_ERRORS {
                    break;
                }
                tokio::time::sleep(EVENT_ERROR_BACKOFF).await;
            }
        }
    }
}

async fn apply_mtp_event(
    event: MtpEvent,
    queue: &SessionQueue,
    state: &Mutex<BackendState>,
    events: &EventSender,
) {
    match event {
        MtpEvent::StoreAdded(storage_id) => apply_store_change(state, events, storage_id, false),
        MtpEvent::StoreRemoved(storage_id) => apply_store_change(state, events, storage_id, true),
        MtpEvent::StorageInfoChanged(storage_id) => {
            if let Ok(mut guard) = state.lock() {
                guard.storages = None;
            }
            let _ = events.send(BackendEvent::InvalidateInode {
                id: NodeId::Storage(storage_id).to_remote_id(),
            });
        }
        MtpEvent::ObjectAdded(handle) | MtpEvent::ObjectInfoChanged(handle) => {
            apply_object_updated(queue, state, events, handle).await;
        }
        MtpEvent::ObjectRemoved(handle) => apply_object_removed(state, events, handle),
        MtpEvent::DeviceReset => {}
    }
}

fn apply_store_change(
    state: &Mutex<BackendState>,
    events: &EventSender,
    storage_id: u32,
    removed: bool,
) {
    if let Ok(mut guard) = state.lock() {
        guard.prune_storage(storage_id);
    }
    let storage_node = NodeId::Storage(storage_id).to_remote_id();
    invalidate_root(events);
    if removed {
        let _ = events.send(BackendEvent::InvalidateInode {
            id: storage_node.clone(),
        });
    }
    let _ = events.send(BackendEvent::InvalidateDir { id: storage_node });
}

async fn apply_object_updated(
    queue: &SessionQueue,
    state: &Mutex<BackendState>,
    events: &EventSender,
    handle: u32,
) {
    match queue.object_info(0, handle).await {
        Ok(object) => {
            if let Ok(mut guard) = state.lock() {
                guard
                    .object_parents
                    .insert(handle, (object.storage_id, object.parent_handle));
            }
            invalidate_object_and_parent(events, object.storage_id, object.parent_handle, handle);
        }
        Err(VfsError::NoDevice) => {}
        Err(_) => invalidate_known_storages(state, events),
    }
}

fn apply_object_removed(state: &Mutex<BackendState>, events: &EventSender, handle: u32) {
    let known = state.lock().ok().and_then(|mut guard| {
        let found = guard.object_parents.remove(&handle);
        if let Some((storage_id, _)) = found {
            guard.prune_handle(storage_id, handle);
        }
        found
    });
    match known {
        Some((storage_id, parent_handle)) => {
            invalidate_object_and_parent(events, storage_id, parent_handle, handle);
        }
        None => invalidate_known_storages(state, events),
    }
}

fn invalidate_root(events: &EventSender) {
    let root = NodeId::Root.to_remote_id();
    let _ = events.send(BackendEvent::InvalidateDir { id: root.clone() });
    let _ = events.send(BackendEvent::InvalidateInode { id: root });
}

fn invalidate_object_and_parent(
    events: &EventSender,
    storage_id: u32,
    parent_handle: u32,
    handle: u32,
) {
    let _ = events.send(BackendEvent::InvalidateDir {
        id: parent_node_id(storage_id, parent_handle).to_remote_id(),
    });
    let _ = events.send(BackendEvent::InvalidateInode {
        id: NodeId::Object { storage_id, handle }.to_remote_id(),
    });
}

fn invalidate_known_storages(state: &Mutex<BackendState>, events: &EventSender) {
    let storage_ids: Vec<u32> = state
        .lock()
        .ok()
        .and_then(|guard| {
            guard
                .storages
                .as_ref()
                .map(|items| items.iter().map(|(_, storage)| storage.id).collect())
        })
        .unwrap_or_default();
    if storage_ids.is_empty() {
        invalidate_root(events);
        return;
    }
    for storage_id in storage_ids {
        let _ = events.send(BackendEvent::InvalidateDir {
            id: NodeId::Storage(storage_id).to_remote_id(),
        });
    }
}
