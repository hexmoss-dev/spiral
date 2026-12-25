use std::collections::BTreeMap;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use futures_channel::oneshot;
use futures_util::StreamExt;
use futures_util::future::{Either, select};
use spiral_vfs_common::{
    BUS_NAME, DiscoveredEntry, ExportEntry, MountInfo, OBJECT_PATH, PromptReply, PromptRequest,
};
use zbus::names::BusName;
use zbus::zvariant::OwnedObjectPath;

use super::cache::{cached_mounts, set_cached_discovered, set_cached_mounts};
use super::{PromptHandler, VfsError, remember_server};

const DAEMON_START_TIMEOUT: Duration = Duration::from_secs(5);

static SESSION_CONN: LazyLock<Mutex<Option<zbus::Connection>>> = LazyLock::new(|| Mutex::new(None));
static PROMPT_SEQ: AtomicU64 = AtomicU64::new(1);
static DISCOVERY_LEASES: AtomicUsize = AtomicUsize::new(0);
static DISCOVERY_APPLIED: AtomicBool = AtomicBool::new(false);
static DISCOVERY_SYNC_RUNNING: AtomicBool = AtomicBool::new(false);

fn cached_open_session() -> Option<zbus::Connection> {
    let mut guard = SESSION_CONN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.take_if(|conn| conn.is_closed());
    guard.clone()
}

pub(super) async fn session_connection() -> Result<zbus::Connection, VfsError> {
    if let Some(conn) = cached_open_session() {
        return Ok(conn);
    }
    let fresh = zbus::Connection::session().await?;
    let mut guard = SESSION_CONN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(existing) = guard.as_ref().filter(|conn| !conn.is_closed()) {
        return Ok(existing.clone());
    }
    DISCOVERY_APPLIED.store(false, Ordering::Release);
    *guard = Some(fresh.clone());
    Ok(fresh)
}

struct PromptEndpoint {
    allowed_sender: String,
    requests: async_channel::Sender<(PromptRequest, oneshot::Sender<PromptReply>)>,
}

#[zbus::interface(name = "org.hexmoss.Spiral.Vfs1.Prompt")]
impl PromptEndpoint {
    async fn ask(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        request: PromptRequest,
    ) -> zbus::fdo::Result<PromptReply> {
        let sender = header.sender().map(zbus::names::UniqueName::as_str);
        if sender != Some(self.allowed_sender.as_str()) {
            return Err(zbus::fdo::Error::AccessDenied(format!(
                "unexpected prompt caller: {sender:?}"
            )));
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        if self.requests.send((request, reply_tx)).await.is_err() {
            return Ok(PromptReply::Cancel);
        }
        Ok(reply_rx.await.unwrap_or(PromptReply::Cancel))
    }
}

#[zbus::proxy(
    interface = "org.hexmoss.Spiral.Vfs1.Manager",
    default_service = "org.hexmoss.Spiral.Vfs1",
    default_path = "/org/hexmoss/Spiral/Vfs1"
)]
trait VfsManager {
    fn mount(
        &self,
        uri: &str,
        options: BTreeMap<String, String>,
        prompt_path: OwnedObjectPath,
    ) -> zbus::Result<MountInfo>;

    fn unmount(&self, mount_id: &str, force: bool) -> zbus::Result<()>;

    fn list_mounts(&self) -> zbus::Result<Vec<MountInfo>>;

    fn list_exports(
        &self,
        uri: &str,
        prompt_path: OwnedObjectPath,
    ) -> zbus::Result<Vec<ExportEntry>>;

    fn forget_credentials(&self, uri: &str) -> zbus::Result<()>;

    fn start_discovery(&self) -> zbus::Result<()>;

    fn stop_discovery(&self) -> zbus::Result<()>;

    fn list_discovered(&self) -> zbus::Result<Vec<DiscoveredEntry>>;
}

/// Active discovery lease; drops release the daemon lease once the last holder leaves.
pub struct DiscoveryLease {
    active: bool,
}

impl DiscoveryLease {
    pub fn acquire() -> Self {
        DISCOVERY_LEASES.fetch_add(1, Ordering::AcqRel);
        schedule_discovery_reconcile();
        Self { active: true }
    }
}

impl Drop for DiscoveryLease {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        DISCOVERY_LEASES.fetch_sub(1, Ordering::AcqRel);
        schedule_discovery_reconcile();
    }
}

pub fn has_active_discovery_lease() -> bool {
    DISCOVERY_LEASES.load(Ordering::Acquire) > 0
}

pub(super) fn reset_discovery_applied() {
    DISCOVERY_APPLIED.store(false, Ordering::Release);
    schedule_discovery_reconcile();
}

fn schedule_discovery_reconcile() {
    if DISCOVERY_SYNC_RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    meridian_loop::Task::start(async {
        loop {
            let desired = has_active_discovery_lease();
            if desired != DISCOVERY_APPLIED.load(Ordering::Acquire) {
                if let Err(err) = apply_discovery(desired).await {
                    tracing::debug!("could not update vfs discovery ({desired}): {err}");
                    DISCOVERY_SYNC_RUNNING.store(false, Ordering::Release);
                    return;
                }
                DISCOVERY_APPLIED.store(desired, Ordering::Release);
            }
            DISCOVERY_SYNC_RUNNING.store(false, Ordering::Release);
            if has_active_discovery_lease() == DISCOVERY_APPLIED.load(Ordering::Acquire)
                || DISCOVERY_SYNC_RUNNING.swap(true, Ordering::AcqRel)
            {
                return;
            }
        }
    })
    .detach();
}

async fn bus_has_owner(conn: &zbus::Connection) -> Result<bool, VfsError> {
    let bus_name = BusName::try_from(BUS_NAME)?;
    let dbus = zbus::fdo::DBusProxy::new(conn).await?;
    Ok(dbus.name_has_owner(bus_name).await.unwrap_or(false))
}

async fn apply_discovery(enable: bool) -> Result<(), VfsError> {
    let conn = if enable {
        let conn = session_connection().await?;
        ensure_daemon(&conn).await?;
        conn
    } else {
        let Some(conn) = cached_open_session() else {
            return Ok(());
        };
        if !bus_has_owner(&conn).await? {
            return Ok(());
        }
        conn
    };
    let proxy = VfsManagerProxy::new(&conn).await?;
    if enable {
        proxy.start_discovery().await?;
    } else {
        proxy.stop_discovery().await?;
    }
    Ok(())
}

fn find_daemon_binary() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("spiral-vfsd");
        if sibling.is_file() {
            return sibling;
        }
        if let Some(parent) = dir.parent() {
            let libexec = parent.join("libexec").join("spiral-vfsd");
            if libexec.is_file() {
                return libexec;
            }
        }
    }
    for dir in [
        option_env!("SPIRAL_LIBEXECDIR").unwrap_or("/usr/local/libexec"),
        "/usr/libexec",
    ] {
        let candidate = Path::new(dir).join("spiral-vfsd");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("spiral-vfsd")
}

fn spawn_daemon_detached() -> Result<(), VfsError> {
    let binary = find_daemon_binary();
    Command::new(&binary)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map(drop)
        .map_err(|err| VfsError::SpawnDaemon {
            binary,
            detail: err.to_string(),
        })
}

async fn ensure_daemon(conn: &zbus::Connection) -> Result<String, VfsError> {
    let bus_name = BusName::try_from(BUS_NAME)?;
    let dbus = zbus::fdo::DBusProxy::new(conn).await?;
    if let Ok(owner) = dbus.get_name_owner(bus_name.clone()).await {
        return Ok(owner.to_string());
    }
    let well_known = zbus::names::WellKnownName::from_static_str_unchecked(BUS_NAME);
    if dbus.start_service_by_name(well_known, 0).await.is_ok()
        && let Ok(owner) = dbus.get_name_owner(bus_name.clone()).await
    {
        return Ok(owner.to_string());
    }
    let changes = dbus
        .receive_name_owner_changed_with_args(&[(0, BUS_NAME)])
        .await?;
    spawn_daemon_detached()?;
    if let Ok(owner) = dbus.get_name_owner(bus_name.clone()).await {
        return Ok(owner.to_string());
    }
    wait_for_daemon_owner(&dbus, bus_name, changes).await
}

async fn wait_for_daemon_owner(
    dbus: &zbus::fdo::DBusProxy<'_>,
    bus_name: BusName<'_>,
    mut changes: zbus::fdo::NameOwnerChangedStream,
) -> Result<String, VfsError> {
    let deadline = Instant::now() + DAEMON_START_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(VfsError::ServiceUnavailable);
        }
        let next_change = std::pin::pin!(changes.next());
        let timer = std::pin::pin!(meridian_loop::sleep(remaining));
        match select(next_change, timer).await {
            Either::Left((Some(signal), _)) => {
                if let Ok(args) = signal.args()
                    && let Some(owner) = args.new_owner().as_ref()
                {
                    return Ok(owner.to_string());
                }
            }
            Either::Left((None, _)) | Either::Right(_) => {
                return dbus
                    .get_name_owner(bus_name)
                    .await
                    .map(|owner| owner.to_string())
                    .map_err(|_| VfsError::ServiceUnavailable);
            }
        }
    }
}

async fn with_prompt_object<T, F, Fut>(
    conn: &zbus::Connection,
    allowed_sender: String,
    handler: PromptHandler,
    call: F,
) -> Result<T, VfsError>
where
    F: FnOnce(OwnedObjectPath) -> Fut,
    Fut: std::future::Future<Output = Result<T, zbus::Error>>,
{
    let seq = PROMPT_SEQ.fetch_add(1, Ordering::Relaxed);
    let raw = format!("{OBJECT_PATH}/Prompt/{}/{seq}", std::process::id());
    let path = OwnedObjectPath::try_from(raw)?;
    let (req_tx, req_rx) =
        async_channel::unbounded::<(PromptRequest, oneshot::Sender<PromptReply>)>();
    let _relay = meridian_loop::Task::start(async move {
        while let Ok((request, reply_tx)) = req_rx.recv().await {
            let reply_rx = handler(request);
            meridian_loop::Task::start(async move {
                let _ = reply_tx.send(reply_rx.await.unwrap_or(PromptReply::Cancel));
            })
            .detach();
        }
    });
    let endpoint = PromptEndpoint {
        allowed_sender,
        requests: req_tx,
    };
    conn.object_server().at(&path, endpoint).await?;
    let outcome = call(path.clone()).await;
    let _ = conn
        .object_server()
        .remove::<PromptEndpoint, _>(&path)
        .await;
    outcome.map_err(VfsError::from)
}

pub async fn mount(uri: &str, prompt_handler: PromptHandler) -> Result<MountInfo, VfsError> {
    let conn = session_connection().await?;
    let owner = ensure_daemon(&conn).await?;
    let proxy = VfsManagerProxy::new(&conn).await?;
    let info = with_prompt_object(&conn, owner, prompt_handler, |prompt_path| {
        let proxy = &proxy;
        async move { proxy.mount(uri, BTreeMap::new(), prompt_path).await }
    })
    .await?;
    let mut mounts = cached_mounts();
    mounts.retain(|existing| existing.id != info.id);
    mounts.push(info.clone());
    set_cached_mounts(mounts);
    remember_server(&info.uri);
    Ok(info)
}

pub async fn unmount(id: &str, force: bool) -> Result<(), VfsError> {
    let conn = session_connection().await?;
    ensure_daemon(&conn).await?;
    let proxy = VfsManagerProxy::new(&conn).await?;
    proxy.unmount(id, force).await?;
    let mut mounts = cached_mounts();
    mounts.retain(|existing| existing.id != id);
    set_cached_mounts(mounts);
    Ok(())
}

pub async fn list_mounts() -> Result<Vec<MountInfo>, VfsError> {
    let conn = session_connection().await?;
    ensure_daemon(&conn).await?;
    fetch_mounts(&conn).await
}

/// Lists active VFS mounts only when `spiral-vfsd` already owns its bus name,
/// avoiding spawning the daemon at cold start when no remote mounts exist.
pub async fn list_mounts_if_running() -> Result<Vec<MountInfo>, VfsError> {
    let conn = session_connection().await?;
    if !bus_has_owner(&conn).await? {
        set_cached_mounts(Vec::new());
        return Ok(Vec::new());
    }
    fetch_mounts(&conn).await
}

async fn fetch_mounts(conn: &zbus::Connection) -> Result<Vec<MountInfo>, VfsError> {
    let proxy = VfsManagerProxy::new(conn).await?;
    let mounts = proxy.list_mounts().await?;
    set_cached_mounts(mounts.clone());
    Ok(mounts)
}

pub async fn list_exports(
    uri: &str,
    prompt_handler: PromptHandler,
) -> Result<Vec<ExportEntry>, VfsError> {
    let conn = session_connection().await?;
    let owner = ensure_daemon(&conn).await?;
    let proxy = VfsManagerProxy::new(&conn).await?;
    with_prompt_object(&conn, owner, prompt_handler, |prompt_path| {
        let proxy = &proxy;
        async move { proxy.list_exports(uri, prompt_path).await }
    })
    .await
}

pub async fn list_discovered() -> Result<Vec<DiscoveredEntry>, VfsError> {
    let conn = session_connection().await?;
    ensure_daemon(&conn).await?;
    fetch_discovered(&conn).await
}

/// Lists discovered VFS entries only when `spiral-vfsd` already owns its bus
/// name, avoiding spawning the daemon at cold start.
pub async fn list_discovered_if_running() -> Result<Vec<DiscoveredEntry>, VfsError> {
    let conn = session_connection().await?;
    if !bus_has_owner(&conn).await? {
        set_cached_discovered(Vec::new());
        return Ok(Vec::new());
    }
    fetch_discovered(&conn).await
}

async fn fetch_discovered(conn: &zbus::Connection) -> Result<Vec<DiscoveredEntry>, VfsError> {
    let proxy = VfsManagerProxy::new(conn).await?;
    let entries = proxy.list_discovered().await?;
    set_cached_discovered(entries.clone());
    Ok(entries)
}

pub async fn forget_credentials(uri: &str) -> Result<(), VfsError> {
    let conn = session_connection().await?;
    if !bus_has_owner(&conn).await? {
        return Ok(());
    }
    let proxy = VfsManagerProxy::new(&conn).await?;
    proxy.forget_credentials(uri).await?;
    Ok(())
}
