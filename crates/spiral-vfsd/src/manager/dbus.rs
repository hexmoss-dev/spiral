use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_io::Timer;
use futures_util::StreamExt;
use futures_util::future::{Either, select};
use futures_util::pin_mut;
use spiral_vfs_common::{
    DiscoveredEntry, ExportEntry, HostKeyStatus, MountInfo, OBJECT_PATH, PROMPT_INTERFACE,
    PromptReply, PromptRequest,
};
use tracing::{debug, warn};
use zbus::fdo::{self, DBusProxy};
use zbus::names::{BusName, OwnedUniqueName};
use zbus::object_server::SignalEmitter;
use zbus::{Connection, interface};
use zvariant::ObjectPath;

use super::Supervisor;
use crate::error::VfsdDbusError;
use crate::known_hosts::{default_ssh_dir, record_accepted_host_key};

const PROMPT_TIMEOUT: Duration = Duration::from_mins(5);

pub struct VfsManager {
    supervisor: Arc<Supervisor>,
}

impl VfsManager {
    pub const fn new(supervisor: Arc<Supervisor>) -> Self {
        Self { supervisor }
    }
}

#[interface(name = "org.hexmoss.Spiral.Vfs1.Manager")]
impl VfsManager {
    async fn mount(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        uri: &str,
        options: BTreeMap<String, String>,
        prompt_path: ObjectPath<'_>,
    ) -> fdo::Result<MountInfo> {
        let sender = require_unique_sender(&header)?;
        self.supervisor
            .mount(uri, options, prompt_path, sender)
            .await
            .map_err(Into::into)
    }

    async fn unmount(&self, mount_id: &str, force: bool) -> Result<(), VfsdDbusError> {
        self.supervisor
            .unmount(mount_id, force)
            .await
            .map_err(Into::into)
    }

    fn list_mounts(&self) -> Vec<MountInfo> {
        self.supervisor.list_mounts()
    }

    async fn list_exports(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        uri: &str,
        prompt_path: ObjectPath<'_>,
    ) -> fdo::Result<Vec<ExportEntry>> {
        let sender = require_unique_sender(&header)?;
        self.supervisor
            .list_exports(uri, prompt_path, sender)
            .await
            .map_err(Into::into)
    }

    async fn forget_credentials(&self, uri: &str) -> fdo::Result<()> {
        self.supervisor
            .forget_credentials(uri)
            .await
            .map_err(Into::into)
    }

    async fn start_discovery(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> fdo::Result<()> {
        let sender = require_unique_sender(&header)?;
        self.supervisor.start_discovery(&sender).await;
        Ok(())
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "zbus interface macro extracts message header by value"
    )]
    fn stop_discovery(&self, #[zbus(header)] header: zbus::message::Header<'_>) -> fdo::Result<()> {
        let sender = require_unique_sender(&header)?;
        self.supervisor.stop_discovery(&sender);
        Ok(())
    }

    fn list_discovered(&self) -> Vec<DiscoveredEntry> {
        self.supervisor.list_discovered()
    }

    #[zbus(signal)]
    pub async fn changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn mount_lost(
        emitter: &SignalEmitter<'_>,
        mount_id: &str,
        reason: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn discovery_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

pub async fn watch_name_owners(connection: Connection, supervisor: Arc<Supervisor>) {
    let proxy = match DBusProxy::new(&connection).await {
        Ok(proxy) => proxy,
        Err(err) => {
            warn!(%err, "failed to create D-Bus proxy for discovery lease tracking");
            return;
        }
    };
    let mut stream = match proxy.receive_name_owner_changed().await {
        Ok(stream) => stream,
        Err(err) => {
            warn!(%err, "failed to subscribe to NameOwnerChanged");
            return;
        }
    };
    while let Some(signal) = stream.next().await {
        if let Ok(args) = signal.args()
            && args.new_owner().is_none()
        {
            supervisor.handle_name_lost(args.name().as_str());
        }
    }
}

pub async fn emit_discovery_changed(connection: &Connection) {
    if let Ok(emitter) = SignalEmitter::new(connection, OBJECT_PATH)
        && let Err(err) = VfsManager::discovery_changed(&emitter).await
    {
        debug!(%err, "failed to emit DiscoveryChanged signal");
    }
}

fn require_unique_sender(header: &zbus::message::Header<'_>) -> fdo::Result<OwnedUniqueName> {
    header
        .sender()
        .map(|name| name.to_owned().into())
        .ok_or_else(|| fdo::Error::AccessDenied("D-Bus message is missing unique sender".into()))
}

pub(super) async fn relay_prompt(
    connection: Connection,
    sender: OwnedUniqueName,
    prompt_path: zvariant::OwnedObjectPath,
    request: PromptRequest,
) -> PromptReply {
    if prompt_path.as_str() == "/" {
        return PromptReply::Cancel;
    }
    let destination = BusName::from(sender.clone());
    let body = (&request,);
    let call = connection.call_method(
        Some(destination),
        prompt_path.as_str(),
        Some(PROMPT_INTERFACE),
        "Ask",
        &body,
    );
    let timer = Timer::after(PROMPT_TIMEOUT);
    pin_mut!(call, timer);
    let message = match select(call, timer).await {
        Either::Left((Ok(msg), _)) => msg,
        Either::Left((Err(err), _)) => {
            debug!(%err, peer = %sender, "prompt callback failed");
            return PromptReply::Cancel;
        }
        Either::Right(_) => {
            debug!(peer = %sender, "prompt callback timed out");
            return PromptReply::Cancel;
        }
    };
    if message.header().sender() != Some(&sender.as_ref()) {
        warn!(peer = %sender, "discarding prompt reply from mismatched D-Bus sender");
        return PromptReply::Cancel;
    }
    let reply = match message.body().deserialize::<PromptReply>() {
        Ok(reply) => reply,
        Err(err) => {
            warn!(%err, peer = %sender, "failed to decode prompt reply");
            return PromptReply::Cancel;
        }
    };
    maybe_persist_host_key(&request, &reply);
    reply
}

fn maybe_persist_host_key(request: &PromptRequest, reply: &PromptReply) {
    let (
        PromptRequest::HostKey {
            host,
            port,
            status,
            algorithm,
            public_key,
            sha256_fingerprint,
            ..
        },
        PromptReply::Accept { remember: true },
    ) = (request, reply)
    else {
        return;
    };
    if *status != HostKeyStatus::Unknown {
        warn!(host, port, "refusing to replace a changed SSH host key");
        return;
    }
    let ssh_dir = match default_ssh_dir() {
        Ok(dir) => dir,
        Err(err) => {
            warn!(%err, "failed to resolve SSH directory for known_hosts");
            return;
        }
    };
    if let Err(err) = record_accepted_host_key(
        &ssh_dir,
        host,
        *port,
        *status,
        algorithm,
        public_key,
        sha256_fingerprint,
    ) {
        warn!(%err, host, port, "failed to append accepted SSH host key");
    }
}
