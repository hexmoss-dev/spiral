#![deny(unsafe_code)]

mod backend;
mod node;
mod prompt;
mod queue;
mod session;
mod uri;

#[cfg(test)]
mod tests;

use std::time::Duration;

use async_trait::async_trait;
use spiral_vfs_common::ExportEntry;
use spiral_vfs_fuse::{
    ConnectRequest, ConnectedBackend, FuseConfig, PromptChannel, SandboxProfile, SpoolConfig,
    VfsError, WorkerFactory, event_channel, run_worker,
};
use tracing_subscriber::EnvFilter;

use crate::backend::{DEFAULT_TRANSFER_CHUNK_BYTES, MtpBackend};
use crate::prompt::ensure_storages_or_prompt;
use crate::queue::SessionQueue;
use crate::session::open_usb_target;
use crate::uri::parse_device_target;

const MTP_IO_TIMEOUT: Duration = Duration::from_mins(5);

struct MtpWorkerFactory;

#[async_trait]
impl WorkerFactory for MtpWorkerFactory {
    type Backend = MtpBackend;

    async fn connect(
        &self,
        request: ConnectRequest,
        prompts: &mut PromptChannel,
    ) -> Result<ConnectedBackend<Self::Backend>, VfsError> {
        let target = parse_device_target(&request.uri)?;
        let spool_dir = request
            .spool_dir
            .clone()
            .ok_or_else(|| VfsError::InvalidInput("missing spool directory".to_owned()))?;
        let fallback_name = request.uri.display_label();
        let (session, event_source) = open_usb_target(target, fallback_name).await?;
        let (event_tx, event_rx) = event_channel();
        let queue = SessionQueue::spawn(session, event_tx.clone());
        let initial_storages = match ensure_storages_or_prompt(&queue, &request.uri, prompts).await
        {
            Ok(storages) => storages,
            Err(err) => {
                queue.shutdown();
                return Err(err);
            }
        };
        let backend = MtpBackend::with_config(
            queue,
            Some(event_source),
            event_tx,
            Some(initial_storages),
            spool_dir,
            SpoolConfig::default(),
            DEFAULT_TRANSFER_CHUNK_BYTES,
        );
        let fuse_config = FuseConfig {
            io_timeout: MTP_IO_TIMEOUT,
            flush_timeout: None,
            ..FuseConfig::default()
        };
        Ok(ConnectedBackend {
            backend,
            events: Some(event_rx),
            fuse_config,
        })
    }

    async fn list_exports(
        &self,
        _request: ConnectRequest,
        _prompts: &mut PromptChannel,
    ) -> Result<Vec<ExportEntry>, VfsError> {
        Err(VfsError::Unsupported)
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();
    run_worker(SandboxProfile::Usb, MtpWorkerFactory).await?;
    Ok(())
}
