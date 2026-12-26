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
    let expected = libc::F_SEAL_SEAL | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE;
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

#[test]
fn private_dir_uses_unpredictable_0700_name_despite_seq_collision() {
    use std::os::unix::fs::PermissionsExt as _;

    let prefix = "spiral-private-dir-collision";
    let squatted = std::env::temp_dir().join(format!("{prefix}-{}-0", std::process::id()));
    let _ = std::fs::remove_dir_all(&squatted);
    std::fs::create_dir(&squatted).expect("create squatted predictable dir");

    let created = private_dir(prefix);
    let _ = std::fs::remove_dir_all(&squatted);

    let dir = created.expect("private_dir must succeed despite squatted sequential name");
    let mode = std::fs::metadata(&dir)
        .expect("stat private dir")
        .permissions()
        .mode()
        & 0o777;
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(mode, 0o700);
    assert_ne!(dir, squatted);
}
