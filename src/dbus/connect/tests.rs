use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use meridian_loop::bus::{self, Properties};
use zbus::Variant;

use super::*;

#[derive(Default)]
struct FakeInner {
    calls: Vec<String>,
    enabled: bool,
    devices: Vec<ConnectDevice>,
    send_result: Option<Result<String, SendFilesError>>,
    sent: Vec<(String, String, Vec<String>)>,
}

#[derive(Clone, Default)]
pub(super) struct FakeRpc {
    inner: Arc<Mutex<FakeInner>>,
}

impl FakeRpc {
    fn calls(&self) -> Vec<String> {
        self.inner.lock().unwrap().calls.clone()
    }

    fn set_enabled(&self, enabled: bool) {
        self.inner.lock().unwrap().enabled = enabled;
    }

    fn set_devices(&self, devices: Vec<ConnectDevice>) {
        self.inner.lock().unwrap().devices = devices;
    }

    fn set_send_result(&self, result: Result<String, SendFilesError>) {
        self.inner.lock().unwrap().send_result = Some(result);
    }

    fn sent(&self) -> Vec<(String, String, Vec<String>)> {
        self.inner.lock().unwrap().sent.clone()
    }

    pub(super) fn get_enabled(&self, owner: &str) -> bool {
        let mut guard = self.inner.lock().unwrap();
        guard.calls.push(format!("GetEnabled:{owner}"));
        guard.enabled
    }

    pub(super) fn list_online_devices(&self, owner: &str) -> Vec<ConnectDevice> {
        let mut guard = self.inner.lock().unwrap();
        guard.calls.push(format!("ListOnlineDevices:{owner}"));
        guard.devices.clone()
    }

    pub(super) fn send_files(
        &self,
        owner: &str,
        device_id: String,
        paths: Vec<String>,
    ) -> Result<String, SendFilesError> {
        let mut guard = self.inner.lock().unwrap();
        guard.calls.push(format!("SendFiles:{owner}:{device_id}"));
        guard.sent.push((owner.to_owned(), device_id, paths));
        guard
            .send_result
            .clone()
            .unwrap_or_else(|| Ok("xfer-1".to_owned()))
    }
}

fn device_dict(id: &str, name: &str, online: bool, transport: &str) -> Properties {
    let mut dict = Properties::new();
    dict.insert("id".to_owned(), bus::owned(id.to_owned()));
    dict.insert("name".to_owned(), bus::owned(name.to_owned()));
    dict.insert("online".to_owned(), bus::owned(online));
    dict.insert("transport".to_owned(), bus::owned(transport.to_owned()));
    dict
}

#[test]
fn parse_online_devices_filters_offline_invalid_duplicates_and_sorts() {
    let dicts = vec![
        device_dict("dev-b", "workstation", true, "tailscale"),
        device_dict("dev-off", "offline-laptop", false, "lan"),
        device_dict("dev-a", "Alpha-Tablet", true, "lan"),
        device_dict("dev-a", "Duplicate", true, "tailscale"),
        device_dict("", "missing-id", true, "lan"),
        device_dict("dev-blank", "   ", true, "lan"),
        device_dict("dev-ctrl", "bad\nname", true, "lan"),
        device_dict("dev-c", "beta-phone", true, ""),
    ];

    let parsed = parse_online_devices(dicts);
    assert_eq!(
        parsed,
        vec![
            ConnectDevice {
                id: "dev-a".to_owned(),
                name: "Alpha-Tablet".to_owned(),
                transport: ConnectTransport::Lan,
            },
            ConnectDevice {
                id: "dev-c".to_owned(),
                name: "beta-phone".to_owned(),
                transport: ConnectTransport::Lan,
            },
            ConnectDevice {
                id: "dev-b".to_owned(),
                name: "workstation".to_owned(),
                transport: ConnectTransport::Tailscale,
            },
        ]
    );
    assert_eq!(parsed[0].menu_label(), "Alpha-Tablet (LAN)");
    assert_eq!(parsed[2].menu_label(), "workstation (Tailscale)");
}

#[test]
fn filter_local_paths_skips_virtual_uris_non_local_mounts_and_duplicates() {
    let inputs = [
        PathBuf::from("/home/alice/report.pdf"),
        PathBuf::from("/home/alice/Photos"),
        PathBuf::from("/home/alice/report.pdf"),
        PathBuf::from("trash:///deleted.txt"),
        PathBuf::from("network:///server"),
        PathBuf::from("smb://nas/share/doc.txt"),
        PathBuf::from("file:///home/alice/uri.txt"),
        PathBuf::from("relative/file.txt"),
        PathBuf::from("/run/user/1000/spiral-vfs/smb-1/remote.txt"),
        PathBuf::from(format!("/{}", "a".repeat(MAX_PATH_BYTES + 1))),
    ];

    let filtered = filter_local_paths(inputs.iter().map(PathBuf::as_path), |path| {
        !path.starts_with("/run/user/1000/spiral-vfs")
    });
    assert_eq!(
        filtered,
        vec![
            PathBuf::from("/home/alice/report.pdf"),
            PathBuf::from("/home/alice/Photos"),
        ]
    );
}

#[test]
fn parse_signal_authenticates_sender_and_decodes_devices_and_enabled_changes() {
    let devices_changed = zbus::Message::signal(OBJECT_PATH, INTERFACE_NAME, "DevicesChanged")
        .sender(":1.42")
        .build(&())
        .unwrap();
    assert_eq!(
        parse_signal(&devices_changed, Some(":1.42")),
        Some(SignalAction::DevicesChanged)
    );
    assert_eq!(parse_signal(&devices_changed, Some(":1.99")), None);
    assert_eq!(parse_signal(&devices_changed, None), None);

    let mut changed: HashMap<&str, Variant<'_>> = HashMap::new();
    changed.insert("Enabled", Variant::from(true));
    let props_enabled = zbus::Message::signal(OBJECT_PATH, bus::PROPERTIES, "PropertiesChanged")
        .sender(":1.42")
        .build(&(INTERFACE_NAME, changed, Vec::<&str>::new()))
        .unwrap();
    assert_eq!(
        parse_signal(&props_enabled, Some(":1.42")),
        Some(SignalAction::EnabledChanged(true))
    );
    assert_eq!(parse_signal(&props_enabled, Some(":1.99")), None);

    let invalidated = zbus::Message::signal(OBJECT_PATH, bus::PROPERTIES, "PropertiesChanged")
        .sender(":1.42")
        .build(&(
            INTERFACE_NAME,
            HashMap::<&str, Variant<'_>>::new(),
            vec!["Enabled"],
        ))
        .unwrap();
    assert_eq!(
        parse_signal(&invalidated, Some(":1.42")),
        Some(SignalAction::EnabledInvalidated)
    );

    let other_iface = zbus::Message::signal(OBJECT_PATH, bus::PROPERTIES, "PropertiesChanged")
        .sender(":1.42")
        .build(&(
            "org.example.Other",
            HashMap::<&str, Variant<'_>>::new(),
            vec!["Enabled"],
        ))
        .unwrap();
    assert_eq!(parse_signal(&other_iface, Some(":1.42")), None);
}

fn enabled_signal(owner: &str, enabled: bool) -> zbus::Message {
    let mut changed: HashMap<&str, Variant<'_>> = HashMap::new();
    changed.insert("Enabled", Variant::from(enabled));
    zbus::Message::signal(OBJECT_PATH, bus::PROPERTIES, "PropertiesChanged")
        .sender(owner)
        .build(&(INTERFACE_NAME, changed, Vec::<&str>::new()))
        .unwrap()
}

fn send_cmd(
    state: &ClientState,
    device_id: &str,
    paths: Vec<PathBuf>,
) -> async_channel::Receiver<Result<String, SendFilesError>> {
    let (reply_tx, reply_rx) = async_channel::bounded(1);
    state.handle_command(Command::SendFiles {
        device_id: device_id.to_owned(),
        paths,
        reply: reply_tx,
    });
    reply_rx
}

#[test]
fn client_state_makes_zero_rpcs_while_absent_or_disabled() {
    let fake = FakeRpc::default();
    let tablet = ConnectDevice {
        id: "id-tablet".to_owned(),
        name: "pipa".to_owned(),
        transport: ConnectTransport::Lan,
    };

    zbus::block_on(async {
        let (event_tx, event_rx) = async_channel::unbounded();
        let mut state = ClientState {
            rpc: ConnectRpc::Fake(fake.clone()),
            event_tx,
            owner: None,
            enabled: false,
            devices: Vec::new(),
        };

        let reply_rx = send_cmd(&state, "id-tablet", vec![PathBuf::from("/tmp/a.txt")]);
        assert_eq!(reply_rx.recv().await, Ok(Err(SendFilesError::Unavailable)));
        assert!(
            fake.calls().is_empty(),
            "no RPC may fire while service has no owner"
        );

        // Daemon appears with Enabled == false: only Enabled is queried, peers are not listed.
        fake.set_enabled(false);
        fake.set_devices(vec![tablet]);
        state.on_owner_appeared(":1.10".to_owned()).await;
        assert_eq!(fake.calls(), vec!["GetEnabled::1.10"]);
        assert!(event_rx.try_recv().is_err());

        let reply_rx = send_cmd(&state, "id-tablet", vec![PathBuf::from("/tmp/a.txt")]);
        assert_eq!(reply_rx.recv().await, Ok(Err(SendFilesError::Unavailable)));
    });
}

#[test]
fn client_state_tracks_enabled_devices_signals_and_send_files() {
    let fake = FakeRpc::default();
    let tablet = ConnectDevice {
        id: "id-tablet".to_owned(),
        name: "pipa".to_owned(),
        transport: ConnectTransport::Lan,
    };
    let laptop = ConnectDevice {
        id: "id-laptop".to_owned(),
        name: "thinkpad".to_owned(),
        transport: ConnectTransport::Tailscale,
    };

    zbus::block_on(async {
        let (event_tx, event_rx) = async_channel::unbounded();
        let mut state = ClientState {
            rpc: ConnectRpc::Fake(fake.clone()),
            event_tx,
            owner: None,
            enabled: false,
            devices: Vec::new(),
        };

        fake.set_enabled(false);
        fake.set_devices(vec![tablet.clone()]);
        state.on_owner_appeared(":1.10".to_owned()).await;

        state.handle_signal(&enabled_signal(":1.10", true)).await;
        assert_eq!(
            event_rx.try_recv().ok(),
            Some(ConnectEvent::DevicesUpdated(vec![tablet.clone()]))
        );

        let reply_rx = send_cmd(
            &state,
            "id-tablet",
            vec![
                PathBuf::from("/tmp/a.txt"),
                PathBuf::from("trash:///ignored"),
                PathBuf::from("/tmp/folder"),
            ],
        );
        assert_eq!(reply_rx.recv().await, Ok(Ok("xfer-1".to_owned())));
        assert_eq!(
            fake.sent(),
            vec![(
                ":1.10".to_owned(),
                "id-tablet".to_owned(),
                vec!["/tmp/a.txt".to_owned(), "/tmp/folder".to_owned()]
            )]
        );

        fake.set_devices(vec![tablet.clone(), laptop.clone()]);
        let dev_sig = zbus::Message::signal(OBJECT_PATH, INTERFACE_NAME, "DevicesChanged")
            .sender(":1.10")
            .build(&())
            .unwrap();
        state.handle_signal(&dev_sig).await;
        assert_eq!(
            event_rx.try_recv().ok(),
            Some(ConnectEvent::DevicesUpdated(vec![tablet, laptop]))
        );

        fake.set_send_result(Err(SendFilesError::Remote(
            "device id-tablet is unreachable".to_owned(),
        )));
        let reply_rx = send_cmd(&state, "id-tablet", vec![PathBuf::from("/tmp/a.txt")]);
        assert_eq!(
            reply_rx.recv().await,
            Ok(Err(SendFilesError::Remote(
                "device id-tablet is unreachable".to_owned()
            )))
        );

        state.handle_signal(&enabled_signal(":1.10", false)).await;
        assert_eq!(
            event_rx.try_recv().ok(),
            Some(ConnectEvent::DevicesUpdated(Vec::new()))
        );

        state.on_owner_lost();
        assert!(event_rx.try_recv().is_err());
    });
}

#[test]
fn send_files_resolves_unavailable_when_worker_channel_closed() {
    let (tx, rx) = async_channel::unbounded();
    drop(rx);
    let client = ConnectClient { tx };
    let res = zbus::block_on(client.send_files("dev-1".to_owned(), vec![PathBuf::from("/tmp/a")]));
    assert_eq!(res, Err(SendFilesError::Unavailable));
}

#[test]
fn filter_local_paths_caps_at_max_send_paths() {
    let many: Vec<PathBuf> = (0..(MAX_SEND_PATHS + 25))
        .map(|idx| PathBuf::from(format!("/tmp/item-{idx}")))
        .collect();
    let kept = filter_local_paths(many.iter().map(PathBuf::as_path), |p: &Path| {
        p.is_absolute()
    });
    assert_eq!(kept.len(), MAX_SEND_PATHS);
}

#[test]
fn dbus_reply_deserialization_matches_connect_interface_wire_types() {
    let call = zbus::Message::method_call(OBJECT_PATH, "ListOnlineDevices")
        .interface(INTERFACE_NAME)
        .destination(BUS_NAME)
        .build(&())
        .unwrap();

    let enabled_reply = zbus::Message::method_return(&call.header())
        .build(&Variant::from(true))
        .unwrap();
    let (enabled_val,): (OwnedVariant,) = enabled_reply.body().deserialize().unwrap();
    assert_eq!(bool::try_from(enabled_val), Ok(true));

    let list_reply = zbus::Message::method_return(&call.header())
        .build(&vec![
            device_dict("dev-1", "pipa", true, "lan"),
            device_dict("dev-2", "server", true, "tailscale"),
            device_dict("dev-3", "sleeping", false, "lan"),
        ])
        .unwrap();
    let (dicts,): (Vec<Properties>,) = list_reply.body().deserialize().unwrap();
    let parsed = parse_online_devices(dicts);
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].menu_label(), "pipa (LAN)");
    assert_eq!(parsed[1].menu_label(), "server (Tailscale)");

    let send_reply = zbus::Message::method_return(&call.header())
        .build(&"transfer-99")
        .unwrap();
    let transfer_id: String = send_reply.body().deserialize().unwrap();
    assert_eq!(transfer_id, "transfer-99");
}
