#![deny(unsafe_code)]

mod attr;
mod auth;
mod backend;
mod catalog;
mod error;
mod io;
mod path;
mod session;

#[cfg(test)]
mod tests;

use std::process::ExitCode;

use spiral_vfs_fuse::{SandboxProfile, run_worker};
use tracing::error;
use tracing_subscriber::EnvFilter;

use crate::backend::SmbWorkerFactory;

#[tokio::main]
async fn main() -> ExitCode {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    if let Err(err) = run_worker(SandboxProfile::Network, SmbWorkerFactory).await {
        error!(%err, "SMB worker exited with error");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
