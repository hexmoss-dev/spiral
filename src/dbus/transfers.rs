//! Session-bus client for `io.github.meridian_de.Transfers`, reporting active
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
use zbus::zvariant::Value;
use zbus::{MatchRule, MessageStream};

use crate::ops::job::{JobId, JobSnapshot, JobStatus, MAX_REPORTED_TARGETS};
use crate::tr;

pub const BUS_NAME: &str = "io.github.meridian_de.Shell";
pub const OBJECT_PATH: &str = "/io/github/meridian_de/Transfers";
pub const INTERFACE: &str = "io.github.meridian_de.Transfers";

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

    pub fn to_properties(&self) -> HashMap<&'static str, Value<'_>> {
        let mut props = HashMap::with_capacity(9);
        props.insert("title", Value::from(self.title.as_str()));
        props.insert("detail", Value::from(self.detail.as_str()));
        props.insert("progress", Value::from(self.progress));
        props.insert("state", Value::from(self.state.as_str()));
        props.insert("pausable", Value::from(self.pausable));
        props.insert("cancellable", Value::from(self.cancellable));
        props.insert("can-open", Value::from(self.can_open));
        props.insert("app-id", Value::from(self.app_id));
        if !self.targets.is_empty() {
            props.insert("targets", Value::from(self.targets.clone()));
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

/// Starts the background D-Bus client for `io.github.meridian_de.Transfers`.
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
    async fn report(&self, id: &str, props: HashMap<&'static str, Value<'_>>) -> bool {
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
        .path(OBJECT_PATH)?
        .interface(INTERFACE)?
        .build();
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
mod tests {
    use super::*;
    use crate::config::{APP_ID, DESKTOP_APP_ID};

    fn snapshot(id: u64, fraction: f64, status: JobStatus) -> JobSnapshot {
        JobSnapshot {
            id: JobId(id),
            description: "Copying “archive.tar” to “Backup”".into(),
            detail: "50 MB of 100 MB".into(),
            fraction,
            status,
            pausable: true,
        }
    }

    #[test]
    fn report_payload_maps_progress_states_and_desktop_flags() {
        let preparing =
            TransferReport::from_snapshot(&snapshot(1, 0.0, JobStatus::Running), &[], true, APP_ID);
        assert_eq!(preparing.progress, -1.0);
        assert_eq!(preparing.state, TransferState::Running);
        assert!(preparing.cancellable);
        assert!(preparing.can_open);
        assert_eq!(preparing.app_id, APP_ID);

        let waiting = TransferReport::from_snapshot(
            &snapshot(2, 0.4, JobStatus::Waiting),
            &[],
            false,
            DESKTOP_APP_ID,
        );
        let props = waiting.to_properties();
        assert_eq!(props.get("state"), Some(&Value::from("waiting")));
        assert_eq!(props.get("progress"), Some(&Value::from(0.4)));
        assert_eq!(props.get("can-open"), Some(&Value::from(false)));
        assert_eq!(props.get("cancellable"), Some(&Value::from(true)));
        assert_eq!(props.get("app-id"), Some(&Value::from(DESKTOP_APP_ID)));
        assert!(!props.contains_key("targets"));

        let done =
            TransferReport::from_snapshot(&snapshot(3, 0.9, JobStatus::Done), &[], true, APP_ID);
        assert_eq!(done.progress, 1.0);
        assert!(!done.cancellable);
        assert_eq!(done.state.as_str(), "done");
    }

    #[test]
    fn tracker_coalesces_progress_within_interval_and_flushes_state_changes_immediately() {
        let mut tracker = ReportTracker::default();
        let t0 = Instant::now();
        let first =
            TransferReport::from_snapshot(&snapshot(1, 0.1, JobStatus::Running), &[], true, APP_ID);
        assert!(tracker.record(first, t0).is_some());
        assert!(tracker.next_flush_delay(t0).is_none());

        let t1 = t0 + Duration::from_millis(50);
        let mid =
            TransferReport::from_snapshot(&snapshot(1, 0.3, JobStatus::Running), &[], true, APP_ID);
        assert!(tracker.record(mid, t1).is_none());
        let delay = tracker
            .next_flush_delay(t1)
            .expect("dirty entry schedules flush");
        assert_eq!(delay, Duration::from_millis(100));

        let t2 = t0 + Duration::from_millis(150);
        let flushed = tracker.take_due(t2);
        assert_eq!(flushed.len(), 1);
        assert_eq!(flushed[0].progress, 0.3);
        assert!(tracker.next_flush_delay(t2).is_none());

        // State transitions bypass the progress throttle immediately.
        let t3 = t2 + Duration::from_millis(20);
        let waiting =
            TransferReport::from_snapshot(&snapshot(1, 0.3, JobStatus::Waiting), &[], true, APP_ID);
        let immediate = tracker
            .record(waiting, t3)
            .expect("state transition flushes immediately");
        assert_eq!(immediate.state, TransferState::Waiting);

        // Removing clears the entry and suppresses any queued report.
        assert!(tracker.remove(JobId(1)));
        assert!(!tracker.remove(JobId(1)));
    }

    #[test]
    fn tracker_republishes_active_entries_when_shell_restarts() {
        let mut tracker = ReportTracker::default();
        let t0 = Instant::now();
        tracker.record(
            TransferReport::from_snapshot(&snapshot(7, 0.5, JobStatus::Running), &[], true, APP_ID),
            t0,
        );
        tracker.record(
            TransferReport::from_snapshot(&snapshot(8, 1.0, JobStatus::Done), &[], true, APP_ID),
            t0,
        );
        let republished = tracker.republish_all(t0 + Duration::from_millis(10));
        assert_eq!(republished.len(), 1);
        assert_eq!(republished[0].id, JobId(7));
        assert!(
            tracker
                .next_flush_delay(t0 + Duration::from_millis(10))
                .is_none()
        );
    }

    #[test]
    fn client_skips_dbus_rpcs_without_shell_owner_and_republishes_active_only_on_appear() {
        use std::sync::{Arc, Mutex};

        let calls = Arc::new(Mutex::new(Vec::<String>::new()));
        zbus::block_on(async {
            let (event_tx, event_rx) = async_channel::unbounded();
            let mut state = ClientState {
                rpc: TransfersRpc::Fake {
                    calls: Arc::clone(&calls),
                    shown: true,
                },
                event_tx,
                tracker: ReportTracker::default(),
                shell_owner: None,
                last_shown: false,
            };

            // While shell_owner is None, Report and Remove update tracker without any D-Bus RPCs.
            let running = TransferReport::from_snapshot(
                &snapshot(10, 0.25, JobStatus::Running),
                &[],
                true,
                APP_ID,
            );
            let done = TransferReport::from_snapshot(
                &snapshot(11, 1.0, JobStatus::Done),
                &[],
                true,
                APP_ID,
            );
            let removed = TransferReport::from_snapshot(
                &snapshot(12, 0.5, JobStatus::Running),
                &[],
                true,
                APP_ID,
            );
            state.handle_command(Command::Report(running)).await;
            state.handle_command(Command::Report(done)).await;
            state.handle_command(Command::Report(removed)).await;
            state.handle_command(Command::Remove(JobId(12))).await;
            assert!(
                calls.lock().unwrap().is_empty(),
                "no D-Bus RPCs should fire while shell_owner is None"
            );

            // Once the shell appears, only non-finished entries are republished.
            state.handle_owner_change(":1.1".to_owned()).await;
            assert_eq!(
                calls.lock().unwrap().as_slice(),
                &["Report:10:running".to_owned()]
            );
            assert_eq!(event_rx.try_recv().ok(), Some(TransferEvent::Shown(true)));

            // Subsequent removal reaches the shell.
            state.handle_command(Command::Remove(JobId(10))).await;
            assert_eq!(
                calls.lock().unwrap().as_slice(),
                &["Report:10:running".to_owned(), "Remove:10".to_owned()]
            );
        });
    }

    #[test]
    fn parse_signal_authenticates_shell_owner_and_decodes_cancel_and_open() {
        let cancel = zbus::Message::signal(OBJECT_PATH, INTERFACE, "Cancel")
            .unwrap()
            .sender(":1.50")
            .unwrap()
            .build(&("42",))
            .unwrap();
        assert_eq!(
            parse_signal(&cancel, Some(":1.50")),
            Some(TransferEvent::Cancel(JobId(42)))
        );
        assert_eq!(parse_signal(&cancel, Some(":1.99")), None);
        assert_eq!(parse_signal(&cancel, None), None);

        let open = zbus::Message::signal(OBJECT_PATH, INTERFACE, "Open")
            .unwrap()
            .sender(":1.50")
            .unwrap()
            .build(&("42", "tok-abc"))
            .unwrap();
        assert_eq!(
            parse_signal(&open, Some(":1.50")),
            Some(TransferEvent::Open(Some("tok-abc".into())))
        );

        let open_empty = zbus::Message::signal(OBJECT_PATH, INTERFACE, "Open")
            .unwrap()
            .sender(":1.50")
            .unwrap()
            .build(&("42", ""))
            .unwrap();
        assert_eq!(
            parse_signal(&open_empty, Some(":1.50")),
            Some(TransferEvent::Open(None))
        );
    }

    #[test]
    fn flush_resolves_immediately_when_client_channel_closes() {
        let (client, rx) = TransfersClient::for_test(true, APP_ID);
        drop(rx);
        let started = Instant::now();
        zbus::block_on(client.flush());
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "closed client must not wait for FLUSH_TIMEOUT"
        );
    }

    #[test]
    fn report_encodes_paused_state_pausable_flag_and_republishes_paused_entries() {
        let mut paused_snap = snapshot(20, 0.5, JobStatus::Paused);
        paused_snap.pausable = true;
        let report = TransferReport::from_snapshot(&paused_snap, &[], true, APP_ID);
        assert_eq!(report.state, TransferState::Paused);
        assert!(report.pausable);
        assert!(report.cancellable);
        let props = report.to_properties();
        assert_eq!(props.get("state"), Some(&Value::from("paused")));
        assert_eq!(props.get("pausable"), Some(&Value::from(true)));

        let mut non_pausable = snapshot(21, 0.3, JobStatus::Running);
        non_pausable.pausable = false;
        let non_pausable_report = TransferReport::from_snapshot(&non_pausable, &[], true, APP_ID);
        assert!(!non_pausable_report.pausable);
        assert_eq!(
            non_pausable_report.to_properties().get("pausable"),
            Some(&Value::from(false))
        );

        let mut finished = snapshot(22, 1.0, JobStatus::Done);
        finished.pausable = true;
        let finished_report = TransferReport::from_snapshot(&finished, &[], true, APP_ID);
        assert!(!finished_report.pausable);

        let mut tracker = ReportTracker::default();
        let t0 = Instant::now();
        tracker.record(report, t0);
        tracker.record(finished_report, t0);
        let republished = tracker.republish_all(t0 + Duration::from_millis(10));
        assert_eq!(republished.len(), 1);
        assert_eq!(republished[0].id, JobId(20));
        assert_eq!(republished[0].state, TransferState::Paused);
    }

    #[test]
    fn report_encodes_bounded_file_uri_targets_preserving_non_utf8() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let raw_path = PathBuf::from(OsStr::from_bytes(b"/run/media/ada/USB\xffDisk"));
        let mut inputs = vec![
            PathBuf::from("relative/ignored"),
            PathBuf::from("/run/media/ada/My USB"),
            PathBuf::from("/run/media/ada/My USB"),
            raw_path.clone(),
            PathBuf::from(format!("/{}", "a".repeat(MAX_TARGET_BYTES + 10))),
        ];
        for idx in 0..20 {
            inputs.push(PathBuf::from(format!("/mnt/extra-{idx}")));
        }
        let report = TransferReport::from_snapshot(
            &snapshot(30, 0.5, JobStatus::Running),
            &inputs,
            true,
            APP_ID,
        );
        assert_eq!(report.targets.len(), MAX_REPORTED_TARGETS);
        assert_eq!(report.targets[0], "file:///run/media/ada/My%20USB");
        assert_eq!(
            meridian_desktop::exec::path_of_uri(&report.targets[1]),
            Some(raw_path)
        );

        let props = report.to_properties();
        let targets_val = props.get("targets").expect("targets property present");
        let decoded = Vec::<String>::try_from(targets_val.clone()).expect("as D-Bus array");
        assert_eq!(decoded, report.targets);
    }

    #[test]
    fn parse_signal_authenticates_shell_owner_and_decodes_pause_and_resume() {
        let pause = zbus::Message::signal(OBJECT_PATH, INTERFACE, "Pause")
            .unwrap()
            .sender(":1.50")
            .unwrap()
            .build(&("7",))
            .unwrap();
        assert_eq!(
            parse_signal(&pause, Some(":1.50")),
            Some(TransferEvent::Pause(JobId(7)))
        );
        assert_eq!(parse_signal(&pause, Some(":1.99")), None);
        assert_eq!(parse_signal(&pause, None), None);

        let resume = zbus::Message::signal(OBJECT_PATH, INTERFACE, "Resume")
            .unwrap()
            .sender(":1.50")
            .unwrap()
            .build(&("7",))
            .unwrap();
        assert_eq!(
            parse_signal(&resume, Some(":1.50")),
            Some(TransferEvent::Resume(JobId(7)))
        );
        assert_eq!(parse_signal(&resume, Some(":1.99")), None);
        assert_eq!(parse_signal(&resume, None), None);
    }
}
