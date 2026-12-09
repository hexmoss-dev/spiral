#![deny(unsafe_code)]

mod auth;
mod backend;
mod error;
mod host_key;
mod path;
mod ssh_config;
#[cfg(test)]
mod tests;

use std::io;
use std::process::ExitCode;

use spiral_vfs_fuse::{SandboxProfile, run_worker};
use tracing::error;
use tracing_subscriber::EnvFilter;

use crate::backend::SftpFactory;

#[tokio::main]
async fn main() -> ExitCode {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .init();

    if let Err(err) = run_worker(SandboxProfile::Sftp, SftpFactory).await {
        error!(%err, "SFTP mount worker exited with error");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
