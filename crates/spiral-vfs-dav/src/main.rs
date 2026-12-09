#![deny(unsafe_code)]

use spiral_vfs_dav::{DavFactory, install_crypto_provider};
use spiral_vfs_fuse::{SandboxProfile, run_worker};
use tracing_subscriber::EnvFilter;

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    install_crypto_provider();
    run_worker(SandboxProfile::Network, DavFactory).await?;
    Ok(())
}
