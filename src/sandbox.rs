//! The sandbox everything that reads a file someone else wrote runs in: bubblewrap with a
//! seccomp filter, a check that it works, and runs bounded in time.

use std::os::fd::AsRawFd;

use crate::launch::find_program_in_path;

/// A `bwrap` command line up to (not including) the caller's own binds and `--`, for running
/// helpers over untrusted input. None when bwrap is not installed or the seccomp filter
/// cannot be built, and then the helper is not run at all: everything this sandbox holds
/// reads files chosen by whoever wrote them.
pub(crate) struct Sandbox {
    pub argv: Vec<String>,
    /// Inherited memfd holding the seccomp program named in `argv`.
    pub seccomp: std::fs::File,
}

enum ProcSupport {
    Mounted,
    Omitted,
    Failed,
}

static PROC_SUPPORT: std::sync::OnceLock<ProcSupport> = std::sync::OnceLock::new();
static BWRAP_PATH: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
static SECCOMP_BPF: std::sync::OnceLock<Option<Vec<u8>>> = std::sync::OnceLock::new();

const DENIED_SYSCALLS: &[&str] = &[
    "syslog",
    "uselib",
    "acct",
    "modify_ldt",
    "quotactl",
    "add_key",
    "keyctl",
    "request_key",
    "move_pages",
    "mbind",
    "get_mempolicy",
    "set_mempolicy",
    "migrate_pages",
    "unshare",
    "mount",
    "umount2",
    "pivot_root",
    "chroot",
    "setns",
    "ptrace",
    "personality",
    "perf_event_open",
    "bpf",
    "kexec_load",
    "kexec_file_load",
    "open_by_handle_at",
    "init_module",
    "finit_module",
    "delete_module",
    "swapon",
    "swapoff",
    "sethostname",
    "setdomainname",
    "reboot",
    "vhangup",
    "userfaultfd",
    "process_vm_readv",
    "process_vm_writev",
    "io_uring_setup",
    "io_uring_enter",
    "io_uring_register",
];

fn bwrap_path() -> Option<&'static std::path::Path> {
    BWRAP_PATH
        .get_or_init(|| find_program_in_path("bwrap"))
        .as_deref()
}

fn probe_sandbox() -> &'static ProcSupport {
    PROC_SUPPORT.get_or_init(|| match probe_true(true) {
        Ok(()) => ProcSupport::Mounted,
        Err(err) => {
            if probe_true(false).is_ok() {
                ProcSupport::Omitted
            } else {
                tracing::warn!(
                    "the bubblewrap sandbox does not work here, so thumbnails, previews of \
                     PDFs and archive operations are turned off: {err}"
                );
                ProcSupport::Failed
            }
        }
    })
}

#[cfg(test)]
pub(crate) fn available() -> bool {
    !matches!(probe_sandbox(), ProcSupport::Failed)
}

#[derive(Debug, thiserror::Error)]
enum SandboxError {
    #[error("bwrap (bubblewrap) is not installed")]
    BwrapMissing,
    #[error("the seccomp filter could not be built")]
    SeccompFilter,
    #[error("{0}")]
    ProbeFailed(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

fn probe_true(with_proc: bool) -> Result<(), SandboxError> {
    let Some(sandbox) = build_command("/", with_proc) else {
        return Err(if bwrap_path().is_none() {
            SandboxError::BwrapMissing
        } else {
            SandboxError::SeccompFilter
        });
    };
    let Some(inside) = find_program_in_path("true") else {
        return Ok(());
    };
    let mut cmd = std::process::Command::new(&sandbox.argv[0]);
    cmd.args(&sandbox.argv[1..]).arg("--").arg(&inside);
    let outcome = run_bounded(&mut cmd, sandbox.seccomp, crate::thumbnails::TIMEOUT)?;
    if outcome.ok {
        Ok(())
    } else {
        Err(SandboxError::ProbeFailed(outcome.trouble))
    }
}

pub(crate) fn command(program: &str) -> Option<Sandbox> {
    let with_proc = match probe_sandbox() {
        ProcSupport::Mounted => true,
        ProcSupport::Omitted => false,
        ProcSupport::Failed => return None,
    };
    build_command(program, with_proc)
}

fn build_command(program: &str, with_proc: bool) -> Option<Sandbox> {
    let bwrap = bwrap_path()?;
    // A helper that would run without its filter does not run.
    let seccomp = seccomp_filter()?;
    let mut argv = vec![
        bwrap.to_string_lossy().into_owned(),
        "--seccomp".into(),
        seccomp.as_raw_fd().to_string(),
    ];
    argv.extend(
        [
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--symlink",
            "usr/bin",
            "/bin",
            "--symlink",
            "usr/sbin",
            "/sbin",
            "--ro-bind-try",
            "/etc/ld.so.cache",
            "/etc/ld.so.cache",
            "--ro-bind-try",
            "/etc/alternatives",
            "/etc/alternatives",
        ]
        .into_iter()
        .map(String::from),
    );
    if with_proc {
        argv.push("--proc".into());
        argv.push("/proc".into());
    }
    argv.extend(
        [
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
            "--chdir",
            "/",
            "--unshare-all",
            "--die-with-parent",
            "--new-session",
            "--clearenv",
            "--setenv",
            "HOME",
            "/tmp",
            "--setenv",
            "PATH",
            "/usr/bin:/usr/sbin",
            "--setenv",
            "GIO_USE_VFS",
            "local",
        ]
        .into_iter()
        .map(String::from),
    );
    // Tools outside /usr (uninstalled builds, /opt) must be mapped in as well.
    if program.starts_with('/') && !program.starts_with("/usr/") {
        argv.extend(
            ["--ro-bind", program, program]
                .into_iter()
                .map(String::from),
        );
    }
    Some(Sandbox { argv, seccomp })
}

fn compile_seccomp_bpf() -> Option<Vec<u8>> {
    use libseccomp::{ScmpAction, ScmpArgCompare, ScmpCompareOp, ScmpFilterContext, ScmpSyscall};
    use std::io::{Read, Seek};
    use std::os::fd::FromRawFd;

    let deny = ScmpAction::Errno(libc::EPERM);
    let mut ctx = ScmpFilterContext::new(ScmpAction::Allow).ok()?;
    for name in DENIED_SYSCALLS {
        // Names unknown on this architecture are not filtered.
        if let Ok(sc) = ScmpSyscall::from_name(name) {
            ctx.add_rule(deny, sc).ok()?;
        }
    }
    // clone()/clone3() with CLONE_NEWUSER, and ioctl(TIOCSTI) terminal injection.
    let newuser = libc::CLONE_NEWUSER as u64;
    if let Ok(sc) = ScmpSyscall::from_name("clone") {
        ctx.add_rule_conditional(
            deny,
            sc,
            &[ScmpArgCompare::new(
                0,
                ScmpCompareOp::MaskedEqual(newuser),
                newuser,
            )],
        )
        .ok()?;
    }
    // ENOSYS, not EPERM: glibc then falls back to clone(), which the rule above screens.
    if let Ok(sc) = ScmpSyscall::from_name("clone3") {
        ctx.add_rule(ScmpAction::Errno(libc::ENOSYS), sc).ok()?;
    }
    if let Ok(sc) = ScmpSyscall::from_name("ioctl") {
        ctx.add_rule_conditional(
            deny,
            sc,
            &[ScmpArgCompare::new(1, ScmpCompareOp::Equal, libc::TIOCSTI)],
        )
        .ok()?;
    }
    #[expect(unsafe_code, reason = "memfd_create is only reached through libc")]
    // SAFETY: static NUL-terminated name and valid flags for memfd_create.
    let fd = unsafe { libc::memfd_create(c"spiral-seccomp-build".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    #[expect(unsafe_code, reason = "wrapping newly created memfd in File")]
    // SAFETY: `fd` is a newly created, owned memfd.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    ctx.export_bpf(&mut file).ok()?;
    file.rewind().ok()?;
    let mut bpf = Vec::new();
    file.read_to_end(&mut bpf).ok()?;
    (!bpf.is_empty()).then_some(bpf)
}

fn seccomp_bpf() -> Option<&'static [u8]> {
    SECCOMP_BPF.get_or_init(compile_seccomp_bpf).as_deref()
}

/// BPF program denying the syscalls a thumbnailer has no business making, in a memfd that
/// the child inherits for `bwrap --seccomp`. None when any rule cannot be added: a filter
/// with holes in it is not handed out.
fn seccomp_filter() -> Option<std::fs::File> {
    use std::io::{Seek, Write};
    use std::os::fd::FromRawFd;

    let bpf = seccomp_bpf()?;
    // No MFD_CLOEXEC on purpose: bwrap reads the program through this very fd
    // without losing the posix_spawn fast path; seal the program immutable once written.
    #[expect(unsafe_code, reason = "memfd_create is only reached through libc")]
    // SAFETY: static NUL-terminated name and valid flags for memfd_create.
    let fd = unsafe { libc::memfd_create(c"spiral-seccomp".as_ptr(), libc::MFD_ALLOW_SEALING) };
    if fd < 0 {
        return None;
    }
    #[expect(unsafe_code, reason = "wrapping newly created memfd in File")]
    // SAFETY: `fd` is a newly created, owned memfd.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    file.write_all(bpf).ok()?;
    file.rewind().ok()?;
    let seals = libc::F_SEAL_SEAL | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE;
    #[expect(
        unsafe_code,
        reason = "F_ADD_SEALS is only reached through libc::fcntl"
    )]
    // SAFETY: `file` owns a live memfd created with MFD_ALLOW_SEALING.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_ADD_SEALS, seals) } < 0 {
        return None;
    }
    Some(file)
}

/// Run `cmd` to completion, killing it once it outstays `limit`, and return whether it
/// succeeded along with what it said on stderr. A decoder stuck on a malformed file would
/// otherwise hold one of the few generation slots for the rest of the session.
pub(crate) fn run_bounded(
    cmd: &mut std::process::Command,
    seccomp: std::fs::File,
    limit: std::time::Duration,
) -> std::io::Result<Ran> {
    // No rlimit is set on the child, tempting as one is: a pre-exec hook costs the
    // process its posix_spawn fast path, and forking a window's worth of address space a
    // thousand times over a folder of pictures costs more than the limit is worth. The
    // time limit below is what keeps a helper from running away.
    let child_res = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn();
    // Close the inherited seccomp fd as soon as the child starts so later spawns do not keep it.
    drop(seccomp);
    let mut child = child_res?;
    stand_aside(child.id());
    // Each pipe is drained on a thread of its own: a child that fills one would wait for
    // a reader that is here, waiting for the child.
    let out = drain(child.stdout.take());
    let err = drain(child.stderr.take());
    let deadline = std::time::Instant::now() + limit;
    let mut nap = std::time::Duration::from_millis(1);
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if std::time::Instant::now() >= deadline {
            timed_out = true;
            let _ = child.kill();
            break child.wait()?;
        }
        std::thread::sleep(nap);
        nap = (nap * 2).min(std::time::Duration::from_millis(20));
    };
    let stdout = out.join().unwrap_or_default();
    let stderr = String::from_utf8_lossy(&err.join().unwrap_or_default())
        .trim()
        .to_string();
    Ok(Ran {
        ok: status.success() && !timed_out,
        timed_out,
        stdout,
        trouble: if timed_out {
            format!("gave up after {} s", limit.as_secs())
        } else {
            format!("{status}: {stderr}")
        },
    })
}

/// Put a helper behind the interface for both processor and disk. Several decoders at once
/// will otherwise take a machine over, and the window they are drawing into stops answering
/// while they do. Both are set after the child has started, since a pre-exec hook would cost
/// the fork-free spawn; the child inherits them for whatever it starts in turn.
pub(crate) fn stand_aside(pid: u32) {
    #[expect(
        unsafe_code,
        reason = "setpriority and SYS_ioprio_set are only reached through libc"
    )]
    // SAFETY: both calls take plain integers and change only the scheduling of `pid`, a
    // child of this process; a failure leaves it as it was.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, pid, 10);
        // Idle in the disk queue, which is class 3 in the top three bits of the value.
        libc::syscall(libc::SYS_ioprio_set, 1, pid, 3 << 13);
    }
}

/// How far a sandboxed tool is by what it has read: the `rchar` the kernel keeps for it,
/// which counts every byte it has taken from its input, be that the archive it unpacks or
/// the files it packs.
pub(crate) struct ReadMeter {
    /// The bwrap process that was started here; the tool runs a level or two below it.
    root: u32,
    tool: Option<u32>,
}

impl ReadMeter {
    pub(crate) fn new(root: u32) -> Self {
        Self { root, tool: None }
    }

    /// Bytes the tool has read so far, looking it up among bwrap's descendants the first
    /// time and then reading one small file a call.
    pub(crate) fn bytes(&mut self) -> Option<u64> {
        if self.tool.is_none() {
            self.tool = descendant(self.root, 0);
        }
        rchar(&std::fs::read_to_string(format!("/proc/{}/io", self.tool?)).ok()?)
    }
}

/// The first process under `pid` that is not bwrap itself: bwrap forks once for the
/// namespace and once more for the tool.
fn descendant(pid: u32, depth: u32) -> Option<u32> {
    if depth > 4 {
        return None;
    }
    let children = std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).ok()?;
    for child in children
        .split_ascii_whitespace()
        .filter_map(|p| p.parse().ok())
    {
        let comm = std::fs::read_to_string(format!("/proc/{child}/comm")).unwrap_or_default();
        if comm.trim() != "bwrap" {
            return Some(child);
        }
        if let Some(found) = descendant(child, depth + 1) {
            return Some(found);
        }
    }
    None
}

fn rchar(io: &str) -> Option<u64> {
    io.lines()
        .find_map(|line| line.strip_prefix("rchar:"))?
        .trim()
        .parse()
        .ok()
}

/// What a helper left at `path`, in the directory it could write to, read without taking
/// its word for anything: the name must be a regular file of at most `limit` bytes. A
/// helper that has been taken over by the file it was reading could leave a link to one of
/// the user's files there instead, for this process to read or write through, or a pipe
/// that would hold the reader for good.
pub(crate) fn read_output(path: &std::path::Path, limit: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(limit).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// A new directory in the temporary one that only this user can enter: what is written
/// there is drawn from the user's own files. Not `create_dir_all`: a name another process
/// got to first is refused, not adopted.
pub(crate) fn private_dir(prefix: &str) -> Option<std::path::PathBuf> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "{prefix}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
        .create(&dir)
        .ok()?;
    Some(dir)
}

/// What a bounded run left behind.
pub(crate) struct Ran {
    pub ok: bool,
    pub timed_out: bool,
    pub stdout: Vec<u8>,
    /// What it said for itself when it did not succeed.
    pub trouble: String,
}

fn drain(pipe: Option<impl std::io::Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = pipe {
            let _ = std::io::Read::read_to_end(&mut pipe.take(1024 * 1024), &mut buf);
        }
        buf
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the kernel says a process has read, and nothing taken for it.
    #[test]
    fn what_a_process_has_read() {
        assert_eq!(rchar("rchar: 4096\nwchar: 7\n"), Some(4096));
        assert_eq!(rchar("syscr: 12\nrchar: 0\n"), Some(0));
        assert_eq!(rchar("wchar: 9\n"), None);
        assert_eq!(rchar(""), None);
    }

    /// Only a regular file is read back: a link or a pipe left in its place is refused.
    #[test]
    fn output_is_read_only_from_a_regular_file() {
        let dir = std::env::temp_dir().join(format!("spiral-output-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let (plain, link, pipe) = (dir.join("plain"), dir.join("link"), dir.join("pipe"));
        std::fs::write(&plain, b"pixels").unwrap();
        std::os::unix::fs::symlink(&plain, &link).unwrap();
        let name = std::ffi::CString::new(pipe.as_os_str().as_encoded_bytes()).unwrap();
        #[expect(unsafe_code, reason = "mkfifo is only reached through libc")]
        // SAFETY: `name` is a valid NUL-terminated path inside our temporary directory.
        let rc = unsafe { libc::mkfifo(name.as_ptr(), 0o600) };
        assert_eq!(rc, 0);

        assert_eq!(read_output(&plain, 64).as_deref(), Some(&b"pixels"[..]));
        assert_eq!(read_output(&plain, 3), None, "larger than the limit");
        assert_eq!(read_output(&link, 64), None);
        assert_eq!(read_output(&pipe, 64), None);
        assert_eq!(read_output(&dir, 64), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_command_toggles_proc_mount_while_keeping_isolation() {
        let Some(with_proc) = build_command("/usr/bin/true", true) else {
            return;
        };
        let without_proc = build_command("/usr/bin/true", false).expect("sandbox without proc");
        assert!(with_proc.argv.windows(2).any(|w| w == ["--proc", "/proc"]));
        assert!(!without_proc.argv.iter().any(|arg| arg == "--proc"));
        for required in ["--seccomp", "--unshare-all", "--dev", "--tmpfs"] {
            assert!(
                without_proc.argv.iter().any(|arg| arg == required),
                "missing {required} in sandbox args"
            );
        }
        #[expect(
            unsafe_code,
            reason = "F_GET_SEALS is only reached through libc::fcntl"
        )]
        // SAFETY: `without_proc.seccomp` owns a live memfd.
        let seals = unsafe { libc::fcntl(without_proc.seccomp.as_raw_fd(), libc::F_GET_SEALS) };
        let expected =
            libc::F_SEAL_SEAL | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE;
        assert_eq!(seals & expected, expected, "seccomp memfd must be sealed");
    }

    #[test]
    fn cached_seccomp_bpf_produces_identical_sealed_memfds() {
        use std::io::Read;

        let mut first = seccomp_filter().expect("first seccomp memfd");
        let mut second = seccomp_filter().expect("second seccomp memfd");
        assert_ne!(
            first.as_raw_fd(),
            second.as_raw_fd(),
            "each spawn needs an independent open file description"
        );
        let mut bytes_a = Vec::new();
        let mut bytes_b = Vec::new();
        first.read_to_end(&mut bytes_a).unwrap();
        second.read_to_end(&mut bytes_b).unwrap();
        assert_ne!(bytes_a, Vec::<u8>::new());
        assert_eq!(bytes_a, bytes_b);
        assert_eq!(Some(bytes_a.as_slice()), seccomp_bpf());
    }
}
