//! Background 24-hour unmetered-network auto-update scheduler for `spiral-desktop`.

use std::path::{Component, Path};
use std::time::Duration;

use super::config::{AppImageConfig, load_store, update_store};
use super::forge::HttpPolicy;
use super::integrate::{AppImagePaths, display_name_for_installed};
use super::update::{
    UpdateApplyOutcome, UpdateCheckOutcome, UpdateError, apply_update_with, check_for_update_with,
};

/// Minimum interval between automatic background update checks per `AppImage` (24 hours).
pub(crate) const CHECK_INTERVAL_SECS: i64 = 24 * 60 * 60;
/// Periodic wake cadence so newly opted-in apps are picked up without tight polling.
const WAKE_INTERVAL: Duration = Duration::from_hours(1);
/// Delay after desktop startup before running the first background check.
const STARTUP_DELAY: Duration = Duration::from_secs(60);

const NM_BUS: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_IFACE: &str = "org.freedesktop.NetworkManager";
const NM_STATE_CONNECTED_GLOBAL: u32 = 70;
const NM_METERED_YES: u32 = 1;
const NM_METERED_GUESS_YES: u32 = 3;

const PORTAL_BUS: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_NET_IFACE: &str = "org.freedesktop.portal.NetworkMonitor";

/// Background auto-update task running inside `spiral-desktop`. Dropping it cancels scheduling.
#[expect(
    dead_code,
    reason = "RAII handle held for Drop to keep the background update timer task alive"
)]
pub(crate) struct AppImageScheduler {
    task: meridian_loop::Task,
}

impl AppImageScheduler {
    pub(crate) fn start(
        paths: AppImagePaths,
        on_updated: impl Fn(String, String) + 'static,
    ) -> Self {
        let task = meridian_loop::Task::start(async move {
            meridian_loop::sleep(STARTUP_DELAY).await;
            loop {
                run_due_checks(&paths, &on_updated).await;
                meridian_loop::sleep(WAKE_INTERVAL).await;
            }
        });
        Self { task }
    }
}

/// Returns whether a global, unmetered network connection is active.
/// Checks `NetworkManager` on the system bus first, then `org.freedesktop.portal.NetworkMonitor`
/// on the session bus, failing closed when connectivity or metering cannot be determined.
pub(crate) async fn is_network_unmetered() -> bool {
    if let Some(unmetered) = check_network_manager().await {
        return unmetered;
    }
    if let Some(unmetered) = check_portal_network_monitor().await {
        return unmetered;
    }
    false
}

/// Evaluate `NetworkManager` `(state, metered)` properties into an allow/skip decision.
pub(crate) const fn nm_allows_background_update(state: u32, metered: u32) -> bool {
    state >= NM_STATE_CONNECTED_GLOBAL
        && metered != NM_METERED_YES
        && metered != NM_METERED_GUESS_YES
}

async fn check_network_manager() -> Option<bool> {
    let conn = meridian_loop::bus::system().await.ok()?;
    let proxy = zbus::fdo::PropertiesProxy::builder(&conn)
        .destination(NM_BUS)
        .ok()?
        .path(NM_PATH)
        .ok()?
        .build()
        .await
        .ok()?;
    let iface = zbus::names::InterfaceName::try_from(NM_IFACE).ok()?;
    let state_val = proxy.get(iface.clone(), "State").await.ok()?;
    let metered_val = proxy.get(iface, "Metered").await.ok()?;
    let state: u32 = state_val.try_into().ok()?;
    let metered: u32 = metered_val.try_into().ok()?;
    Some(nm_allows_background_update(state, metered))
}

async fn check_portal_network_monitor() -> Option<bool> {
    let conn = meridian_loop::bus::session().await.ok()?;
    let available: bool = conn
        .call_method(
            Some(PORTAL_BUS),
            PORTAL_PATH,
            Some(PORTAL_NET_IFACE),
            "GetAvailable",
            &(),
        )
        .await
        .ok()?
        .body()
        .deserialize()
        .ok()?;
    if !available {
        return Some(false);
    }
    let metered: bool = conn
        .call_method(
            Some(PORTAL_BUS),
            PORTAL_PATH,
            Some(PORTAL_NET_IFACE),
            "GetMetered",
            &(),
        )
        .await
        .ok()?
        .body()
        .deserialize()
        .ok()?;
    Some(!metered)
}

fn is_safe_appimage_key(name: &str) -> bool {
    if name.contains('\0') || super::is_ignored_filename(name) {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(part)), None) if part == name
    )
}

/// Return the filenames of opted-in installed `AppImage`s whose last check is older than 24 hours.
pub(crate) fn due_auto_updates(
    paths: &AppImagePaths,
    now_secs: i64,
) -> Vec<(String, super::config::AppImageConfig)> {
    let Ok(store) = load_store(&paths.config_path) else {
        return Vec::new();
    };
    store
        .apps
        .into_iter()
        .filter(|(name, cfg)| {
            is_safe_appimage_key(name)
                && cfg.auto_update
                && !cfg.update_url.trim().is_empty()
                && now_secs.saturating_sub(cfg.last_checked) >= CHECK_INTERVAL_SECS
                && std::fs::symlink_metadata(paths.applications_dir.join(name))
                    .is_ok_and(|meta| meta.is_file())
        })
        .collect()
}

pub(crate) fn run_scheduled_check_with(
    paths: &AppImagePaths,
    file_name: &str,
    cfg: &AppImageConfig,
    policy: HttpPolicy,
    api_base_override: Option<&str>,
) -> Result<Option<(String, String)>, UpdateError> {
    let checked_at = jiff::Timestamp::now().as_second();
    match check_for_update_with(cfg, policy, api_base_override)? {
        UpdateCheckOutcome::Available(avail) => {
            let installed_path = paths.applications_dir.join(file_name);
            let version = avail.version.clone();
            match apply_update_with(&installed_path, &avail, None, paths, policy)? {
                UpdateApplyOutcome::Updated => {
                    let label = display_name_for_installed(paths, file_name);
                    Ok(Some((label, version)))
                }
                UpdateApplyOutcome::Unchanged => Ok(None),
            }
        }
        UpdateCheckOutcome::UpToDate { .. } => {
            if let Err(err) = update_store(paths, |store| {
                if let Some(entry) = store.apps.get_mut(file_name) {
                    entry.last_checked = checked_at;
                }
            }) {
                tracing::warn!("could not record AppImage check timestamp: {err}");
            }
            Ok(None)
        }
    }
}

async fn run_due_checks(paths: &AppImagePaths, on_updated: &impl Fn(String, String)) {
    if !crate::prefs::manage_appimages() {
        return;
    }
    let now = jiff::Timestamp::now().as_second();
    let check_paths = paths.clone();
    let due = blocking::unblock(move || due_auto_updates(&check_paths, now)).await;
    if due.is_empty() {
        return;
    }
    if !is_network_unmetered().await {
        tracing::debug!("skipping AppImage auto-update check: network is offline or metered");
        return;
    }
    for (file_name, cfg) in due {
        let run_paths = paths.clone();
        let name_for_worker = file_name.clone();
        let outcome = blocking::unblock(move || {
            run_scheduled_check_with(
                &run_paths,
                &name_for_worker,
                &cfg,
                HttpPolicy::HttpsOnly,
                None,
            )
        })
        .await;
        match outcome {
            Ok(Some((label, version))) => on_updated(label, version),
            Ok(None) => {}
            Err(err) => {
                tracing::debug!("background AppImage update failed for {file_name}: {err}");
            }
        }
    }
}
