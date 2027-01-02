use std::env;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use landlock::{
    ABI, Access, AccessFs, BitFlags, PathBeneath, PathFd, PathFdError, RestrictSelfAttr, Ruleset,
    RulesetAttr, RulesetCreated, RulesetCreatedAttr, RulesetError, RulesetStatus, Scope,
};
use rustix::fs::{FileType, fstat};
use thiserror::Error;
use tracing::{debug, info, warn};

const LANDLOCK_ABI: ABI = ABI::V9;

const NETWORK_READ_ONLY_PATHS: &[&str] = &[
    "/etc/ssl",
    "/etc/pki",
    "/etc/ca-certificates",
    "/var/lib/ca-certificates",
    "/usr/share/pki",
    "/usr/share/ca-certificates",
    "/etc/resolv.conf",
    "/etc/hosts",
    "/etc/host.conf",
    "/etc/nsswitch.conf",
    "/etc/gai.conf",
    "/etc/services",
    "/etc/mdns.allow",
    "/etc/ld.so.cache",
    "/lib",
    "/lib64",
    "/usr/lib",
    "/usr/lib64",
];

// Resolver daemon directories need WriteFile and ResolveUnix for connect(2) on Unix sockets plus read access for resolv.conf.
const NETWORK_RESOLVER_SOCKET_DIRS: &[&str] =
    &["/run/systemd/resolve", "/run/avahi-daemon", "/run/nscd"];

const USB_READ_WRITE_PATHS: &[&str] = &["/dev/bus/usb"];
const USB_READ_ONLY_PATHS: &[&str] = &["/sys/bus/usb", "/sys/devices", "/run/udev/data"];

#[cfg(any(
    target_arch = "x86_64",
    target_arch = "aarch64",
    target_arch = "riscv64"
))]
const BLOCKED_SYSCALLS: &[libc::c_long] = &[
    libc::SYS_execve,
    libc::SYS_execveat,
    libc::SYS_ptrace,
    libc::SYS_process_vm_readv,
    libc::SYS_process_vm_writev,
    libc::SYS_mount,
    libc::SYS_umount2,
    libc::SYS_pivot_root,
    libc::SYS_chroot,
    libc::SYS_setuid,
    libc::SYS_setgid,
    libc::SYS_setreuid,
    libc::SYS_setregid,
    libc::SYS_setresuid,
    libc::SYS_setresgid,
    libc::SYS_setgroups,
    libc::SYS_capset,
    libc::SYS_unshare,
    libc::SYS_setns,
    libc::SYS_init_module,
    libc::SYS_finit_module,
    libc::SYS_delete_module,
    libc::SYS_kexec_load,
    libc::SYS_kexec_file_load,
    libc::SYS_reboot,
    libc::SYS_swapon,
    libc::SYS_swapoff,
    libc::SYS_bpf,
    libc::SYS_perf_event_open,
    libc::SYS_userfaultfd,
    libc::SYS_io_uring_setup,
    libc::SYS_keyctl,
    libc::SYS_add_key,
    libc::SYS_request_key,
    libc::SYS_open_by_handle_at,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxProfile {
    Network,
    Sftp,
    Usb,
}

#[derive(Debug, Clone)]
pub struct SandboxPaths {
    pub spool_dir: Option<PathBuf>,
    pub ssh_dir: Option<PathBuf>,
    pub ssh_auth_sock: Option<PathBuf>,
}

impl SandboxPaths {
    pub fn from_env(spool_dir: Option<PathBuf>) -> Self {
        let ssh_dir = env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .map(|home| PathBuf::from(home).join(".ssh"));
        let ssh_auth_sock = env::var_os("SSH_AUTH_SOCK")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        Self {
            spool_dir,
            ssh_dir,
            ssh_auth_sock,
        }
    }
}

#[derive(Debug, Error)]
pub enum SandboxError {
    #[error("failed to enable PR_SET_NO_NEW_PRIVS: {0}")]
    NoNewPrivs(rustix::io::Errno),
    #[error("failed to apply Landlock ruleset: {0}")]
    Landlock(#[from] RulesetError),
    #[error("failed to open sandbox path descriptor: {0}")]
    PathFd(#[from] PathFdError),
    #[error("failed to apply seccomp filter: {0}")]
    Seccomp(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxStatus {
    pub landlock_enforced: bool,
    pub landlock_all_threads: bool,
}

pub fn apply_sandbox(
    profile: SandboxProfile,
    paths: &SandboxPaths,
) -> Result<SandboxStatus, SandboxError> {
    rustix::thread::set_no_new_privs(true).map_err(SandboxError::NoNewPrivs)?;
    let status = apply_landlock(profile, paths)?;
    apply_seccomp(profile)?;
    Ok(status)
}

fn apply_landlock(
    profile: SandboxProfile,
    paths: &SandboxPaths,
) -> Result<SandboxStatus, SandboxError> {
    let all_fs = AccessFs::from_all(LANDLOCK_ABI);
    let read_only = AccessFs::from_read(LANDLOCK_ABI) & !AccessFs::Execute;
    let read_write = (AccessFs::from_read(LANDLOCK_ABI) | AccessFs::from_write(LANDLOCK_ABI))
        & !(AccessFs::Execute | AccessFs::ResolveUnix);
    let file_mask = AccessFs::from_file(LANDLOCK_ABI);

    let mut ruleset = Ruleset::default()
        .handle_access(all_fs)?
        .scope(Scope::AbstractUnixSocket)?
        .create()?;
    if let Some(spool_dir) = &paths.spool_dir {
        ruleset = add_optional_rule(ruleset, spool_dir, read_write, read_write & file_mask)?;
    }

    let resolver_socket_access =
        AccessFs::ReadDir | AccessFs::ReadFile | AccessFs::WriteFile | AccessFs::ResolveUnix;

    match profile {
        SandboxProfile::Network => {
            ruleset = add_path_list(ruleset, NETWORK_READ_ONLY_PATHS, read_only, file_mask)?;
            ruleset = add_path_list(
                ruleset,
                NETWORK_RESOLVER_SOCKET_DIRS,
                resolver_socket_access,
                file_mask,
            )?;
        }
        SandboxProfile::Sftp => {
            ruleset = add_path_list(ruleset, NETWORK_READ_ONLY_PATHS, read_only, file_mask)?;
            ruleset = add_path_list(
                ruleset,
                NETWORK_RESOLVER_SOCKET_DIRS,
                resolver_socket_access,
                file_mask,
            )?;
            if let Some(ssh_dir) = &paths.ssh_dir {
                ruleset = add_optional_rule(ruleset, ssh_dir, read_only, read_only & file_mask)?;
            }
            if let Some(agent_sock) = &paths.ssh_auth_sock {
                let sock_access =
                    (AccessFs::ReadFile | AccessFs::WriteFile | AccessFs::ResolveUnix) & file_mask;
                ruleset = add_optional_rule(ruleset, agent_sock, sock_access, sock_access)?;
            }
        }
        SandboxProfile::Usb => {
            let dev_rw =
                AccessFs::ReadDir | AccessFs::ReadFile | AccessFs::WriteFile | AccessFs::IoctlDev;
            ruleset = add_path_list(ruleset, USB_READ_WRITE_PATHS, dev_rw, file_mask)?;
            ruleset = add_path_list(ruleset, USB_READ_ONLY_PATHS, read_only, file_mask)?;
        }
    }

    let status = ruleset
        .all_threads(true)?
        .no_new_privs(true)
        .restrict_self()?;
    match status.ruleset {
        RulesetStatus::FullyEnforced => debug!(?profile, "landlock fully enforced"),
        RulesetStatus::PartiallyEnforced => info!(?profile, "landlock partially enforced"),
        RulesetStatus::NotEnforced => {
            warn!(
                ?profile,
                "landlock unsupported by kernel; continuing with seccomp"
            );
        }
    }
    let landlock_enforced = status.ruleset != RulesetStatus::NotEnforced;
    if landlock_enforced && !status.all_threads {
        warn!(
            ?profile,
            "landlock cross-thread sync unavailable; only the calling thread was restricted"
        );
    }
    Ok(SandboxStatus {
        landlock_enforced,
        landlock_all_threads: status.all_threads,
    })
}

fn add_path_list(
    mut ruleset: RulesetCreated,
    paths: &[&str],
    dir_access: BitFlags<AccessFs>,
    file_mask: BitFlags<AccessFs>,
) -> Result<RulesetCreated, SandboxError> {
    let file_access = dir_access & file_mask;
    for raw in paths {
        ruleset = add_optional_rule(ruleset, Path::new(raw), dir_access, file_access)?;
    }
    Ok(ruleset)
}

fn add_optional_rule(
    ruleset: RulesetCreated,
    path: &Path,
    dir_access: BitFlags<AccessFs>,
    file_access: BitFlags<AccessFs>,
) -> Result<RulesetCreated, SandboxError> {
    let fd = match PathFd::new(path) {
        Ok(fd) => fd,
        Err(PathFdError::OpenCall { source, .. })
            if matches!(
                source.kind(),
                ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::PermissionDenied
            ) =>
        {
            debug!(path = %path.display(), error = %source, "skipping unavailable sandbox path");
            return Ok(ruleset);
        }
        Err(err) => return Err(SandboxError::PathFd(err)),
    };
    let is_dir =
        fstat(&fd).is_ok_and(|stat| FileType::from_raw_mode(stat.st_mode) == FileType::Directory);
    let access = if is_dir { dir_access } else { file_access };
    Ok(ruleset.add_rule(PathBeneath::new(fd, access))?)
}

#[cfg(any(
    target_arch = "x86_64",
    target_arch = "aarch64",
    target_arch = "riscv64"
))]
fn apply_seccomp(profile: SandboxProfile) -> Result<(), SandboxError> {
    use std::collections::BTreeMap;

    use seccompiler::{
        BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
        SeccompRule, TargetArch,
    };

    let map_err = |err: &dyn std::fmt::Display| SandboxError::Seccomp(err.to_string());
    let arch = TargetArch::try_from(env::consts::ARCH).map_err(|err| map_err(&err))?;
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = BLOCKED_SYSCALLS
        .iter()
        .map(|&syscall| (syscall, Vec::new()))
        .collect();

    if profile == SandboxProfile::Usb {
        let block_family = |family: libc::c_int| -> Result<SeccompRule, SandboxError> {
            let cond = SeccompCondition::new(
                0,
                SeccompCmpArgLen::Dword,
                SeccompCmpOp::Eq,
                u64::from(family.cast_unsigned()),
            )
            .map_err(|err| map_err(&err))?;
            SeccompRule::new(vec![cond]).map_err(|err| map_err(&err))
        };
        rules.insert(
            libc::SYS_socket,
            vec![block_family(libc::AF_INET)?, block_family(libc::AF_INET6)?],
        );
    }

    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::Errno(libc::EPERM.cast_unsigned()),
        arch,
    )
    .map_err(|err| map_err(&err))?;
    let program: BpfProgram = filter.try_into().map_err(|err| map_err(&err))?;
    seccompiler::apply_filter_all_threads(&program).map_err(|err| map_err(&err))
}

#[cfg(not(any(
    target_arch = "x86_64",
    target_arch = "aarch64",
    target_arch = "riscv64"
)))]
fn apply_seccomp(profile: SandboxProfile) -> Result<(), SandboxError> {
    warn!(
        ?profile,
        arch = env::consts::ARCH,
        "seccomp filter unavailable on architecture"
    );
    Ok(())
}
