//! Session-bus client for `org.hexmoss.meridian.Transfers`, reporting active
//! file operations to the desktop shell's dock applet and forwarding inline
//! Cancel and Open actions back to Spiral.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use futures_util::future::{Either, select};
use meridian_desktop::exec::uri_of_path;
use zbus::fdo::DBusProxy;
use zbus::names::{BusName, MemberName, UniqueName};
use zbus::{MatchRule, MessageStream, Variant};

use crate::ops::job::{JobId, JobSnapshot, JobStatus, MAX_REPORTED_TARGETS};
use crate::tr;

pub const BUS_NAME: &str = "org.hexmoss.meridian.Shell";
pub const OBJECT_PATH: &str = "/org/hexmoss/meridian/Transfers";
pub const INTERFACE: &str = "org.hexmoss.meridian.Transfers";

/// Minimum spacing between progress-only D-Bus updates for the same job;
/// state transitions and removals flush immediately.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(150);
/// Upper bound on waiting for pending transfer RPCs to flush during headless exit.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(1);
/// Maximum UTF-8 byte length for one encoded target URI on the session bus.
const MAX_TARGET_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferEvent {
    /// Whether the shell currently displays reported transfers in the dock.
    Shown(bool),
    Pause(JobId),
    Resume(JobId),
    Cancel(JobId),
    Open(Option<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferState {
    Running,
    Waiting,
    Paused,
    Done,
    Cancelled,
    Failed,
}

impl TransferState {
    pub fn from_job_status(status: JobStatus) -> Self {
        match status {
            JobStatus::Running => Self::Running,
            JobStatus::Waiting => Self::Waiting,
            JobStatus::Paused => Self::Paused,
            JobStatus::Done => Self::Done,
            JobStatus::Cancelled => Self::Cancelled,
            JobStatus::Failed => Self::Failed,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Paused => "paused",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TransferReport {
    pub id: JobId,
    pub title: String,
    pub detail: String,
    pub progress: f64,
    pub state: TransferState,
    pub pausable: bool,
    pub cancellable: bool,
    pub can_open: bool,
    pub app_id: &'static str,
    pub targets: Vec<String>,
}

impl TransferReport {
    pub fn from_snapshot(
        snapshot: &JobSnapshot,
        targets: &[PathBuf],
        can_open: bool,
        app_id: &'static str,
    ) -> Self {
        let title = if snapshot.description.trim().is_empty() {
            tr!("file-operations")
        } else {
            snapshot.description.clone()
        };
        let progress = match snapshot.status {
            JobStatus::Done => 1.0,
            JobStatus::Running if !snapshot.fraction.is_finite() || snapshot.fraction <= 0.0 => {
                -1.0
            }
            _ if !snapshot.fraction.is_finite() => -1.0,
            _ => snapshot.fraction.clamp(0.0, 1.0),
        };
        Self {
            id: snapshot.id,
            title,
            detail: snapshot.detail.clone(),
            progress,
            state: TransferState::from_job_status(snapshot.status),
            pausable: snapshot.pausable && !snapshot.is_finished(),
            cancellable: !snapshot.is_finished(),
            can_open,
            app_id,
            targets: encode_targets(targets),
        }
    }

    pub fn to_properties(&self) -> HashMap<&'static str, Variant<'_>> {
        let mut props = HashMap::with_capacity(9);
        props.insert("title", Variant::from(self.title.as_str()));
        props.insert("detail", Variant::from(self.detail.as_str()));
        props.insert("progress", Variant::from(self.progress));
        props.insert("state", Variant::from(self.state.as_str()));
        props.insert("pausable", Variant::from(self.pausable));
        props.insert("cancellable", Variant::from(self.cancellable));
        props.insert("can-open", Variant::from(self.can_open));
        props.insert("app-id", Variant::from(self.app_id));
        if !self.targets.is_empty() {
            props.insert("targets", Variant::from(self.targets.clone()));
        }
        props
    }
}

fn encode_targets(paths: &[PathBuf]) -> Vec<String> {
    let mut encoded = Vec::new();
    for path in paths {
        if !path.is_absolute() {
            continue;
        }
        let uri = uri_of_path(path);
        if uri.len() > MAX_TARGET_BYTES || encoded.iter().any(|kept| kept == &uri) {
            continue;
        }
        encoded.push(uri);
        if encoded.len() >= MAX_REPORTED_TARGETS {
            break;
        }
    }
    encoded
}

#[derive(Debug)]
enum Command {
    Report(TransferReport),
    Remove(JobId),
    Clear,
    Flush(async_channel::Sender<()>),
}

#[derive(Clone)]
pub struct TransfersClient {
    tx: async_channel::Sender<Command>,
    can_open: bool,
    app_id: &'static str,
}

impl TransfersClient {
    pub fn report(&self, snapshot: &JobSnapshot, targets: &[PathBuf]) {
        let report = TransferReport::from_snapshot(snapshot, targets, self.can_open, self.app_id);
        let _ = self.tx.try_send(Command::Report(report));
    }

    pub fn remove(&self, id: JobId) {
        let _ = self.tx.try_send(Command::Remove(id));
    }

    pub fn clear(&self) {
        let _ = self.tx.try_send(Command::Clear);
    }

    /// Waits for queued transfer commands to finish their D-Bus RPCs (bounded by
    /// [`FLUSH_TIMEOUT`]), returning immediately if the worker already exited.
    pub fn flush(&self) -> impl std::future::Future<Output = ()> + 'static {
        let (ack_tx, ack_rx) = async_channel::bounded(1);
        let queued = self.tx.try_send(Command::Flush(ack_tx)).is_ok();
        async move {
            if !queued {
                return;
            }
            let wait_ack = std::pin::pin!(ack_rx.recv());
            let timeout = std::pin::pin!(meridian_loop::sleep(FLUSH_TIMEOUT));
            let _ = select(wait_ack, timeout).await;
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(can_open: bool, app_id: &'static str) -> (Self, TestTransfersRx) {
        let (tx, rx) = async_channel::unbounded();
        (
            Self {
                tx,
                can_open,
                app_id,
            },
            TestTransfersRx { rx },
        )
    }
}

#[cfg(test)]
pub(crate) struct TestTransfersRx {
    rx: async_channel::Receiver<Command>,
}

#[cfg(test)]
impl TestTransfersRx {
    pub(crate) fn drain_kinds(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        while let Ok(cmd) = self.rx.try_recv() {
            match cmd {
                Command::Report(_) => out.push("report"),
                Command::Remove(_) => out.push("remove"),
                Command::Clear => out.push("clear"),
                Command::Flush(ack) => {
                    out.push("flush");
                    let _ = ack.try_send(());
                }
            }
        }
        out
    }
}

/// Starts the background D-Bus client for `org.hexmoss.meridian.Transfers`.
pub fn start(
    can_open: bool,
    app_id: &'static str,
) -> (
    TransfersClient,
    async_channel::Receiver<TransferEvent>,
    meridian_loop::Task,
) {
    let (cmd_tx, cmd_rx) = async_channel::unbounded();
    let (event_tx, event_rx) = async_channel::unbounded();
    let task = meridian_loop::Task::start(async move {
        if let Err(err) = run_client(cmd_rx, event_tx.clone()).await {
            tracing::debug!("transfers client stopped: {err}");
        }
        let _ = event_tx.try_send(TransferEvent::Shown(false));
    });
    let client = TransfersClient {
        tx: cmd_tx,
        can_open,
        app_id,
    };
    (client, event_rx, task)
}

#[derive(Debug)]
struct Tracked {
    report: TransferReport,
    last_sent: Instant,
    dirty: bool,
}

#[derive(Debug, Default)]
struct ReportTracker {
    entries: HashMap<JobId, Tracked>,
}

impl ReportTracker {
    fn record(&mut self, report: TransferReport, now: Instant) -> Option<TransferReport> {
        if let Some(entry) = self.entries.get_mut(&report.id)
            && entry.report.state == report.state
            && now.saturating_duration_since(entry.last_sent) < PROGRESS_INTERVAL
        {
            entry.report = report;
            entry.dirty = true;
            return None;
        }
        self.entries.insert(
            report.id,
            Tracked {
                report: report.clone(),
                last_sent: now,
                dirty: false,
            },
        );
        Some(report)
    }

    fn remove(&mut self, id: JobId) -> bool {
        self.entries.remove(&id).is_some()
    }

    fn clear(&mut self) -> Vec<JobId> {
        self.entries.drain().map(|(id, _)| id).collect()
    }

    fn next_flush_delay(&self, now: Instant) -> Option<Duration> {
        self.entries
            .values()
            .filter(|entry| entry.dirty)
            .map(|entry| {
                PROGRESS_INTERVAL.saturating_sub(now.saturating_duration_since(entry.last_sent))
            })
            .min()
    }

    fn take_due(&mut self, now: Instant) -> Vec<TransferReport> {
        let mut due = Vec::new();
        for entry in self.entries.values_mut() {
            if entry.dirty && now.saturating_duration_since(entry.last_sent) >= PROGRESS_INTERVAL {
                entry.dirty = false;
                entry.last_sent = now;
                due.push(entry.report.clone());
            }
        }
        due
    }

    fn republish_all(&mut self, now: Instant) -> Vec<TransferReport> {
        let mut reports = Vec::with_capacity(self.entries.len());
        for entry in self.entries.values_mut() {
            entry.dirty = false;
            entry.last_sent = now;
            if matches!(
                entry.report.state,
                TransferState::Running | TransferState::Waiting | TransferState::Paused
            ) {
                reports.push(entry.report.clone());
            }
        }
        reports
    }
}

fn parse_job_id(message: &zbus::Message) -> Option<JobId> {
    let (raw_id,): (String,) = message.body().deserialize().ok()?;
    raw_id.parse::<u64>().ok().map(JobId)
}

fn parse_signal(message: &zbus::Message, expected_owner: Option<&str>) -> Option<TransferEvent> {
    let owner = expected_owner?;
    let header = message.header();
    let sender = header.sender().map(UniqueName::as_str)?;
    if sender != owner {
        return None;
    }
    match header.member().map(MemberName::as_str) {
        Some("Pause") => parse_job_id(message).map(TransferEvent::Pause),
        Some("Resume") => parse_job_id(message).map(TransferEvent::Resume),
        Some("Cancel") => parse_job_id(message).map(TransferEvent::Cancel),
        Some("Open") => {
            let (_raw_id, token): (String, String) = message.body().deserialize().ok()?;
            Some(TransferEvent::Open((!token.is_empty()).then_some(token)))
        }
        _ => None,
    }
}

enum TransfersRpc {
    Bus(zbus::Connection),
    #[cfg(test)]
    Fake {
        calls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        shown: bool,
    },
}

impl TransfersRpc {
    async fn report(&self, id: &str, props: HashMap<&'static str, Variant<'_>>) -> bool {
        match self {
            Self::Bus(conn) => match conn
                .call_method(
                    Some(BUS_NAME),
                    OBJECT_PATH,
                    Some(INTERFACE),
                    "Report",
                    &(id, props),
                )
                .await
            {
                Ok(reply) => match reply.body().deserialize::<bool>() {
                    Ok(shown) => shown,
                    Err(err) => {
                        tracing::debug!("transfers Report reply decode failed: {err}");
                        false
                    }
                },
                Err(err) => {
                    tracing::debug!("transfers Report skipped: {err}");
                    false
                }
            },
            #[cfg(test)]
            Self::Fake { calls, shown } => {
                let state = props
                    .get("state")
                    .and_then(|v| <&str>::try_from(v).ok())
                    .unwrap_or_default();
                calls.lock().unwrap().push(format!("Report:{id}:{state}"));
                *shown
            }
        }
    }

    async fn remove(&self, raw_id: &str) {
        match self {
            Self::Bus(conn) => {
                if let Err(err) = conn
                    .call_method(
                        Some(BUS_NAME),
                        OBJECT_PATH,
                        Some(INTERFACE),
                        "Remove",
                        &(raw_id,),
                    )
                    .await
                {
                    tracing::debug!("transfers Remove skipped for {raw_id}: {err}");
                }
            }
            #[cfg(test)]
            Self::Fake { calls, .. } => {
                calls.lock().unwrap().push(format!("Remove:{raw_id}"));
            }
        }
    }
}

struct ClientState {
    rpc: TransfersRpc,
    event_tx: async_channel::Sender<TransferEvent>,
    tracker: ReportTracker,
    shell_owner: Option<String>,
    last_shown: bool,
}

impl ClientState {
    fn set_shown(&mut self, shown: bool) {
        if self.last_shown != shown {
            self.last_shown = shown;
            let _ = self.event_tx.try_send(TransferEvent::Shown(shown));
        }
    }

    async fn send_report(&mut self, report: &TransferReport) {
        if self.shell_owner.is_none() {
            self.set_shown(false);
            return;
        }
        let id = report.id.0.to_string();
        let props = report.to_properties();
        let shown = self.rpc.report(&id, props).await;
        self.set_shown(shown);
    }

    async fn send_remove(&self, id: JobId) {
        if self.shell_owner.is_none() {
            return;
        }
        let raw_id = id.0.to_string();
        self.rpc.remove(&raw_id).await;
    }

    async fn handle_command(&mut self, command: Command) {
        match command {
            Command::Report(report) => {
                if let Some(immediate) = self.tracker.record(report, Instant::now()) {
                    self.send_report(&immediate).await;
                }
            }
            Command::Remove(id) => {
                if self.tracker.remove(id) {
                    self.send_remove(id).await;
                }
            }
            Command::Clear => {
                for id in self.tracker.clear() {
                    self.send_remove(id).await;
                }
            }
            Command::Flush(ack) => {
                self.flush_due().await;
                let _ = ack.try_send(());
            }
        }
    }

    async fn handle_owner_change(&mut self, new_owner: String) {
        if new_owner.is_empty() {
            self.shell_owner = None;
            self.set_shown(false);
            return;
        }
        self.shell_owner = Some(new_owner);
        for report in self.tracker.republish_all(Instant::now()) {
            self.send_report(&report).await;
        }
    }

    async fn flush_due(&mut self) {
        for report in self.tracker.take_due(Instant::now()) {
            self.send_report(&report).await;
        }
    }
}

enum BusInput {
    Command(Option<Command>),
    Owner(Option<String>),
    Signal(Option<zbus::Message>),
}

async fn next_input(
    cmd_rx: &async_channel::Receiver<Command>,
    owner_stream: &mut zbus::fdo::NameOwnerChangedStream,
    signal_stream: &mut MessageStream,
) -> BusInput {
    let recv_cmd = std::pin::pin!(cmd_rx.recv());
    let next_owner = std::pin::pin!(owner_stream.next());
    let next_sig = std::pin::pin!(signal_stream.next());
    match select(recv_cmd, select(next_owner, next_sig)).await {
        Either::Left((cmd, _)) => BusInput::Command(cmd.ok()),
        Either::Right((Either::Left((owner_sig, _)), _)) => {
            let new_owner = owner_sig.and_then(|sig| {
                sig.args()
                    .ok()
                    .map(|args| args.new_owner().as_deref().unwrap_or_default().to_owned())
            });
            BusInput::Owner(new_owner)
        }
        Either::Right((Either::Right((msg, _)), _)) => BusInput::Signal(msg.and_then(Result::ok)),
    }
}

async fn connect_streams(
    conn: &zbus::Connection,
) -> Result<
    (
        Option<String>,
        zbus::fdo::NameOwnerChangedStream,
        MessageStream,
    ),
    zbus::Error,
> {
    let dbus = DBusProxy::new(conn).await?;
    let bus_name = BusName::try_from(BUS_NAME)?;
    let shell_owner = dbus
        .get_name_owner(bus_name)
        .await
        .ok()
        .map(|owner| owner.to_string());
    let owner_stream = dbus
        .receive_name_owner_changed_with_args(&[(0, BUS_NAME)])
        .await?;
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .path(OBJECT_PATH)
        .interface(INTERFACE)
        .build()?;
    let signal_stream = MessageStream::for_match_rule(rule, conn, None).await?;
    Ok((shell_owner, owner_stream, signal_stream))
}

async fn run_client(
    cmd_rx: async_channel::Receiver<Command>,
    event_tx: async_channel::Sender<TransferEvent>,
) -> Result<(), zbus::Error> {
    let conn = zbus::Connection::session().await?;
    let (shell_owner, mut owner_stream, mut signal_stream) = connect_streams(&conn).await?;
    let mut state = ClientState {
        rpc: TransfersRpc::Bus(conn),
        event_tx,
        tracker: ReportTracker::default(),
        shell_owner,
        last_shown: false,
    };

    loop {
        let flush_delay = state
            .shell_owner
            .as_ref()
            .and_then(|_| state.tracker.next_flush_delay(Instant::now()));
        let input = if let Some(delay) = flush_delay {
            let incoming =
                std::pin::pin!(next_input(&cmd_rx, &mut owner_stream, &mut signal_stream));
            let wait = std::pin::pin!(meridian_loop::sleep(delay));
            match select(incoming, wait).await {
                Either::Left((input, _)) => input,
                Either::Right(_) => {
                    state.flush_due().await;
                    continue;
                }
            }
        } else {
            next_input(&cmd_rx, &mut owner_stream, &mut signal_stream).await
        };

        match input {
            BusInput::Command(Some(command)) => state.handle_command(command).await,
            BusInput::Owner(Some(owner)) => state.handle_owner_change(owner).await,
            BusInput::Signal(Some(message)) => {
                if let Some(event) = parse_signal(&message, state.shell_owner.as_deref()) {
                    let _ = state.event_tx.try_send(event);
                }
            }
            BusInput::Command(None) | BusInput::Owner(None) | BusInput::Signal(None) => {
                state.set_shown(false);
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests;
