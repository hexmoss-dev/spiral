use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::{Either, select, select_all};
use futures_util::stream::LocalBoxStream;
use spiral_vfs_common::{BUS_NAME, MANAGER_INTERFACE, OBJECT_PATH};

use super::client::{reset_discovery_applied, session_connection};
use super::{VfsError, VfsEvent};

const SIGNAL_COALESCE_DELAY: Duration = Duration::from_millis(80);

#[derive(Clone, Copy, PartialEq, Eq)]
enum SignalKind {
    Changed,
    MountLost,
    DiscoveryChanged,
    OwnerChanged,
}

type TaggedStream = (SignalKind, LocalBoxStream<'static, zbus::Message>);

#[derive(Default)]
struct CoalescedSignals {
    mounts_changed: bool,
    discovery_changed: bool,
    restarted: bool,
    lost: Vec<(String, String)>,
}

impl CoalescedSignals {
    fn is_empty(&self) -> bool {
        !self.mounts_changed && !self.discovery_changed && !self.restarted && self.lost.is_empty()
    }

    fn record(&mut self, kind: SignalKind, message: &zbus::Message) {
        match kind {
            SignalKind::Changed => self.mounts_changed = true,
            SignalKind::MountLost => {
                if let Ok((id, reason)) = message.body().deserialize::<(String, String)>() {
                    self.lost.push((id, reason));
                }
                self.mounts_changed = true;
            }
            SignalKind::DiscoveryChanged => self.discovery_changed = true,
            SignalKind::OwnerChanged => {
                if let Ok((_, _, new_owner)) =
                    message.body().deserialize::<(String, String, String)>()
                    && !new_owner.is_empty()
                {
                    self.restarted = true;
                    self.mounts_changed = true;
                    self.discovery_changed = true;
                }
            }
        }
    }

    fn flush(&mut self, on_event: &impl Fn(VfsEvent)) {
        for (id, reason) in self.lost.drain(..) {
            on_event(VfsEvent::MountLost { id, reason });
        }
        if std::mem::take(&mut self.restarted) {
            on_event(VfsEvent::DaemonRestarted);
        }
        if std::mem::take(&mut self.mounts_changed) {
            on_event(VfsEvent::MountsChanged);
        }
        if std::mem::take(&mut self.discovery_changed) {
            on_event(VfsEvent::DiscoveryChanged);
        }
    }
}

/// Subscribes to `org.hexmoss.Spiral.Vfs1.Manager` signals, draining all
/// streams continuously and coalescing bursts before notifying `on_event`.
pub fn watch_signals(on_event: impl Fn(VfsEvent) + 'static) -> meridian_loop::Task {
    meridian_loop::Task::start(async move {
        if let Err(err) = run_signal_watch(on_event).await {
            tracing::debug!("vfs signal watcher stopped: {err}");
        }
    })
}

async fn subscribe_signals(conn: &zbus::Connection) -> Result<Vec<TaggedStream>, VfsError> {
    let proxy: zbus::Proxy<'_> = zbus::proxy::Builder::new(conn)
        .destination(BUS_NAME)?
        .path(OBJECT_PATH)?
        .interface(MANAGER_INTERFACE)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    let dbus = zbus::fdo::DBusProxy::new(conn).await?;
    let changed = proxy.receive_signal("Changed").await?;
    let lost = proxy.receive_signal("MountLost").await?;
    let discovery = proxy.receive_signal("DiscoveryChanged").await?;
    let owner = dbus
        .receive_name_owner_changed_with_args(&[(0, BUS_NAME)])
        .await?;
    Ok(vec![
        (SignalKind::Changed, changed.boxed_local()),
        (SignalKind::MountLost, lost.boxed_local()),
        (SignalKind::DiscoveryChanged, discovery.boxed_local()),
        (
            SignalKind::OwnerChanged,
            owner.map(|sig| sig.message().clone()).boxed_local(),
        ),
    ])
}

fn apply_stream_item(
    streams: &mut Vec<TaggedStream>,
    pending: &mut CoalescedSignals,
    index: usize,
    item: Option<zbus::Message>,
) {
    let kind = streams[index].0;
    match item {
        Some(message) => pending.record(kind, &message),
        None => drop(streams.remove(index)),
    }
}

async fn run_signal_watch(on_event: impl Fn(VfsEvent)) -> Result<(), VfsError> {
    let conn = session_connection().await?;
    let mut streams = subscribe_signals(&conn).await?;
    let mut pending = CoalescedSignals::default();
    while !streams.is_empty() {
        let next_msg = select_all(streams.iter_mut().map(|(_, stream)| stream.next()));
        if pending.is_empty() {
            let (item, index, _) = next_msg.await;
            apply_stream_item(&mut streams, &mut pending, index, item);
            continue;
        }
        let wait = std::pin::pin!(meridian_loop::sleep(SIGNAL_COALESCE_DELAY));
        match select(next_msg, wait).await {
            Either::Left(((item, index, _), _)) => {
                apply_stream_item(&mut streams, &mut pending, index, item);
            }
            Either::Right(_) => {
                if pending.restarted {
                    reset_discovery_applied();
                }
                pending.flush(&on_event);
            }
        }
    }
    Ok(())
}
