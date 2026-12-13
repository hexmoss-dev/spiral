use std::collections::HashMap;
use std::sync::Mutex;

use oo7::Secret;
use oo7::dbus::{Collection, Item, Service};
use spiral_vfs_common::{AuthScope, Credentials, RemoteUri, Scheme};
use tracing::{debug, warn};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::worker_spawn::PromptedCredentials;

const CREDENTIALS_SCHEMA: &str = "io.github.meridian_de.Spiral.Vfs.Credentials";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CredentialKey {
    protocol: String,
    host: String,
    port: String,
    share: String,
    user: String,
}

impl CredentialKey {
    fn from_uri(uri: &RemoteUri, user: &str) -> Self {
        Self {
            protocol: uri.scheme().as_str().to_owned(),
            host: uri.host().to_owned(),
            port: port_attribute(uri),
            share: share_attribute(uri),
            user: user.to_owned(),
        }
    }

    fn matches(&self, uri: &RemoteUri, user: Option<&str>) -> bool {
        self.protocol == uri.scheme().as_str()
            && self.host == uri.host()
            && self.port == port_attribute(uri)
            && self.share == share_attribute(uri)
            && user.is_none_or(|expected| self.user == expected)
    }
}

#[derive(Zeroize, ZeroizeOnDrop)]
pub struct SavedLookup {
    pub credentials: Credentials,
    pub username: String,
}

#[derive(Default)]
pub struct CredentialStore {
    session_fallback: Mutex<HashMap<CredentialKey, Credentials>>,
}

impl CredentialStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn lookup(&self, uri: &RemoteUri) -> Option<SavedLookup> {
        if let Some(found) = self.lookup_fallback(uri) {
            return Some(found);
        }
        let service = match Service::new().await {
            Ok(service) => service,
            Err(err) => {
                debug!(%err, "secret service unavailable during credential lookup");
                return None;
            }
        };
        let filter = build_attributes(uri, uri.username(), None);
        for alias in [Service::SESSION_COLLECTION, Service::DEFAULT_COLLECTION] {
            if let Some(found) = search_collection(&service, alias, &filter).await {
                return Some(found);
            }
        }
        None
    }

    pub async fn store(&self, uri: &RemoteUri, creds: &Credentials, scope: AuthScope) {
        if creds.anonymous || scope == AuthScope::Forget {
            return;
        }
        let key = CredentialKey::from_uri(uri, &creds.username);
        let label = format!(
            "Spiral {} ({})",
            uri.scheme().protocol_tag(),
            uri.display_label()
        );
        let attrs = build_attributes(uri, Some(&creds.username), Some(&creds.domain));
        let (target, superseded, allow_fallback) = match scope {
            AuthScope::Session => (
                Service::SESSION_COLLECTION,
                Service::DEFAULT_COLLECTION,
                true,
            ),
            AuthScope::Remember => (
                Service::DEFAULT_COLLECTION,
                Service::SESSION_COLLECTION,
                false,
            ),
            AuthScope::Forget => return,
        };
        match store_in_collection(target, &label, &attrs, &creds.password).await {
            Ok(()) => {
                self.lock_fallback().remove(&key);
                delete_in_alias(superseded, uri, Some(&creds.username)).await;
            }
            Err(err) if allow_fallback => {
                debug!(%err, "session keyring unavailable; keeping credentials in memory");
                self.lock_fallback().insert(key, creds.clone());
            }
            Err(err) => {
                warn!(%err, "failed to save credentials in default keyring collection");
            }
        }
    }

    pub async fn reconcile_after_success(
        &self,
        uri: &RemoteUri,
        initial_user: Option<&str>,
        saw_prompt: bool,
        prompted: Option<&PromptedCredentials>,
    ) {
        if !saw_prompt {
            return;
        }
        let Some(entered) = prompted else {
            return;
        };
        if let Some(previous_user) = initial_user
            && (entered.credentials.anonymous
                || entered.scope == AuthScope::Forget
                || entered.credentials.username != previous_user)
        {
            self.forget_matching(uri, Some(previous_user)).await;
        }
        if !entered.credentials.anonymous && entered.scope != AuthScope::Forget {
            self.store(uri, &entered.credentials, entered.scope).await;
        }
    }

    pub async fn forget(&self, uri: &RemoteUri) {
        self.forget_matching(uri, uri.username()).await;
    }

    async fn forget_matching(&self, uri: &RemoteUri, user: Option<&str>) {
        self.lock_fallback()
            .retain(|key, _| !key.matches(uri, user));
        let Ok(service) = Service::new().await else {
            return;
        };
        let filter = build_attributes(uri, user, None);
        for alias in [Service::SESSION_COLLECTION, Service::DEFAULT_COLLECTION] {
            delete_from_collection(&service, alias, &filter).await;
        }
    }

    fn lookup_fallback(&self, uri: &RemoteUri) -> Option<SavedLookup> {
        let guard = self.lock_fallback();
        let mut matches = guard
            .iter()
            .filter(|(key, _)| key.matches(uri, uri.username()));
        let (key, creds) = matches.next()?;
        if uri.username().is_none() && matches.next().is_some() {
            return None;
        }
        Some(SavedLookup {
            credentials: creds.clone(),
            username: key.user.clone(),
        })
    }

    fn lock_fallback(&self) -> std::sync::MutexGuard<'_, HashMap<CredentialKey, Credentials>> {
        self.session_fallback
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn port_attribute(uri: &RemoteUri) -> String {
    uri.effective_port()
        .map_or_else(String::new, |port| port.to_string())
}

fn share_attribute(uri: &RemoteUri) -> String {
    let trimmed = uri.path().trim_matches('/');
    if uri.scheme() == Scheme::Smb {
        trimmed.split('/').next().unwrap_or_default().to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn build_attributes(
    uri: &RemoteUri,
    user: Option<&str>,
    domain: Option<&str>,
) -> HashMap<&'static str, String> {
    let mut attrs = HashMap::with_capacity(7);
    attrs.insert("xdg:schema", CREDENTIALS_SCHEMA.to_owned());
    attrs.insert("protocol", uri.scheme().as_str().to_owned());
    attrs.insert("host", uri.host().to_owned());
    attrs.insert("port", port_attribute(uri));
    attrs.insert("share", share_attribute(uri));
    if let Some(username) = user {
        attrs.insert("user", username.to_owned());
    }
    if let Some(workgroup) = domain.filter(|value| !value.is_empty()) {
        attrs.insert("domain", workgroup.to_owned());
    }
    attrs
}

async fn open_collection_for_write(
    service: &Service,
    alias: &str,
) -> Result<Collection, Box<oo7::dbus::Error>> {
    let collection = if alias == Service::SESSION_COLLECTION {
        service.session_collection().await.map_err(Box::new)?
    } else {
        service.default_collection().await.map_err(Box::new)?
    };
    if collection.is_locked().await.map_err(Box::new)? {
        collection.unlock(None).await.map_err(Box::new)?;
    }
    Ok(collection)
}

async fn store_in_collection(
    alias: &str,
    label: &str,
    attrs: &HashMap<&'static str, String>,
    password: &str,
) -> Result<(), Box<oo7::dbus::Error>> {
    let service = Service::new().await.map_err(Box::new)?;
    let collection = open_collection_for_write(&service, alias).await?;
    collection
        .create_item(label, attrs, Secret::text(password), true, None)
        .await
        .map_err(Box::new)?;
    Ok(())
}

async fn search_collection(
    service: &Service,
    alias: &str,
    filter: &HashMap<&'static str, String>,
) -> Option<SavedLookup> {
    let collection = service.with_alias(alias).await.ok()??;
    if collection.is_locked().await.ok()? {
        return None;
    }
    let items = collection.search_items(filter).await.ok()?;
    if items.is_empty() || (!filter.contains_key("user") && items.len() > 1) {
        return None;
    }
    decode_item(&items[0]).await
}

async fn decode_item(item: &Item) -> Option<SavedLookup> {
    if item.is_locked().await.ok()? {
        item.unlock(None).await.ok()?;
    }
    let attrs = item.attributes().await.ok()?;
    let secret = item.secret().await.ok()?;
    let password = extract_secret_utf8(&secret)?;
    let username = attrs.get("user").cloned().unwrap_or_default();
    let domain = attrs.get("domain").cloned().unwrap_or_default();
    Some(SavedLookup {
        credentials: Credentials {
            username: username.clone(),
            domain,
            password: (*password).clone(),
            anonymous: false,
        },
        username,
    })
}

fn extract_secret_utf8(secret: &Secret) -> Option<Zeroizing<String>> {
    match secret {
        Secret::Text(text) => Some(Zeroizing::new(text.clone())),
        Secret::Blob(bytes) => std::str::from_utf8(bytes)
            .ok()
            .map(|text| Zeroizing::new(text.to_owned())),
    }
}

async fn delete_in_alias(alias: &str, uri: &RemoteUri, user: Option<&str>) {
    let Ok(service) = Service::new().await else {
        return;
    };
    let filter = build_attributes(uri, user, None);
    delete_from_collection(&service, alias, &filter).await;
}

async fn delete_from_collection(
    service: &Service,
    alias: &str,
    filter: &HashMap<&'static str, String>,
) {
    let Ok(Some(collection)) = service.with_alias(alias).await else {
        return;
    };
    if collection.is_locked().await.unwrap_or(true) {
        return;
    }
    let Ok(items) = collection.search_items(filter).await else {
        return;
    };
    for item in items {
        if let Err(err) = item.delete(None).await {
            debug!(%err, alias, "failed to delete secret item");
        }
    }
}
