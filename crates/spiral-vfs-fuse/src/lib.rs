#![deny(unsafe_code)]

pub mod backend;
pub mod cache;
pub mod error;
pub mod fs;
pub mod inode;
pub mod name;
pub mod resolve;
pub mod retry;
pub mod sandbox;
pub mod spool;
pub mod worker;

#[cfg(test)]
mod tests;

pub use backend::{
    BackendCapabilities, BackendEvent, DirEntry, EventReceiver, EventSender, FsStats, NodeAttr,
    NodeKind, OpenHandle, ReadHandle, RemoteId, SetAttr, Timestamp, VfsBackend, WriteHandle,
    event_channel,
};
pub use error::{VfsError, VfsResult};
pub use fs::{FuseAdapter, FuseConfig, build_mount_options};
pub use inode::ROOT_INO;
pub use name::{validate_entry_name, validate_os_entry_name};
pub use resolve::{order_fallback_addrs, resolve_host_addrs, resolve_host_addrs_blocking};
pub use retry::{BackoffConfig, reconnect_with_backoff};
pub use sandbox::{SandboxError, SandboxPaths, SandboxProfile, SandboxStatus, apply_sandbox};
pub use spool::{SpoolConfig, SpoolFile};
pub use worker::{
    ConnectRequest, ConnectedBackend, PromptChannel, WorkerError, WorkerFactory, run_worker,
    run_worker_with_stream,
};
