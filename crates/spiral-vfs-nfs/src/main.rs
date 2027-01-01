#![deny(unsafe_code)]

mod backend;
mod client;
mod dialect;
mod error;
mod export;
mod handle;
mod nfs4;
mod nfs4_state;
mod types;

#[cfg(test)]
mod tests;

use std::process::ExitCode;
use std::sync::Arc;

use async_trait::async_trait;
use spiral_vfs_common::ExportEntry;
use spiral_vfs_fuse::{
    ConnectRequest, ConnectedBackend, FuseConfig, PromptChannel, SandboxProfile, VfsError,
    WorkerFactory, run_worker,
};
use tokio::sync::Mutex;
use tracing::{debug, error};
use tracing_subscriber::EnvFilter;

use crate::backend::{Nfs3Backend, NfsBackend};
use crate::client::{ActiveMount, connect_mount, list_server_exports};
use crate::nfs4::connect::{connect_v4, list_pseudoroot_exports};
use crate::nfs4::{ActiveNfs4Mount, V4ConnectOutcome};

enum ActiveWorkerMount {
    V3(ActiveMount),
    V4(ActiveNfs4Mount),
}

impl ActiveWorkerMount {
    async fn unmount(self) {
        match self {
            Self::V3(mount) => mount.unmount().await,
            Self::V4(mount) => mount.unmount().await,
        }
    }
}

#[derive(Clone, Default)]
struct NfsFactory {
    active_mount: Arc<Mutex<Option<ActiveWorkerMount>>>,
}

impl NfsFactory {
    async fn unmount_active(&self) {
        let active = self.active_mount.lock().await.take();
        if let Some(mount) = active {
            mount.unmount().await;
        }
    }
}

fn pick_export_error(v3_err: VfsError, v4_err: VfsError) -> VfsError {
    let v4_actionable = matches!(&v4_err, VfsError::PermissionDenied)
        || matches!(&v4_err, VfsError::Io(msg) if msg.contains("insecure"));
    if v4_actionable || v3_err == VfsError::Unsupported {
        v4_err
    } else {
        v3_err
    }
}

#[async_trait]
impl WorkerFactory for NfsFactory {
    type Backend = NfsBackend;

    async fn connect(
        &self,
        request: ConnectRequest,
        _prompts: &mut PromptChannel,
    ) -> Result<ConnectedBackend<Self::Backend>, VfsError> {
        let (backend, active) = match connect_v4(&request.uri, &request.resolved_addrs).await {
            V4ConnectOutcome::Connected(backend, active) => {
                (NfsBackend::V4(*backend), ActiveWorkerMount::V4(active))
            }
            V4ConnectOutcome::Failed(err) => return Err(err),
            V4ConnectOutcome::FallbackToV3(v4_err) => {
                debug!(
                    uri = request.uri.as_str(),
                    %v4_err,
                    "connecting with NFSv3 after NFSv4 fallback"
                );
                let (mounted, active) =
                    connect_mount(&request.uri, &request.resolved_addrs).await?;
                let backend = match Nfs3Backend::new(mounted) {
                    Ok(backend) => backend,
                    Err(err) => {
                        active.unmount().await;
                        return Err(err);
                    }
                };
                (NfsBackend::V3(backend), ActiveWorkerMount::V3(active))
            }
        };
        *self.active_mount.lock().await = Some(active);
        Ok(ConnectedBackend {
            backend,
            events: None,
            fuse_config: FuseConfig::default(),
        })
    }

    async fn list_exports(
        &self,
        request: ConnectRequest,
        _prompts: &mut PromptChannel,
    ) -> Result<Vec<ExportEntry>, VfsError> {
        let v3_err = match list_server_exports(&request.uri, &request.resolved_addrs).await {
            Ok(entries) => return Ok(entries),
            Err(err) => err,
        };
        if matches!(v3_err, VfsError::InvalidInput(_)) {
            return Err(v3_err);
        }
        debug!(
            uri = request.uri.as_str(),
            %v3_err,
            "NFSv3 export listing failed; probing NFSv4 pseudo-root"
        );
        match list_pseudoroot_exports(&request.uri, &request.resolved_addrs).await {
            Ok(entries) => Ok(entries),
            Err(v4_err) => Err(pick_export_error(v3_err, v4_err)),
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

    let factory = NfsFactory::default();
    let outcome = run_worker(SandboxProfile::Network, factory.clone()).await;
    factory.unmount_active().await;
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            error!(%err, "spiral-vfs-nfs exited with error");
            ExitCode::FAILURE
        }
    }
}
