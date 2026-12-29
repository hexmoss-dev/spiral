//! Async session-bus observer and client for `org.hexmoss.meridian.Connect`.
//! Tracks online paired peers without ever D-Bus-activating the service while
//! stopped or disabled, and dispatches asynchronous `SendFiles` requests.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use futures_util::future::{Either, select};
use futures_util::{Stream, StreamExt};
use meridian_loop::bus::{self, Properties};
use zbus::OwnedVariant;
use zbus::names::{InterfaceName, MemberName, UniqueName};

use crate::tr;

pub const BUS_NAME: &str = "org.hexmoss.meridian.Connect";
pub const OBJECT_PATH: &str = "/org/hexmoss/meridian/Connect";
pub const INTERFACE_NAME: &str = "org.hexmoss.meridian.Connect";

/// Maximum online paired devices accepted from one `ListOnlineDevices` reply.
const MAX_DEVICES: usize = 128;
/// Maximum paths accepted in one `SendFiles` call (matches `meridian-connect`).
pub const MAX_SEND_PATHS: usize = 1024;
/// Maximum UTF-8 byte length of one path argument sent over D-Bus.
const MAX_PATH_BYTES: usize = 4096;
/// Maximum UTF-8 byte length of a device identifier or hostname from the bus.
const MAX_LABEL_BYTES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectTransport {
    Lan,
    Tailscale,
}

impl ConnectTransport {
    fn from_wire(wire: &str) -> Self {
        match wire {
            "tailscale" => Self::Tailscale,
            _ => Self::Lan,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Lan => "LAN",
            Self::Tailscale => "Tailscale",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectDevice {
    pub id: String,
    pub name: String,
    pub transport: ConnectTransport,
}

impl ConnectDevice {
    pub fn menu_label(&self) -> String {
        format!("{} ({})", self.name, self.transport.label())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectEvent {
    DevicesUpdated(Vec<ConnectDevice>),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SendFilesError {
    #[error("connectivity service is unavailable")]
    Unavailable,
    #[error("no local files or folders selected")]
    NoLocalPaths,
    #[error("{0}")]
    Remote(String),
}

impl SendFilesError {
    pub fn toast_message(&self, device_name: &str) -> String {
        match self {
            Self::Unavailable => tr!("send-to-device-unavailable", device = device_name),
            Self::NoLocalPaths => tr!("send-to-device-no-local-files"),
            Self::Remote(detail) => {
                tr!(
                    "send-to-device-failed",
                    device = device_name,
                    detail = detail.as_str()
                )
            }
        }
    }
}

#[derive(Debug)]
enum Command {
    SendFiles {
        device_id: String,
        paths: Vec<PathBuf>,
        reply: async_channel::Sender<Result<String, SendFilesError>>,
    },
}

#[derive(Clone)]
pub struct ConnectClient {
    tx: async_channel::Sender<Command>,
}

impl ConnectClient {
    /// Sends `paths` to `device_id` asynchronously through the active
    /// `meridian-connect` owner without ever triggering D-Bus activation.
    pub fn send_files(
        &self,
        device_id: String,
        paths: Vec<PathBuf>,
    ) -> impl std::future::Future<Output = Result<String, SendFilesError>> + 'static {
        let (reply_tx, reply_rx) = async_channel::bounded(1);
        let queued = self
            .tx
            .try_send(Command::SendFiles {
                device_id,
                paths,
                reply: reply_tx,
            })
            .is_ok();
        async move {
            if !queued {
                return Err(SendFilesError::Unavailable);
            }
            reply_rx
                .recv()
                .await
                .unwrap_or(Err(SendFilesError::Unavailable))
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        handler: impl Fn(String, Vec<PathBuf>) -> Result<String, SendFilesError> + 'static,
    ) -> (Self, meridian_loop::Task) {
        let (tx, rx) = async_channel::unbounded();
        let task = meridian_loop::Task::start(async move {
            while let Ok(Command::SendFiles {
                device_id,
                paths,
                reply,
            }) = rx.recv().await
            {
                let _ = reply.try_send(handler(device_id, paths));
            }
        });
        (Self { tx }, task)
    }
}

/// Starts the background observer for `org.hexmoss.meridian.Connect`.
pub fn start() -> (
    ConnectClient,
    async_channel::Receiver<ConnectEvent>,
    meridian_loop::Task,
) {
    let (cmd_tx, cmd_rx) = async_channel::unbounded();
    let (event_tx, event_rx) = async_channel::unbounded();
    let task = meridian_loop::Task::start(async move {
        if let Err(err) = run_client(cmd_rx, event_tx.clone()).await {
            tracing::debug!("connect client stopped: {err}");
        }
        let _ = event_tx.try_send(ConnectEvent::DevicesUpdated(Vec::new()));
    });
    (ConnectClient { tx: cmd_tx }, event_rx, task)
}

/// Filters `paths` to local absolute filesystem paths eligible for `SendFiles`,
/// skipping virtual URIs, relative paths, non-local mounts, invalid UTF-8 or
/// oversized paths, and duplicates.
pub fn filter_local_paths<'a>(
    paths: impl IntoIterator<Item = &'a Path>,
    mut is_local: impl FnMut(&Path) -> bool,
) -> Vec<PathBuf> {
    let mut seen: HashSet<&'a Path> = HashSet::new();
    let mut out = Vec::new();
    for path in paths {
        if out.len() >= MAX_SEND_PATHS {
            break;
        }
        let Some(raw) = path.to_str() else {
            continue;
        };
        if !is_valid_send_path(path, raw) || !seen.insert(path) || !is_local(path) {
            continue;
        }
        out.push(path.to_path_buf());
    }
    out
}

fn is_valid_send_path(path: &Path, raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_PATH_BYTES
        && !raw.bytes().any(|byte| byte == 0)
        && path.is_absolute()
}

fn encode_send_paths(paths: &[PathBuf]) -> Result<Vec<String>, SendFilesError> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut out = Vec::with_capacity(paths.len().min(MAX_SEND_PATHS));
    for path in paths {
        if out.len() >= MAX_SEND_PATHS {
            break;
        }
        let Some(raw) = path.to_str() else {
            continue;
        };
        if is_valid_send_path(path, raw) && seen.insert(raw) {
            out.push(raw.to_owned());
        }
    }
    if out.is_empty() {
        return Err(SendFilesError::NoLocalPaths);
    }
    Ok(out)
}

/// Parses online paired devices from `ListOnlineDevices` or `ListPairedDevices`
/// D-Bus dictionaries, keeping only online entries with valid bounded fields.
pub fn parse_online_devices(dicts: Vec<Properties>) -> Vec<ConnectDevice> {
    let mut seen = HashSet::new();
    let mut devices = Vec::new();
    for dict in dicts.into_iter().take(MAX_DEVICES) {
        if bus::get::<bool>(&dict, "online") != Some(true) {
            continue;
        }
        let Some(id) = bus::get::<String>(&dict, "id") else {
            continue;
        };
        let Some(raw_name) = bus::get::<String>(&dict, "name") else {
            continue;
        };
        let name = raw_name.trim();
        if !valid_bus_label(&id) || !valid_bus_label(name) || !seen.insert(id.clone()) {
            continue;
        }
        let transport_wire = bus::get::<String>(&dict, "transport").unwrap_or_default();
        devices.push(ConnectDevice {
            id,
            name: name.to_owned(),
            transport: ConnectTransport::from_wire(&transport_wire),
        });
    }
    devices.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.id.cmp(&right.id))
    });
    devices
}

fn valid_bus_label(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_LABEL_BYTES && !value.chars().any(char::is_control)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SignalAction {
    DevicesChanged,
    EnabledChanged(bool),
    EnabledInvalidated,
}

fn parse_signal(message: &zbus::Message, expected_owner: Option<&str>) -> Option<SignalAction> {
    let owner = expected_owner?;
    let header = message.header();
    let sender = header.sender().map(UniqueName::as_str)?;
    if sender != owner {
        return None;
    }
    let interface = header.interface().map(InterfaceName::as_str);
    let member = header.member().map(MemberName::as_str);
    match (interface, member) {
        (Some(INTERFACE_NAME), Some("DevicesChanged")) => Some(SignalAction::DevicesChanged),
        (Some(bus::PROPERTIES), Some("PropertiesChanged")) => {
            let (iface, changed, invalidated): (String, Properties, Vec<String>) =
                message.body().deserialize().ok()?;
            if iface != INTERFACE_NAME {
                return None;
            }
            if let Some(enabled) = bus::get::<bool>(&changed, "Enabled") {
                return Some(SignalAction::EnabledChanged(enabled));
            }
            if invalidated.iter().any(|prop| prop == "Enabled") {
                return Some(SignalAction::EnabledInvalidated);
            }
            None
        }
        _ => None,
    }
}

async fn call_send_files(
    conn: &zbus::Connection,
    owner: &str,
    device_id: &str,
    paths: &[String],
) -> Result<String, SendFilesError> {
    // Target the unique bus name so a stopped daemon is never D-Bus-activated.
    match conn
        .call_method(
            Some(owner),
            OBJECT_PATH,
            Some(INTERFACE_NAME),
            "SendFiles",
            &(device_id, paths),
        )
        .await
    {
        Ok(reply) => reply
            .body()
            .deserialize::<String>()
            .map_err(|err| SendFilesError::Remote(err.to_string())),
        Err(err) => {
            let detail =
                bus::error_message(&err).map_or_else(|| err.to_string(), ToOwned::to_owned);
            Err(SendFilesError::Remote(detail))
        }
    }
}

enum ConnectRpc {
    Bus(zbus::Connection),
    #[cfg(test)]
    Fake(tests::FakeRpc),
}

impl ConnectRpc {
    async fn get_enabled(&self, owner: &str) -> Option<bool> {
        match self {
            Self::Bus(conn) => {
                let reply = conn
                    .call_method(
                        Some(owner),
                        OBJECT_PATH,
                        Some(bus::PROPERTIES),
                        "Get",
                        &(INTERFACE_NAME, "Enabled"),
                    )
                    .await
                    .ok()?;
                let (value,): (OwnedVariant,) = reply.body().deserialize().ok()?;
                bool::try_from(value).ok()
            }
            #[cfg(test)]
            Self::Fake(fake) => Some(fake.get_enabled(owner)),
        }
    }

    async fn list_online_devices(&self, owner: &str) -> Option<Vec<ConnectDevice>> {
        match self {
            Self::Bus(conn) => {
                let reply = conn
                    .call_method(
                        Some(owner),
                        OBJECT_PATH,
                        Some(INTERFACE_NAME),
                        "ListOnlineDevices",
                        &(),
                    )
                    .await
                    .ok()?;
                let (dicts,): (Vec<Properties>,) = reply.body().deserialize().ok()?;
                Some(parse_online_devices(dicts))
            }
            #[cfg(test)]
            Self::Fake(fake) => Some(fake.list_online_devices(owner)),
        }
    }

    fn dispatch_send_files(
        &self,
        owner: &str,
        device_id: String,
        paths: Vec<String>,
        reply: async_channel::Sender<Result<String, SendFilesError>>,
    ) {
        match self {
            Self::Bus(conn) => {
                let conn = conn.clone();
                let owner = owner.to_owned();
                bus::spawn(async move {
                    let outcome = call_send_files(&conn, &owner, &device_id, &paths).await;
                    let _ = reply.try_send(outcome);
                })
                .detach();
            }
            #[cfg(test)]
            Self::Fake(fake) => {
                let outcome = fake.send_files(owner, device_id, paths);
                let _ = reply.try_send(outcome);
            }
        }
    }
}

struct ClientState {
    rpc: ConnectRpc,
    event_tx: async_channel::Sender<ConnectEvent>,
    owner: Option<String>,
    enabled: bool,
    devices: Vec<ConnectDevice>,
}

impl ClientState {
    fn publish_devices(&mut self, next: Vec<ConnectDevice>) {
        if self.devices != next {
            self.devices.clone_from(&next);
            let _ = self.event_tx.try_send(ConnectEvent::DevicesUpdated(next));
        }
    }

    async fn refresh_devices(&mut self) {
        if !self.enabled {
            self.publish_devices(Vec::new());
            return;
        }
        let Some(owner) = self.owner.as_deref() else {
            self.publish_devices(Vec::new());
            return;
        };
        if let Some(devices) = self.rpc.list_online_devices(owner).await {
            self.publish_devices(devices);
        }
    }

    async fn refresh_enabled_and_devices(&mut self) {
        let Some(owner) = self.owner.as_deref() else {
            self.enabled = false;
            self.publish_devices(Vec::new());
            return;
        };
        self.enabled = self.rpc.get_enabled(owner).await.unwrap_or(false);
        self.refresh_devices().await;
    }

    async fn on_owner_appeared(&mut self, owner: String) {
        self.owner = Some(owner);
        self.refresh_enabled_and_devices().await;
    }

    fn on_owner_lost(&mut self) {
        self.owner = None;
        self.enabled = false;
        self.publish_devices(Vec::new());
    }

    async fn handle_signal(&mut self, message: &zbus::Message) {
        match parse_signal(message, self.owner.as_deref()) {
            Some(SignalAction::DevicesChanged) => {
                if self.enabled {
                    self.refresh_devices().await;
                }
            }
            Some(SignalAction::EnabledChanged(enabled)) => {
                self.enabled = enabled;
                self.refresh_devices().await;
            }
            Some(SignalAction::EnabledInvalidated) => {
                self.refresh_enabled_and_devices().await;
            }
            None => {}
        }
    }

    fn handle_command(&self, command: Command) {
        match command {
            Command::SendFiles {
                device_id,
                paths,
                reply,
            } => {
                let Some(owner) = self.owner.as_deref().filter(|_| self.enabled) else {
                    let _ = reply.try_send(Err(SendFilesError::Unavailable));
                    return;
                };
                let encoded = match encode_send_paths(&paths) {
                    Ok(encoded) => encoded,
                    Err(err) => {
                        let _ = reply.try_send(Err(err));
                        return;
                    }
                };
                self.rpc
                    .dispatch_send_files(owner, device_id, encoded, reply);
            }
        }
    }
}

struct ActiveSignals {
    devices: Pin<Box<dyn Stream<Item = zbus::Message> + 'static>>,
    properties: Pin<Box<dyn Stream<Item = zbus::Message> + 'static>>,
}

impl ActiveSignals {
    async fn attach(conn: &zbus::Connection, owner: &str) -> Option<Self> {
        let devices = match bus::signals(
            conn,
            (Some(owner), OBJECT_PATH, INTERFACE_NAME),
            Some("DevicesChanged"),
        )
        .await
        {
            Ok(stream) => Box::pin(stream),
            Err(err) => {
                tracing::debug!("connect DevicesChanged watch skipped: {err}");
                return None;
            }
        };
        let properties = match bus::signals(
            conn,
            (Some(owner), OBJECT_PATH, bus::PROPERTIES),
            Some("PropertiesChanged"),
        )
        .await
        {
            Ok(stream) => Box::pin(stream),
            Err(err) => {
                tracing::debug!("connect PropertiesChanged watch skipped: {err}");
                return None;
            }
        };
        Some(Self {
            devices,
            properties,
        })
    }

    async fn next(&mut self) -> Option<zbus::Message> {
        match select(self.devices.next(), self.properties.next()).await {
            Either::Left((msg, _)) | Either::Right((msg, _)) => msg,
        }
    }
}

enum BusInput {
    Command(Command),
    Owner(Option<String>),
    Signal(zbus::Message),
    SignalClosed,
    Closed,
}

async fn next_input<S>(
    cmd_rx: &async_channel::Receiver<Command>,
    owners: &mut Pin<&mut S>,
    signals: &mut Option<ActiveSignals>,
) -> BusInput
where
    S: Stream<Item = Option<String>>,
{
    let recv_cmd = std::pin::pin!(cmd_rx.recv());
    let next_owner = owners.next();
    if let Some(active) = signals.as_mut() {
        let next_sig = std::pin::pin!(active.next());
        match select(recv_cmd, select(next_owner, next_sig)).await {
            Either::Left((Ok(cmd), _)) => BusInput::Command(cmd),
            Either::Left((Err(_), _)) | Either::Right((Either::Left((None, _)), _)) => {
                BusInput::Closed
            }
            Either::Right((Either::Left((Some(owner), _)), _)) => BusInput::Owner(owner),
            Either::Right((Either::Right((Some(sig), _)), _)) => BusInput::Signal(sig),
            Either::Right((Either::Right((None, _)), _)) => BusInput::SignalClosed,
        }
    } else {
        match select(recv_cmd, next_owner).await {
            Either::Left((Ok(cmd), _)) => BusInput::Command(cmd),
            Either::Left((Err(_), _)) | Either::Right((None, _)) => BusInput::Closed,
            Either::Right((Some(owner), _)) => BusInput::Owner(owner),
        }
    }
}

async fn apply_owner_update(
    conn: &zbus::Connection,
    state: &mut ClientState,
    signals: &mut Option<ActiveSignals>,
    next_owner: Option<String>,
) {
    if state.owner == next_owner {
        return;
    }
    *signals = None;
    match next_owner {
        Some(owner) => {
            // Subscribe before querying properties and peers so no transition is missed.
            *signals = ActiveSignals::attach(conn, &owner).await;
            state.on_owner_appeared(owner).await;
        }
        None => state.on_owner_lost(),
    }
}

async fn run_client(
    cmd_rx: async_channel::Receiver<Command>,
    event_tx: async_channel::Sender<ConnectEvent>,
) -> Result<(), zbus::Error> {
    let conn = bus::session().await?;
    let owners = bus::owners(&conn, BUS_NAME).await?;
    let mut owners = std::pin::pin!(owners);
    let mut signals: Option<ActiveSignals> = None;
    let mut state = ClientState {
        rpc: ConnectRpc::Bus(conn.clone()),
        event_tx,
        owner: None,
        enabled: false,
        devices: Vec::new(),
    };

    loop {
        match next_input(&cmd_rx, &mut owners, &mut signals).await {
            BusInput::Command(command) => state.handle_command(command),
            BusInput::Owner(owner) => {
                apply_owner_update(&conn, &mut state, &mut signals, owner).await;
            }
            BusInput::Signal(message) => state.handle_signal(&message).await,
            BusInput::SignalClosed => signals = None,
            BusInput::Closed => {
                state.on_owner_lost();
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests;
