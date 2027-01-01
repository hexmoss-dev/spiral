use std::net::{IpAddr, Ipv4Addr};
use std::os::fd::AsFd;

use super::*;
use crate::dbus::AuthScope;

#[test]
fn socketpair_round_trips_bootstrap_prompt_and_control_frames() {
    let (mut supervisor, mut worker) = create_bootstrap_socketpair().expect("socketpair");
    set_cloexec(worker.as_fd(), false).expect("clear cloexec");
    assert!(
        !fcntl_getfd(worker.as_fd())
            .expect("getfd")
            .contains(FdFlags::CLOEXEC)
    );
    set_cloexec(worker.as_fd(), true).expect("set cloexec");
    assert!(
        fcntl_getfd(worker.as_fd())
            .expect("getfd")
            .contains(FdFlags::CLOEXEC)
    );

    let bootstrap = SupervisorToWorker::Bootstrap(Box::new(BootstrapPayload {
        uri: RemoteUri::parse("smb://nas.local/media").expect("uri"),
        mode: WorkerMode::Mount {
            mount_path: PathBuf::from("/run/user/1000/spiral-vfs/smb-nas"),
            control_socket: PathBuf::from("/run/user/1000/spiral-vfs/.state/smb-nas.sock"),
            spool_dir: PathBuf::from("/home/u/.cache/spiral-vfs/spool/smb-nas"),
        },
        credentials: Some(Credentials {
            username: "alice".to_owned(),
            domain: "HOME".to_owned(),
            password: "pw".to_owned(),
            anonymous: false,
        }),
        options: BTreeMap::new(),
        resolved_addrs: vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20))],
    }));
    assert!(!format!("{bootstrap:?}").contains("\"pw\""));
    write_frame(&mut supervisor, &bootstrap).expect("send bootstrap");
    let received: SupervisorToWorker = read_frame(&mut worker).expect("recv bootstrap");
    assert_eq!(received, bootstrap);

    let legacy_json = br#"{"type":"bootstrap","uri":"smb://nas.local/","mode":{"mode":"list_exports"},"credentials":null,"options":{}}"#;
    let decoded: SupervisorToWorker = decode_frame(legacy_json).expect("decode without addrs");
    assert!(matches!(
        decoded,
        SupervisorToWorker::Bootstrap(ref payload) if payload.resolved_addrs.is_empty()
    ));

    let prompt = WorkerToSupervisor::Prompt {
        request: PromptRequest::Credentials {
            uri: "smb://nas.local/media".to_owned(),
            message: "Password required".to_owned(),
            username: "alice".to_owned(),
            domain: "HOME".to_owned(),
            allow_anonymous: true,
            show_domain: true,
            default_scope: AuthScope::Session,
        },
    };
    write_frame(&mut worker, &prompt).expect("send prompt");
    let got_prompt: WorkerToSupervisor = read_frame(&mut supervisor).expect("recv prompt");
    assert_eq!(got_prompt, prompt);

    let ctl = ControlRequest::Unmount { force: false };
    write_frame(&mut supervisor, &ctl).expect("send ctl");
    let got_ctl: ControlRequest = read_frame(&mut worker).expect("recv ctl");
    assert_eq!(got_ctl, ctl);
}

#[test]
fn rejects_oversized_and_empty_frames() {
    let oversized_len = u32::try_from(MAX_FRAME_LEN).expect("frame limit fits in u32") + 1;
    let mut oversized = &oversized_len.to_be_bytes()[..];
    assert!(matches!(
        read_frame::<_, ControlRequest>(&mut oversized),
        Err(IpcError::FrameTooLarge { .. })
    ));
    let mut empty = &0_u32.to_be_bytes()[..];
    assert!(matches!(
        read_frame::<_, ControlRequest>(&mut empty),
        Err(IpcError::EmptyFrame)
    ));
}

#[test]
fn parses_bootstrap_fd_flag_and_rejects_stdio() {
    assert_eq!(
        parse_bootstrap_fd(["worker", "--bootstrap-fd", "7"]).expect("fd"),
        7
    );
    assert_eq!(
        parse_bootstrap_fd(["worker", "--bootstrap-fd=9"]).expect("fd"),
        9
    );
    assert!(matches!(
        parse_bootstrap_fd(["worker", "--bootstrap-fd", "2"]),
        Err(IpcError::InvalidBootstrapFd(_))
    ));
    assert!(matches!(
        parse_bootstrap_fd(["worker", "--bootstrap-fd", "4", "--bootstrap-fd=5"]),
        Err(IpcError::DuplicateBootstrapFd)
    ));
    assert!(matches!(
        parse_bootstrap_fd(["worker"]),
        Err(IpcError::MissingBootstrapFd)
    ));
}
