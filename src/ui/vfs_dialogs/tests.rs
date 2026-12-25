use super::*;

#[test]
fn credentials_prompt_tracks_scope_and_anonymous_mode() {
    let (tx, mut rx) = oneshot::channel();
    let req = PromptRequest::Credentials {
        uri: "smb://nas.local/media".into(),
        message: "Sign in".into(),
        username: "ada".into(),
        domain: "WORKGROUP".into(),
        allow_anonymous: true,
        show_domain: true,
        default_scope: AuthScope::Session,
    };
    let mut state = VfsPromptState::new(req, tx);
    assert_eq!(state.username, "ada");
    assert_eq!(state.scope, AuthScope::Session);
    assert!(!state.apply(PromptAction::Scope(AuthScope::Remember)));
    assert!(!state.apply(PromptAction::Password(Secret::from("pw"))));
    assert!(state.apply(PromptAction::Submit));
    assert_eq!(
        rx.try_recv().unwrap(),
        Some(PromptReply::Credentials {
            username: "ada".into(),
            domain: "WORKGROUP".into(),
            password: "pw".into(),
            anonymous: false,
            scope: AuthScope::Remember,
        })
    );

    let (tx, mut rx) = oneshot::channel();
    let req = PromptRequest::Credentials {
        uri: "smb://nas.local/pub".into(),
        message: String::new(),
        username: "ada".into(),
        domain: "WORKGROUP".into(),
        allow_anonymous: true,
        show_domain: false,
        default_scope: AuthScope::Remember,
    };
    let mut anon = VfsPromptState::new(req, tx);
    anon.apply(PromptAction::ToggleAnonymous);
    assert!(anon.apply(PromptAction::Submit));
    assert_eq!(
        rx.try_recv().unwrap(),
        Some(PromptReply::Credentials {
            username: String::new(),
            domain: String::new(),
            password: String::new(),
            anonymous: true,
            scope: AuthScope::Forget,
        })
    );
}

#[test]
fn changed_host_key_never_requests_remember() {
    let (tx, mut rx) = oneshot::channel();
    let req = PromptRequest::HostKey {
        uri: "sftp://box.local/".into(),
        host: "box.local".into(),
        port: 22,
        status: HostKeyStatus::Changed,
        algorithm: "ssh-ed25519".into(),
        public_key: "AAAA".into(),
        sha256_fingerprint: "SHA256:abc".into(),
    };
    let mut state = VfsPromptState::new(req, tx);
    assert!(!state.remember);
    state.apply(PromptAction::ToggleRemember);
    assert!(state.apply(PromptAction::Submit));
    assert_eq!(
        rx.try_recv().unwrap(),
        Some(PromptReply::Accept { remember: false })
    );

    let (tx, mut rx) = oneshot::channel();
    let req = PromptRequest::HostKey {
        uri: "sftp://box.local/".into(),
        host: "box.local".into(),
        port: 22,
        status: HostKeyStatus::Unknown,
        algorithm: "ssh-ed25519".into(),
        public_key: "AAAA".into(),
        sha256_fingerprint: "SHA256:abc".into(),
    };
    let mut unknown = VfsPromptState::new(req, tx);
    assert!(unknown.remember);
    assert!(unknown.apply(PromptAction::Submit));
    assert_eq!(
        rx.try_recv().unwrap(),
        Some(PromptReply::Accept { remember: true })
    );
}

#[test]
fn device_trust_retry_and_cancel_send_expected_replies() {
    let (tx, mut rx) = oneshot::channel();
    let req = PromptRequest::DeviceTrust {
        uri: "mtp://usb-001-002/".into(),
        device_name: "Phone".into(),
        message: "Unlock screen".into(),
    };
    let mut state = VfsPromptState::new(req, tx);
    assert!(state.apply(PromptAction::Retry));
    assert_eq!(rx.try_recv().unwrap(), Some(PromptReply::Retry));

    let (tx, mut rx) = oneshot::channel();
    let req = PromptRequest::DeviceTrust {
        uri: "mtp://usb-001-002/".into(),
        device_name: "Phone".into(),
        message: String::new(),
    };
    let state = VfsPromptState::new(req, tx);
    state.cancel();
    assert_eq!(rx.try_recv().unwrap(), Some(PromptReply::Cancel));
}
