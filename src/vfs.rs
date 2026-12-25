//! Async session-bus client and presentation cache for `org.hexmoss.Spiral.Vfs1`.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant};

use futures_channel::oneshot;
use futures_util::StreamExt;
use futures_util::future::{Either, select, select_all};
use futures_util::stream::LocalBoxStream;
use spiral_vfs_common::{
    BUS_NAME, DiscoveredEntry, ExportEntry, MANAGER_INTERFACE, MountInfo, OBJECT_PATH, PromptReply,
    PromptRequest, RemoteUri, Scheme, UriError,
};
use std::os::unix::process::CommandExt;
use zbus::names::BusName;
use zbus::zvariant::OwnedObjectPath;

use crate::disks::normalize_lexical;
use crate::location::Location;
use crate::tr;

const MAX_SAVED_SERVERS: usize = 10;
const DAEMON_START_TIMEOUT: Duration = Duration::from_secs(5);
const SIGNAL_COALESCE_DELAY: Duration = Duration::from_millis(80);
const NETWORK_PROTOCOL_TAGS: [&str; 5] = ["SMB", "NFS", "SFTP", "DAV", "DAVS"];

pub type PromptHandler = Rc<dyn Fn(PromptRequest) -> oneshot::Receiver<PromptReply>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VfsEvent {
    MountsChanged,
    MountLost { id: String, reason: String },
    DiscoveryChanged,
    DaemonRestarted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressError {
    Empty,
    UnsupportedScheme(String),
    EmbeddedPassword,
    MissingHost,
    Invalid(String),
}

impl AddressError {
    pub fn message(&self) -> String {
        match self {
            Self::Empty => String::new(),
            Self::UnsupportedScheme(scheme) => {
                tr!("unsupported-server-scheme", scheme = scheme.as_str())
            }
            Self::EmbeddedPassword => tr!("server-address-cannot-include-password"),
            Self::MissingHost => tr!("server-address-needs-host"),
            Self::Invalid(detail) => tr!("invalid-server-address", detail = detail.as_str()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAddress {
    pub uri: RemoteUri,
    pub is_cleartext: bool,
}

static SESSION_CONN: LazyLock<Mutex<Option<zbus::Connection>>> = LazyLock::new(|| Mutex::new(None));
static MOUNTS_CACHE: LazyLock<RwLock<Vec<MountInfo>>> = LazyLock::new(|| RwLock::new(Vec::new()));
static DISCOVERED_CACHE: LazyLock<RwLock<Vec<DiscoveredEntry>>> =
    LazyLock::new(|| RwLock::new(Vec::new()));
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

async fn session_connection() -> Result<zbus::Connection, String> {
    if let Some(conn) = cached_open_session() {
        return Ok(conn);
    }
    let fresh = zbus::Connection::session()
        .await
        .map_err(|err| err.to_string())?;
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

pub fn validate_server_address(raw: &str) -> Result<ParsedAddress, AddressError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AddressError::Empty);
    }
    let Some((scheme_raw, _)) = trimmed.split_once("://") else {
        return Err(AddressError::Invalid(trimmed.to_owned()));
    };
    if scheme_raw.is_empty() {
        return Err(AddressError::Invalid(trimmed.to_owned()));
    }
    match RemoteUri::parse(trimmed) {
        Ok(uri) => Ok(ParsedAddress {
            is_cleartext: uri.scheme() == Scheme::Dav,
            uri,
        }),
        Err(UriError::UnsupportedScheme(err)) => Err(AddressError::UnsupportedScheme(err.0)),
        Err(UriError::EmbeddedPassword) => Err(AddressError::EmbeddedPassword),
        Err(UriError::MissingHost) => Err(AddressError::MissingHost),
        Err(err) => Err(AddressError::Invalid(err.to_string())),
    }
}

pub fn network_protocol_tag(raw: &str) -> Option<&'static str> {
    NETWORK_PROTOCOL_TAGS
        .into_iter()
        .find(|&tag| tag.eq_ignore_ascii_case(raw))
}

pub fn saved_servers() -> Vec<String> {
    crate::prefs::with_views(|views| views.network_servers.clone())
}

pub fn remember_server(raw_uri: &str) {
    let Ok(parsed) = RemoteUri::parse(raw_uri) else {
        return;
    };
    if parsed.scheme().is_removable() {
        return;
    }
    let canonical = parsed.as_str().to_owned();
    crate::prefs::change_views(|views| {
        views.network_servers.retain(|entry| {
            entry != &canonical
                && RemoteUri::parse(entry).map_or(true, |existing| existing != parsed)
        });
        views.network_servers.insert(0, canonical);
        views.network_servers.truncate(MAX_SAVED_SERVERS);
    });
}

pub fn forget_server(raw_uri: &str) {
    let parsed = RemoteUri::parse(raw_uri).ok();
    crate::prefs::change_views(|views| {
        views.network_servers.retain(|entry| {
            entry != raw_uri
                && parsed
                    .as_ref()
                    .is_none_or(|target| RemoteUri::parse(entry).ok().as_ref() != Some(target))
        });
    });
}

/// Removes `raw_uri` from saved servers and clears any matching daemon-stored credentials.
pub fn forget_server_and_credentials(raw_uri: &str) {
    forget_server(raw_uri);
    let uri = raw_uri.to_owned();
    meridian_loop::Task::start(async move {
        if let Err(err) = forget_credentials(&uri).await {
            tracing::debug!("could not clear stored credentials: {err}");
        }
    })
    .detach();
}

pub fn saved_server_label(uri: &RemoteUri) -> String {
    let has_path = uri.path() != "/";
    if has_path {
        return uri.display_label();
    }
    let host = uri.display_label();
    match uri.username() {
        Some(user) => tr!("user-on-host", user = user, host = host),
        None => host,
    }
}

pub fn mount_subtitle(uri: &RemoteUri) -> String {
    let host = match uri.port() {
        Some(port) if uri.host().contains(':') => format!("[{}]:{port}", uri.host()),
        Some(port) => format!("{}:{port}", uri.host()),
        None => uri.host().to_owned(),
    };
    match uri.username() {
        Some(user) => tr!("user-on-host", user = user, host = host),
        None => host,
    }
}

pub fn set_cached_mounts(mounts: Vec<MountInfo>) {
    *MOUNTS_CACHE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = mounts;
}

pub fn cached_mounts() -> Vec<MountInfo> {
    MOUNTS_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

pub fn set_cached_discovered(entries: Vec<DiscoveredEntry>) {
    *DISCOVERED_CACHE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = entries;
}

pub fn cached_discovered() -> Vec<DiscoveredEntry> {
    DISCOVERED_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

pub fn cached_mount_for_path(path: &Path) -> Option<MountInfo> {
    let mounts = MOUNTS_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    mount_for_path_in(path, &mounts).cloned()
}

pub fn has_xattrs_for_path(path: &Path) -> Option<bool> {
    cached_mount_for_path(path).map(|mount| mount.has_xattrs)
}

pub fn cached_mount_for_uri(uri: &RemoteUri) -> Option<(MountInfo, PathBuf)> {
    let mounts = MOUNTS_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    mount_for_uri_in(uri, &mounts)
}

pub fn remote_uri_for_path(path: &Path) -> Option<RemoteUri> {
    let mounts = MOUNTS_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    remote_uri_for_path_in(path, &mounts)
}

pub fn friendly_display_name_for_path(path: &Path) -> Option<String> {
    let mounts = MOUNTS_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let normalized = normalize_lexical(path);
    let mount = mount_for_path_in(&normalized, &mounts)?;
    (normalized == normalize_lexical(Path::new(&mount.mount_path)))
        .then(|| mount.display_name.clone())
}

pub fn friendly_icon_for_path(path: &Path) -> Option<&'static str> {
    let mount = cached_mount_for_path(path)?;
    Some(if mount.is_removable {
        "phone-symbolic"
    } else {
        "folder-remote-symbolic"
    })
}

pub fn friendly_crumbs_for_path(path: &Path) -> Option<Vec<(Option<String>, String, Location)>> {
    let mounts = MOUNTS_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    friendly_crumbs_in(path, &mounts)
}

pub fn parent_for_managed_root(path: &Path) -> Option<Option<Location>> {
    let normalized = normalize_lexical(path);
    let mounts = MOUNTS_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(mount) = mount_for_path_in(&normalized, &mounts)
        && normalized == normalize_lexical(Path::new(&mount.mount_path))
    {
        let host = RemoteUri::parse(&mount.uri)
            .ok()
            .filter(|uri| matches!(uri.scheme(), Scheme::Smb | Scheme::Nfs))
            .map(|uri| Location::RemoteHost(uri.host_only_uri()));
        return Some(host);
    }
    let root = spiral_vfs_common::mount_root().ok()?;
    let rel = normalized.strip_prefix(normalize_lexical(&root)).ok()?;
    (rel.components().count() == 1).then_some(None)
}

pub fn mount_for_path_in<'a>(path: &Path, mounts: &'a [MountInfo]) -> Option<&'a MountInfo> {
    let normalized = normalize_lexical(path);
    mounts
        .iter()
        .filter_map(|mount| {
            let root = normalize_lexical(Path::new(&mount.mount_path));
            normalized
                .starts_with(&root)
                .then_some((root.as_os_str().len(), mount))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, mount)| mount)
}

pub fn remote_uri_for_path_in(path: &Path, mounts: &[MountInfo]) -> Option<RemoteUri> {
    let normalized = normalize_lexical(path);
    let mount = mount_for_path_in(&normalized, mounts)?;
    let root = normalize_lexical(Path::new(&mount.mount_path));
    let base = RemoteUri::parse(&mount.uri).ok()?;
    let rel = normalized.strip_prefix(&root).ok()?;
    let mut joined = base;
    for component in rel.components() {
        let Component::Normal(segment) = component else {
            continue;
        };
        joined = joined.join_relative(&segment.to_string_lossy()).ok()?;
    }
    Some(joined)
}

pub fn mount_for_uri_in(target: &RemoteUri, mounts: &[MountInfo]) -> Option<(MountInfo, PathBuf)> {
    mounts
        .iter()
        .filter_map(|mount| {
            let base = RemoteUri::parse(&mount.uri).ok()?;
            if base.scheme() != target.scheme()
                || base.username() != target.username()
                || base.host() != target.host()
                || base.effective_port() != target.effective_port()
            {
                return None;
            }
            let suffix = relative_uri_suffix(base.path(), target.path())?;
            let mut full = PathBuf::from(&mount.mount_path);
            for segment in suffix.split('/').filter(|part| !part.is_empty()) {
                full.push(segment);
            }
            Some((base.path().len(), mount.clone(), full))
        })
        .max_by_key(|(len, _, _)| *len)
        .map(|(_, mount, full)| (mount, full))
}

fn relative_uri_suffix<'a>(base_path: &str, target_path: &'a str) -> Option<&'a str> {
    if base_path == target_path {
        return Some("");
    }
    if base_path == "/" {
        return target_path.strip_prefix('/');
    }
    target_path.strip_prefix(base_path)?.strip_prefix('/')
}

pub fn friendly_crumbs_in(
    path: &Path,
    mounts: &[MountInfo],
) -> Option<Vec<(Option<String>, String, Location)>> {
    let normalized = normalize_lexical(path);
    let mount = mount_for_path_in(&normalized, mounts)?;
    let root = normalize_lexical(Path::new(&mount.mount_path));
    let rel = normalized.strip_prefix(&root).ok()?;
    let icon = if mount.is_removable {
        "phone-symbolic"
    } else {
        "folder-remote-symbolic"
    };
    let mut crumbs = vec![(
        Some(icon.to_owned()),
        mount.display_name.clone(),
        Location::Path(root.clone()),
    )];
    let mut acc = root;
    for component in rel.components() {
        acc.push(component);
        crumbs.push((
            None,
            component.as_os_str().to_string_lossy().into_owned(),
            Location::Path(acc.clone()),
        ));
    }
    Some(crumbs)
}

fn discovered_icon_name(entry: &DiscoveredEntry) -> String {
    let base = entry
        .icon_name
        .strip_suffix("-symbolic")
        .unwrap_or(&entry.icon_name);
    let is_root = RemoteUri::parse(&entry.uri).is_ok_and(|uri| uri.path() == "/");
    if base.is_empty() || (is_root && base == "folder-remote") {
        "network-server".to_owned()
    } else {
        base.to_owned()
    }
}

pub fn discovered_file_entries(entries: &[DiscoveredEntry]) -> Vec<crate::file_utils::FileEntry> {
    entries
        .iter()
        .filter(|entry| !entry.is_removable)
        .filter_map(|entry| {
            let tag = network_protocol_tag(&entry.protocol_tag)?;
            let icon = discovered_icon_name(entry);
            Some(crate::file_utils::FileEntry {
                path: PathBuf::from(format!("/network/{}", entry.id)),
                name: entry.display_name.clone(),
                display_name: entry.display_name.clone(),
                is_dir: true,
                mime_type: meridian_desktop::mime::FOLDER.to_owned(),
                icon_name: icon,
                target_uri: Some(entry.uri.clone()),
                protocol_tag: Some(tag.to_owned()),
                ..Default::default()
            })
        })
        .collect()
}

pub fn export_file_entries(exports: &[ExportEntry]) -> Vec<crate::file_utils::FileEntry> {
    exports
        .iter()
        .map(|export| crate::file_utils::FileEntry {
            path: PathBuf::from(format!("/network-export/{}", export.uri)),
            name: export.name.clone(),
            display_name: export.name.clone(),
            is_dir: true,
            mime_type: meridian_desktop::mime::FOLDER.to_owned(),
            icon_name: "folder-remote".to_owned(),
            target_uri: Some(export.uri.clone()),
            ..Default::default()
        })
        .collect()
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

async fn bus_has_owner(conn: &zbus::Connection) -> Result<bool, String> {
    let bus_name = BusName::try_from(BUS_NAME).map_err(|err| err.to_string())?;
    let dbus = zbus::fdo::DBusProxy::new(conn)
        .await
        .map_err(|err| err.to_string())?;
    Ok(dbus.name_has_owner(bus_name).await.unwrap_or(false))
}

async fn apply_discovery(enable: bool) -> Result<(), String> {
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
    let proxy = VfsManagerProxy::new(&conn)
        .await
        .map_err(|err| err.to_string())?;
    let call = if enable {
        proxy.start_discovery().await
    } else {
        proxy.stop_discovery().await
    };
    call.map_err(format_dbus_error)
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

fn spawn_daemon_detached() -> Result<(), String> {
    let binary = find_daemon_binary();
    Command::new(&binary)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map(drop)
        .map_err(|err| format!("failed to start {}: {err}", binary.display()))
}

async fn ensure_daemon(conn: &zbus::Connection) -> Result<String, String> {
    let bus_name = BusName::try_from(BUS_NAME).map_err(|err| err.to_string())?;
    let dbus = zbus::fdo::DBusProxy::new(conn)
        .await
        .map_err(|err| err.to_string())?;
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
        .await
        .map_err(|err| err.to_string())?;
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
) -> Result<String, String> {
    let deadline = Instant::now() + DAEMON_START_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(tr!("vfs-service-unavailable"));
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
                    .map_err(|_| tr!("vfs-service-unavailable"));
            }
        }
    }
}

async fn with_prompt_object<T, F, Fut>(
    conn: &zbus::Connection,
    allowed_sender: String,
    handler: PromptHandler,
    call: F,
) -> Result<T, String>
where
    F: FnOnce(OwnedObjectPath) -> Fut,
    Fut: std::future::Future<Output = Result<T, zbus::Error>>,
{
    let seq = PROMPT_SEQ.fetch_add(1, Ordering::Relaxed);
    let raw = format!("{OBJECT_PATH}/Prompt/{}/{seq}", std::process::id());
    let path = OwnedObjectPath::try_from(raw).map_err(|err| err.to_string())?;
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
    conn.object_server()
        .at(&path, endpoint)
        .await
        .map_err(|err| err.to_string())?;
    let outcome = call(path.clone()).await;
    let _ = conn
        .object_server()
        .remove::<PromptEndpoint, _>(&path)
        .await;
    outcome.map_err(format_dbus_error)
}

pub async fn mount(uri: &str, prompt_handler: PromptHandler) -> Result<MountInfo, String> {
    let conn = session_connection().await?;
    let owner = ensure_daemon(&conn).await?;
    let proxy = VfsManagerProxy::new(&conn)
        .await
        .map_err(|err| err.to_string())?;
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

pub async fn unmount(id: &str, force: bool) -> Result<(), String> {
    let conn = session_connection().await?;
    ensure_daemon(&conn).await?;
    let proxy = VfsManagerProxy::new(&conn)
        .await
        .map_err(|err| err.to_string())?;
    proxy.unmount(id, force).await.map_err(format_dbus_error)?;
    let mut mounts = cached_mounts();
    mounts.retain(|existing| existing.id != id);
    set_cached_mounts(mounts);
    Ok(())
}

pub async fn list_mounts() -> Result<Vec<MountInfo>, String> {
    let conn = session_connection().await?;
    ensure_daemon(&conn).await?;
    fetch_mounts(&conn).await
}

/// Lists active VFS mounts only when `spiral-vfsd` already owns its bus name,
/// avoiding spawning the daemon at cold start when no remote mounts exist.
pub async fn list_mounts_if_running() -> Result<Vec<MountInfo>, String> {
    let conn = session_connection().await?;
    if !bus_has_owner(&conn).await? {
        set_cached_mounts(Vec::new());
        return Ok(Vec::new());
    }
    fetch_mounts(&conn).await
}

async fn fetch_mounts(conn: &zbus::Connection) -> Result<Vec<MountInfo>, String> {
    let proxy = VfsManagerProxy::new(conn)
        .await
        .map_err(|err| err.to_string())?;
    let mounts = proxy.list_mounts().await.map_err(format_dbus_error)?;
    set_cached_mounts(mounts.clone());
    Ok(mounts)
}

pub async fn list_exports(
    uri: &str,
    prompt_handler: PromptHandler,
) -> Result<Vec<ExportEntry>, String> {
    let conn = session_connection().await?;
    let owner = ensure_daemon(&conn).await?;
    let proxy = VfsManagerProxy::new(&conn)
        .await
        .map_err(|err| err.to_string())?;
    with_prompt_object(&conn, owner, prompt_handler, |prompt_path| {
        let proxy = &proxy;
        async move { proxy.list_exports(uri, prompt_path).await }
    })
    .await
}

pub async fn list_discovered() -> Result<Vec<DiscoveredEntry>, String> {
    let conn = session_connection().await?;
    ensure_daemon(&conn).await?;
    fetch_discovered(&conn).await
}

/// Lists discovered VFS entries only when `spiral-vfsd` already owns its bus
/// name, avoiding spawning the daemon at cold start.
pub async fn list_discovered_if_running() -> Result<Vec<DiscoveredEntry>, String> {
    let conn = session_connection().await?;
    if !bus_has_owner(&conn).await? {
        set_cached_discovered(Vec::new());
        return Ok(Vec::new());
    }
    fetch_discovered(&conn).await
}

async fn fetch_discovered(conn: &zbus::Connection) -> Result<Vec<DiscoveredEntry>, String> {
    let proxy = VfsManagerProxy::new(conn)
        .await
        .map_err(|err| err.to_string())?;
    let entries = proxy.list_discovered().await.map_err(format_dbus_error)?;
    set_cached_discovered(entries.clone());
    Ok(entries)
}

pub async fn forget_credentials(uri: &str) -> Result<(), String> {
    let conn = session_connection().await?;
    if !bus_has_owner(&conn).await? {
        return Ok(());
    }
    let proxy = VfsManagerProxy::new(&conn)
        .await
        .map_err(|err| err.to_string())?;
    proxy
        .forget_credentials(uri)
        .await
        .map_err(format_dbus_error)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SignalKind {
    Changed,
    MountLost,
    DiscoveryChanged,
    OwnerChanged,
}

type TaggedStream = (SignalKind, LocalBoxStream<'static, zbus::Message>);

#[derive(Default)]
struct CoalescedSignals {
    mounts_changed: bool,
    discovery_changed: bool,
    restarted: bool,
    lost: Vec<(String, String)>,
}

impl CoalescedSignals {
    fn is_empty(&self) -> bool {
        !self.mounts_changed && !self.discovery_changed && !self.restarted && self.lost.is_empty()
    }

    fn record(&mut self, kind: SignalKind, message: &zbus::Message) {
        match kind {
            SignalKind::Changed => self.mounts_changed = true,
            SignalKind::MountLost => {
                if let Ok((id, reason)) = message.body().deserialize::<(String, String)>() {
                    self.lost.push((id, reason));
                }
                self.mounts_changed = true;
            }
            SignalKind::DiscoveryChanged => self.discovery_changed = true,
            SignalKind::OwnerChanged => {
                if let Ok((_, _, new_owner)) =
                    message.body().deserialize::<(String, String, String)>()
                    && !new_owner.is_empty()
                {
                    self.restarted = true;
                    self.mounts_changed = true;
                    self.discovery_changed = true;
                }
            }
        }
    }

    fn flush(&mut self, on_event: &impl Fn(VfsEvent)) {
        for (id, reason) in self.lost.drain(..) {
            on_event(VfsEvent::MountLost { id, reason });
        }
        if std::mem::take(&mut self.restarted) {
            on_event(VfsEvent::DaemonRestarted);
        }
        if std::mem::take(&mut self.mounts_changed) {
            on_event(VfsEvent::MountsChanged);
        }
        if std::mem::take(&mut self.discovery_changed) {
            on_event(VfsEvent::DiscoveryChanged);
        }
    }
}

/// Subscribes to `org.hexmoss.Spiral.Vfs1.Manager` signals, draining all
/// streams continuously and coalescing bursts before notifying `on_event`.
pub fn watch_signals(on_event: impl Fn(VfsEvent) + 'static) -> meridian_loop::Task {
    meridian_loop::Task::start(async move {
        if let Err(err) = run_signal_watch(on_event).await {
            tracing::debug!("vfs signal watcher stopped: {err}");
        }
    })
}

async fn subscribe_signals(conn: &zbus::Connection) -> Result<Vec<TaggedStream>, String> {
    let proxy: zbus::Proxy<'_> = zbus::proxy::Builder::new(conn)
        .destination(BUS_NAME)
        .map_err(|err| err.to_string())?
        .path(OBJECT_PATH)
        .map_err(|err| err.to_string())?
        .interface(MANAGER_INTERFACE)
        .map_err(|err| err.to_string())?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .map_err(|err| err.to_string())?;
    let dbus = zbus::fdo::DBusProxy::new(conn)
        .await
        .map_err(|err| err.to_string())?;
    let changed = proxy.receive_signal("Changed").await;
    let lost = proxy.receive_signal("MountLost").await;
    let discovery = proxy.receive_signal("DiscoveryChanged").await;
    let owner = dbus
        .receive_name_owner_changed_with_args(&[(0, BUS_NAME)])
        .await;
    Ok(vec![
        (
            SignalKind::Changed,
            changed.map_err(|e| e.to_string())?.boxed_local(),
        ),
        (
            SignalKind::MountLost,
            lost.map_err(|e| e.to_string())?.boxed_local(),
        ),
        (
            SignalKind::DiscoveryChanged,
            discovery.map_err(|e| e.to_string())?.boxed_local(),
        ),
        (
            SignalKind::OwnerChanged,
            owner
                .map_err(|e| e.to_string())?
                .map(|sig| sig.message().clone())
                .boxed_local(),
        ),
    ])
}

fn apply_stream_item(
    streams: &mut Vec<TaggedStream>,
    pending: &mut CoalescedSignals,
    index: usize,
    item: Option<zbus::Message>,
) {
    let kind = streams[index].0;
    match item {
        Some(message) => pending.record(kind, &message),
        None => drop(streams.remove(index)),
    }
}

async fn run_signal_watch(on_event: impl Fn(VfsEvent)) -> Result<(), String> {
    let conn = session_connection().await?;
    let mut streams = subscribe_signals(&conn).await?;
    let mut pending = CoalescedSignals::default();
    while !streams.is_empty() {
        let next_msg = select_all(streams.iter_mut().map(|(_, stream)| stream.next()));
        if pending.is_empty() {
            let (item, index, _) = next_msg.await;
            apply_stream_item(&mut streams, &mut pending, index, item);
            continue;
        }
        let wait = std::pin::pin!(meridian_loop::sleep(SIGNAL_COALESCE_DELAY));
        match select(next_msg, wait).await {
            Either::Left(((item, index, _), _)) => {
                apply_stream_item(&mut streams, &mut pending, index, item);
            }
            Either::Right(_) => {
                if pending.restarted {
                    DISCOVERY_APPLIED.store(false, Ordering::Release);
                    schedule_discovery_reconcile();
                }
                pending.flush(&on_event);
            }
        }
    }
    Ok(())
}

fn format_dbus_error(err: zbus::Error) -> String {
    match err {
        zbus::Error::MethodError(_, Some(detail), _) => detail,
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_mount(uri: &str, mount_path: &str, display_name: &str, removable: bool) -> MountInfo {
        let parsed = RemoteUri::parse(uri).expect("valid mount uri");
        MountInfo {
            id: parsed.mount_id(),
            uri: parsed.as_str().to_owned(),
            mount_path: mount_path.to_owned(),
            display_name: display_name.to_owned(),
            icon_name: parsed.scheme().icon_name().to_owned(),
            protocol_tag: parsed.scheme().protocol_tag().to_owned(),
            is_removable: removable,
            can_copy_range: false,
            has_random_write: true,
            has_xattrs: false,
        }
    }

    #[test]
    fn remote_uri_and_breadcrumb_mapping_round_trip() {
        let mounts = vec![sample_mount(
            "smb://nas.local/media",
            "/run/user/1000/spiral-vfs/smb-nas-local-media-1234",
            "media on nas.local",
            false,
        )];
        let sub = Path::new("/run/user/1000/spiral-vfs/smb-nas-local-media-1234/Films/2026");
        let uri = remote_uri_for_path_in(sub, &mounts).expect("mapped uri");
        assert_eq!(uri.as_str(), "smb://nas.local/media/Films/2026");

        let (_, back_path) = mount_for_uri_in(&uri, &mounts).expect("reverse map");
        assert_eq!(back_path, sub);

        let crumbs = friendly_crumbs_in(sub, &mounts).expect("crumbs");
        let labels: Vec<&str> = crumbs.iter().map(|(_, name, _)| name.as_str()).collect();
        assert_eq!(labels, ["media on nas.local", "Films", "2026"]);
        assert_eq!(
            crumbs[0].2,
            Location::Path(PathBuf::from(
                "/run/user/1000/spiral-vfs/smb-nas-local-media-1234"
            ))
        );
    }

    #[test]
    fn mount_for_uri_respects_path_segment_boundaries() {
        let mounts = vec![sample_mount(
            "sftp://host/srv/data",
            "/run/user/1000/spiral-vfs/sftp-host-data-1",
            "data on host",
            false,
        )];
        let sibling = RemoteUri::parse("sftp://host/srv/database").expect("sibling uri");
        assert!(mount_for_uri_in(&sibling, &mounts).is_none());

        let child = RemoteUri::parse("sftp://host/srv/data/report.pdf").expect("child uri");
        let (_, path) = mount_for_uri_in(&child, &mounts).expect("child match");
        assert_eq!(
            path,
            PathBuf::from("/run/user/1000/spiral-vfs/sftp-host-data-1/report.pdf")
        );
    }

    #[test]
    fn validate_server_address_accepts_supported_flags_cleartext_and_rejects_bad_input() {
        for ok in [
            "smb://nas.local/",
            "smb://nas.local/share",
            "sftp://alice@box.local/srv",
            "ssh://box.local/",
            "davs://cloud.example/dav",
            "mtp://usb-001-002/",
            "nfs://nas.local/export",
        ] {
            let parsed = validate_server_address(ok).expect(ok);
            assert!(!parsed.is_cleartext, "{ok} should not be cleartext");
        }
        let dav = validate_server_address("dav://nas.local/webdav").expect("dav valid");
        assert!(dav.is_cleartext);

        assert_eq!(validate_server_address("   "), Err(AddressError::Empty));
        assert!(matches!(
            validate_server_address("ftp://files.example/"),
            Err(AddressError::UnsupportedScheme(s)) if s == "ftp"
        ));
        assert_eq!(
            validate_server_address("smb://user:pass@nas.local/share"),
            Err(AddressError::EmbeddedPassword)
        );
        assert_eq!(
            validate_server_address("smb:///share"),
            Err(AddressError::MissingHost)
        );
        assert!(matches!(
            validate_server_address("not-a-uri"),
            Err(AddressError::Invalid(_))
        ));
    }

    #[test]
    fn discovered_file_entries_keep_only_supported_network_protocol_tags() {
        let raw = vec![
            DiscoveredEntry {
                id: "1".into(),
                uri: "smb://nas.local/".into(),
                display_name: "NAS".into(),
                icon_name: "network-server".into(),
                protocol_tag: "SMB".into(),
                is_removable: false,
                bus_device: String::new(),
            },
            DiscoveredEntry {
                id: "2".into(),
                uri: "mtp://usb-001-002/".into(),
                display_name: "Phone".into(),
                icon_name: "phone".into(),
                protocol_tag: "MTP".into(),
                is_removable: true,
                bus_device: "1:002".into(),
            },
            DiscoveredEntry {
                id: "3".into(),
                uri: "ftp://old.local/".into(),
                display_name: "Old".into(),
                icon_name: "network-server".into(),
                protocol_tag: "FTP".into(),
                is_removable: false,
                bus_device: String::new(),
            },
        ];
        let entries = discovered_file_entries(&raw);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].display_name, "NAS");
        assert_eq!(entries[0].protocol_tag.as_deref(), Some("SMB"));
        assert_eq!(entries[0].target_uri.as_deref(), Some("smb://nas.local/"));
    }

    #[test]
    fn discovered_file_entries_use_full_color_host_and_share_icons() {
        let entry = |id: &str, uri: &str, icon_name: &str, protocol_tag: &str| DiscoveredEntry {
            id: id.into(),
            uri: uri.into(),
            display_name: id.into(),
            icon_name: icon_name.into(),
            protocol_tag: protocol_tag.into(),
            is_removable: false,
            bus_device: String::new(),
        };
        let raw = vec![
            entry(
                "smb-host",
                "smb://thinkcentre/",
                "folder-remote-symbolic",
                "SMB",
            ),
            entry(
                "sftp-host",
                "sftp://box.local/",
                "folder-remote-symbolic",
                "SFTP",
            ),
            entry(
                "nfs-export",
                "nfs://thinkcentre/bak",
                "folder-remote-symbolic",
                "NFS",
            ),
            entry("empty-icon", "dav://files.local/share", "", "DAV"),
            entry("symbolic-only", "davs://files.local/", "-symbolic", "DAVS"),
            entry(
                "custom-icon",
                "smb://workgroup/",
                "network-workgroup-symbolic",
                "SMB",
            ),
        ];
        let entries = discovered_file_entries(&raw);
        let icons: Vec<(&str, &str)> = entries
            .iter()
            .map(|item| {
                assert!(
                    !item.icon_name.ends_with("-symbolic"),
                    "{} kept symbolic suffix: {}",
                    item.name,
                    item.icon_name
                );
                (item.name.as_str(), item.icon_name.as_str())
            })
            .collect();
        let expected = vec![
            ("smb-host", "network-server"),
            ("sftp-host", "network-server"),
            ("nfs-export", "folder-remote"),
            ("empty-icon", "network-server"),
            ("symbolic-only", "network-server"),
            ("custom-icon", "network-workgroup"),
        ];
        assert_eq!(icons, expected);
    }
}
