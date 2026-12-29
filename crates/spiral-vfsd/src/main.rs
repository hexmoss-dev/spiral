#![deny(unsafe_code)]

mod discovery;
mod error;
mod known_hosts;
mod manager;
mod mdns;
mod proc_mount;
mod secrets;
mod usb_mtp;
mod worker_spawn;
mod wsdd;

#[cfg(test)]
mod tests;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use calloop::channel::{self, Event as ChannelEvent};
use calloop::futures::{Scheduler, executor};
use calloop::signals::{Signal, Signals};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, LoopHandle, RegistrationToken};
use spiral_vfs_common::{BUS_NAME, OBJECT_PATH, mount_root, spool_root, state_dir};
use tracing::{error, info};
use tracing_subscriber::EnvFilter;
use zbus::connection::Builder;

use crate::discovery::DiscoveryHub;
use crate::manager::dbus::{VfsManager, emit_discovery_changed, watch_name_owners};
use crate::manager::{ActivitySnapshot, RuntimePaths, Supervisor};
use crate::usb_mtp::run_usb_mtp_monitor;

const IDLE_SHUTDOWN_TIMEOUT: Duration = Duration::from_mins(1);

type BoxedTask = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

enum LoopEvent {
    Activity(ActivitySnapshot),
    Spawn(BoxedTask),
}

struct LoopState {
    handle: LoopHandle<'static, Self>,
    scheduler: Scheduler<()>,
    idle_timer: Option<RegistrationToken>,
    should_exit: bool,
    exit_reason: &'static str,
}

impl LoopState {
    fn update_idle(&mut self, snapshot: ActivitySnapshot) {
        if snapshot.is_idle() {
            if self.idle_timer.is_none()
                && let Ok(token) = self.handle.insert_source(
                    Timer::from_duration(IDLE_SHUTDOWN_TIMEOUT),
                    |_, (), state| {
                        state.exit_reason = "idle timeout";
                        state.should_exit = true;
                        TimeoutAction::Drop
                    },
                )
            {
                self.idle_timer = Some(token);
            }
        } else if let Some(token) = self.idle_timer.take() {
            self.handle.remove(token);
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    init_tracing();
    #[expect(
        deprecated,
        reason = "workspace rustls enables ring as its sole crypto provider"
    )]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let paths = RuntimePaths {
        mount_root: mount_root()?,
        state_dir: state_dir()?,
        spool_root: spool_root()?,
    };
    let mut event_loop: EventLoop<'static, LoopState> = EventLoop::try_new()?;
    let (exec, scheduler) = executor::<()>()?;
    let (event_tx, event_rx) = channel::channel::<LoopEvent>();
    let (usb_stop_tx, usb_stop_rx) = async_channel::bounded::<()>(1);
    let (connection, supervisor) = async_io::block_on(start_service(paths, event_tx, usb_stop_rx))?;

    let handle = event_loop.handle();
    handle.insert_source(exec, |(), (), _| {})?;
    register_loop_sources(&handle, event_rx)?;
    let mut state = LoopState {
        handle,
        scheduler,
        idle_timer: None,
        should_exit: false,
        exit_reason: "",
    };
    state.update_idle(supervisor.activity_snapshot());

    while !state.should_exit {
        event_loop.dispatch(None, &mut state)?;
    }
    info!(reason = state.exit_reason, "shutting down spiral-vfsd");
    drop(usb_stop_tx);
    async_io::block_on(async {
        supervisor.shutdown().await;
        if let Err(err) = connection.release_name(BUS_NAME).await {
            error!(%err, "failed to release D-Bus name on shutdown");
        }
    });
    Ok(())
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
}

async fn start_service(
    paths: RuntimePaths,
    event_tx: channel::Sender<LoopEvent>,
    usb_stop_rx: async_channel::Receiver<()>,
) -> zbus::Result<(zbus::Connection, Arc<Supervisor>)> {
    let (disc_tx, disc_rx) = async_channel::unbounded::<()>();
    let discovery = DiscoveryHub::new(Arc::new(move || {
        let _ = disc_tx.try_send(());
    }));
    let connection = Builder::session().build().await?;
    let activity_tx = event_tx.clone();
    let spawn_tx = event_tx.clone();
    let supervisor = Supervisor::new(
        paths,
        connection.clone(),
        Arc::clone(&discovery),
        Arc::new(move |snapshot| {
            let _ = activity_tx.send(LoopEvent::Activity(snapshot));
        }),
        Arc::new(move |task| {
            let _ = spawn_tx.send(LoopEvent::Spawn(task));
        }),
    );
    supervisor.recover_mounts().await;

    let owner_conn = connection.clone();
    let owner_sup = Arc::clone(&supervisor);
    let _ = event_tx.send(LoopEvent::Spawn(Box::pin(watch_name_owners(
        owner_conn, owner_sup,
    ))));

    let disc_conn = connection.clone();
    let _ = event_tx.send(LoopEvent::Spawn(Box::pin(async move {
        while disc_rx.recv().await.is_ok() {
            emit_discovery_changed(&disc_conn).await;
        }
    })));

    let _ = event_tx.send(LoopEvent::Spawn(Box::pin(run_usb_mtp_monitor(
        discovery,
        usb_stop_rx,
    ))));

    connection
        .object_server()
        .at(OBJECT_PATH, VfsManager::new(Arc::clone(&supervisor)))
        .await?;
    connection.request_name(BUS_NAME).await?;
    Ok((connection, supervisor))
}

fn register_loop_sources(
    handle: &LoopHandle<'static, LoopState>,
    event_rx: channel::Channel<LoopEvent>,
) -> Result<(), Box<dyn std::error::Error>> {
    let signals = Signals::new(&[Signal::SIGTERM, Signal::SIGINT])?;
    handle.insert_source(signals, |event, (), state| {
        state.exit_reason = match event.signal() {
            Signal::SIGTERM => "SIGTERM",
            Signal::SIGINT => "SIGINT",
            _ => "signal",
        };
        state.should_exit = true;
    })?;
    handle.insert_source(event_rx, |event, (), state| match event {
        ChannelEvent::Msg(LoopEvent::Activity(snapshot)) => state.update_idle(snapshot),
        ChannelEvent::Msg(LoopEvent::Spawn(task)) => {
            if let Err(err) = state.scheduler.schedule(task) {
                error!(%err, "failed to schedule background task on event loop");
            }
        }
        ChannelEvent::Closed => {
            state.exit_reason = "event channel closed";
            state.should_exit = true;
        }
    })?;
    Ok(())
}
