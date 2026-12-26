#![deny(unsafe_code)]

pub mod dbus;
pub mod ipc;
pub mod paths;
pub mod scheme;
pub mod state;
pub mod uri;

pub const BUS_NAME: &str = "org.hexmoss.Spiral.Vfs1";
pub const OBJECT_PATH: &str = "/org/hexmoss/Spiral/Vfs1";
pub const MANAGER_INTERFACE: &str = "org.hexmoss.Spiral.Vfs1.Manager";
pub const PROMPT_INTERFACE: &str = "org.hexmoss.Spiral.Vfs1.Prompt";

pub use dbus::{
    AuthScope, DiscoveredEntry, ExportEntry, HostKeyStatus, MountInfo, PromptKind, PromptReply,
    PromptRequest, caller_allowed, control_peer_allowed, is_own_process_sandboxed, is_sandboxed_at,
    is_sandboxed_pid,
};
pub use ipc::{
    BOOTSTRAP_FD_FLAG, BootstrapPayload, ControlRequest, ControlResponse, Credentials, IpcError,
    MAX_FRAME_LEN, SupervisorToWorker, WorkerCapabilities, WorkerMode, WorkerToSupervisor,
    create_bootstrap_socketpair, decode_frame, encode_frame, parse_bootstrap_fd, parse_frame_len,
    read_frame, set_cloexec, write_frame,
};
pub use paths::{
    PathError, ensure_private_dir, is_remote_path, mount_root, read_to_string_bounded, spool_root,
    state_dir,
};
pub use scheme::{
    FSTYPE_DAV, FSTYPE_DAVS, FSTYPE_MTP, FSTYPE_NFS, FSTYPE_SFTP, FSTYPE_SMB, Scheme,
    SchemeParseError, is_managed_fstype, scheme_from_fstype, tag_from_fstype,
};
pub use state::{
    MountRecord, StateError, list_mount_records, parse_proc_stat_start_ticks, process_start_ticks,
    read_mount_record, remove_mount_record, write_mount_record,
};
pub use uri::{RemoteUri, UriError};
