//! `AppImage` install, run-once, uninstall, settings, updater, and live monitor lifecycle
//! for [`SpiralApp`].

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use meridian_toolkit::notifications::Notification;

use super::SpiralApp;
use crate::appimage::config::{load_app_config, save_app_config};
use crate::appimage::elf;
use crate::appimage::integrate::display_name_for_installed;
use crate::appimage::scheduler::AppImageScheduler;
use crate::appimage::update::{apply_update, check_for_update};
use crate::appimage::watch::AppImageMonitor;
use crate::appimage::{
    AppImageActionError, AppImageConfig, AppImagePaths, UpdateCheckOutcome, UpdateError,
    appimage_id,
};
use crate::config::APP_ID;
use crate::tr;
use crate::ui::dialogs::appimage_settings::{
    AppImageSettingsState, AppImageUpdateStatus, update_error_message,
};
use crate::ui::state::{Message, ToastAction, WindowDialog, WindowId};

impl SpiralApp {
    /// Start or stop the live `~/Applications` `inotify` monitor and 24-hour auto-update
    /// scheduler in `spiral-desktop` according to the opt-in `AppImage Management` preference.
    pub(super) fn sync_appimage_monitor(&mut self) {
        if self.desktop.is_none() || !crate::prefs::manage_appimages() {
            self.background_watches.appimage_monitor = None;
            self.background_watches.appimage_scheduler = None;
            return;
        }
        let paths = AppImagePaths::current();
        if self.background_watches.appimage_monitor.is_none() {
            match AppImageMonitor::start(paths.clone(), |_| {}) {
                Ok(monitor) => {
                    self.background_watches.appimage_monitor = Some(monitor);
                }
                Err(err) => {
                    tracing::warn!("could not start AppImage folder monitor: {err}");
                }
            }
        }
        if self.background_watches.appimage_scheduler.is_none() {
            let sender = self.sender.clone();
            let scheduler = AppImageScheduler::start(paths, move |name, version| {
                sender.send(Message::AppImageAutoUpdated(name, version));
            });
            self.background_watches.appimage_scheduler = Some(scheduler);
        }
    }

    /// Trigger an idempotent off-thread sync of `~/Applications` when `AppImage Management`
    /// is enabled.
    pub(super) fn sync_appimages_async() {
        if !crate::prefs::manage_appimages() {
            return;
        }
        let paths = AppImagePaths::current();
        meridian_loop::Task::start(async move {
            if let Err(err) = blocking::unblock(move || crate::appimage::sync_all(&paths)).await {
                tracing::warn!("AppImage sync failed: {err}");
            }
        })
        .detach();
    }

    pub(super) fn on_pref_manage_appimages(&mut self) {
        crate::prefs::change_general(|g| g.manage_appimages = !g.manage_appimages);
        self.sync_appimage_monitor();
        if crate::prefs::manage_appimages() {
            self.refresh_user_dirs_async();
            if self.desktop.is_none() {
                Self::sync_appimages_async();
            }
        }
    }

    /// Launch an executable `AppImage` installed in `~/Applications` using its configured
    /// launch arguments and environment variables from `appimages.toml`.
    pub(super) fn run_installed_appimage(&self, wid: WindowId, path: PathBuf) {
        let paths = AppImagePaths::current();
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let result = blocking::unblock(move || run_installed_with_config(&path, &paths))
                .await
                .map_err(AppImageActionError::from);
            if result.is_err() {
                sender.send(Message::AppImageRunOnceDone(wid, result));
            }
        })
        .detach();
    }

    pub(super) fn route_appimage_actions(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::InstallAppImage(wid, path, run_after) => {
                self.on_install_appimage(wid, path, run_after);
            }
            Message::AppImageInstalled {
                win,
                source_dir,
                apps_dir,
                result,
                run_after,
            } => self.on_appimage_installed(win, source_dir, apps_dir, result, run_after),
            Message::RunAppImageOnce(wid, path) => self.on_run_appimage_once(wid, path),
            Message::AppImageRunOnceDone(wid, result) => {
                if let Err(err) = result {
                    self.toast(wid, err.to_string(), None);
                }
            }
            Message::AskUninstallAppImage(wid, path, name) => {
                self.on_ask_uninstall_appimage(wid, path, name);
            }
            Message::ConfirmUninstallAppImage(wid) => self.on_confirm_uninstall_appimage(wid),
            Message::AppImageUninstalled {
                win,
                apps_dir,
                name,
                result,
            } => self.on_appimage_uninstalled(win, apps_dir, &name, result),
            Message::AppImageAutoUpdated(name, version) => {
                self.on_appimage_auto_updated(&name, &version);
            }
            other => return self.route_appimage_settings_actions(other),
        }
        None
    }

    fn route_appimage_settings_actions(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::OpenAppImageSettings(wid, path) => self.on_open_appimage_settings(wid, path),
            Message::AppImageSettingsLoaded {
                win,
                path,
                file_name,
                display_name,
                config,
                embedded_url,
            } => self.on_appimage_settings_loaded(
                win,
                path,
                file_name,
                display_name,
                config,
                embedded_url,
            ),
            Message::AppImageSettingsUpdateUrl(wid, url) => {
                self.edit_appimage_settings(wid, |s| {
                    s.config.update_url = url;
                    s.reset_update_status();
                });
            }
            Message::AppImageSettingsAssetPattern(wid, pattern) => {
                self.edit_appimage_settings(wid, |s| {
                    s.config.asset_pattern = pattern;
                    s.reset_update_status();
                });
            }
            Message::AppImageSettingsToggleAutoUpdate(wid) => {
                self.edit_appimage_settings(wid, |s| {
                    s.config.auto_update = !s.config.auto_update;
                });
            }
            Message::AppImageSettingsLaunchArgs(wid, args) => {
                self.edit_appimage_settings(wid, |s| s.config.launch_args = args);
            }
            Message::AppImageSettingsEnvVars(wid, env_vars) => {
                self.edit_appimage_settings(wid, |s| s.config.env_vars = env_vars);
            }
            Message::CheckAppImageUpdate(wid) => self.on_check_appimage_update(wid),
            Message::AppImageUpdateChecked {
                win,
                generation,
                result,
            } => self.on_appimage_update_checked(win, generation, result),
            Message::ApplyAppImageUpdate(wid) => self.on_apply_appimage_update(wid),
            Message::AppImageUpdateApplied {
                win,
                generation,
                apps_dir,
                version,
                result,
            } => self.on_appimage_update_applied(win, generation, apps_dir, version, result),
            Message::SaveAppImageSettings(wid) => self.on_save_appimage_settings(wid),
            Message::AppImageSettingsSaved(wid, result) => {
                if let Err(err) = result {
                    self.toast(wid, err.to_string(), None);
                }
            }
            other => return Some(other),
        }
        None
    }

    fn edit_appimage_settings(
        &mut self,
        wid: WindowId,
        edit: impl FnOnce(&mut AppImageSettingsState),
    ) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::AppImageSettings(state)) = &mut w.dialog
        {
            edit(state);
        }
    }

    fn on_install_appimage(&mut self, wid: WindowId, path: PathBuf, run_after: bool) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            w.dialog = None;
        }
        let paths = AppImagePaths::current();
        let apps_dir = paths.applications_dir.clone();
        let source_dir = path.parent().map(Path::to_path_buf);
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let result =
                blocking::unblock(move || crate::appimage::install_appimage(&path, &paths))
                    .await
                    .map_err(AppImageActionError::from);
            sender.send(Message::AppImageInstalled {
                win: wid,
                source_dir,
                apps_dir,
                result,
                run_after,
            });
        })
        .detach();
    }

    fn on_appimage_installed(
        &mut self,
        wid: WindowId,
        source_dir: Option<PathBuf>,
        apps_dir: PathBuf,
        result: Result<PathBuf, AppImageActionError>,
        run_after: bool,
    ) {
        let dest = match result {
            Ok(dest) => dest,
            Err(err) => {
                self.toast(wid, err.to_string(), None);
                return;
            }
        };
        let mut reload_dirs = vec![apps_dir.clone()];
        if let Some(src_dir) = source_dir
            && src_dir != apps_dir
        {
            reload_dirs.push(src_dir);
        }
        self.refresh_user_dirs_async();
        self.reload_panes_in(&reload_dirs);

        let name = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let viewing_apps = self
            .win(wid)
            .is_some_and(|w| w.pane().location.as_path() == Some(apps_dir.as_path()));
        let action = (!viewing_apps).then(|| ToastAction::Show(apps_dir, vec![dest.clone()]));
        self.toast(wid, tr!("installed-appimage-name", name = &name), action);

        if run_after {
            self.run_installed_appimage(wid, dest);
        }
    }

    fn on_run_appimage_once(&mut self, wid: WindowId, path: PathBuf) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            w.dialog = None;
        }
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let result = blocking::unblock(move || run_once_in_place(&path))
                .await
                .map_err(AppImageActionError::from);
            sender.send(Message::AppImageRunOnceDone(wid, result));
        })
        .detach();
    }

    fn on_ask_uninstall_appimage(&mut self, wid: WindowId, path: PathBuf, name: String) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            w.dialog = Some(WindowDialog::ConfirmUninstallAppImage { path, name });
        }
    }

    fn on_confirm_uninstall_appimage(&mut self, wid: WindowId) {
        let target = self.win_mut(wid).and_then(|w| {
            if let Some(WindowDialog::ConfirmUninstallAppImage { path, name }) = w.dialog.take() {
                Some((path, name))
            } else {
                None
            }
        });
        let Some((path, name)) = target else {
            return;
        };
        let paths = AppImagePaths::current();
        let apps_dir = paths.applications_dir.clone();
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let result =
                blocking::unblock(move || crate::appimage::uninstall_appimage(&path, &paths))
                    .await
                    .map_err(AppImageActionError::from);
            sender.send(Message::AppImageUninstalled {
                win: wid,
                apps_dir,
                name,
                result,
            });
        })
        .detach();
    }

    fn on_appimage_uninstalled(
        &mut self,
        wid: WindowId,
        apps_dir: PathBuf,
        name: &str,
        result: Result<PathBuf, AppImageActionError>,
    ) {
        match result {
            Ok(_) => {
                self.reload_panes_in(&[apps_dir]);
                self.refresh_trash_async();
                self.toast(wid, tr!("uninstalled-appimage-name", name = name), None);
            }
            Err(err) => {
                self.toast(wid, err.to_string(), None);
            }
        }
    }

    fn on_open_appimage_settings(&mut self, wid: WindowId, path: PathBuf) {
        self.close_menu(wid);
        let Some(file_name) = path
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .map(str::to_owned)
        else {
            return;
        };
        let paths = AppImagePaths::current();
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let loaded = blocking::unblock(move || {
                let mut config = load_app_config(&paths, &file_name);
                let embedded = elf::read_upd_info(&path);
                if let Some(info) = &embedded {
                    if config.update_url.trim().is_empty() {
                        config.update_url.clone_from(&info.update_url);
                    }
                    if config.asset_pattern.trim().is_empty()
                        && let Some(pat) = &info.asset_pattern
                    {
                        config.asset_pattern.clone_from(pat);
                    }
                }
                let display_name = display_name_for_installed(&paths, &file_name);
                (
                    path,
                    file_name,
                    display_name,
                    config,
                    embedded.map(|i| i.update_url),
                )
            })
            .await;
            let (path, file_name, display_name, config, embedded_url) = loaded;
            sender.send(Message::AppImageSettingsLoaded {
                win: wid,
                path,
                file_name,
                display_name,
                config,
                embedded_url,
            });
        })
        .detach();
    }

    fn on_appimage_settings_loaded(
        &mut self,
        wid: WindowId,
        path: PathBuf,
        file_name: String,
        display_name: String,
        config: AppImageConfig,
        embedded_url: Option<String>,
    ) {
        if let Some(w) = self.win_mut(wid) {
            w.dialog = Some(WindowDialog::AppImageSettings(Box::new(
                AppImageSettingsState::new(path, file_name, display_name, config, embedded_url),
            )));
        }
    }

    fn on_check_appimage_update(&mut self, wid: WindowId) {
        let Some((generation, config)) = self.win_mut(wid).and_then(|w| {
            let Some(WindowDialog::AppImageSettings(state)) = &mut w.dialog else {
                return None;
            };
            if state.config.validate().is_err() || state.config.update_url.trim().is_empty() {
                return None;
            }
            state.generation = state.generation.wrapping_add(1);
            state.status = AppImageUpdateStatus::Checking;
            Some((state.generation, state.config.clone()))
        }) else {
            return;
        };
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let result = blocking::unblock(move || check_for_update(&config)).await;
            sender.send(Message::AppImageUpdateChecked {
                win: wid,
                generation,
                result,
            });
        })
        .detach();
    }

    fn on_appimage_update_checked(
        &mut self,
        wid: WindowId,
        generation: u64,
        result: Result<UpdateCheckOutcome, UpdateError>,
    ) {
        self.edit_appimage_settings(wid, |state| {
            if state.generation != generation {
                return;
            }
            state.status = match result {
                Ok(UpdateCheckOutcome::UpToDate { current_version }) => {
                    AppImageUpdateStatus::UpToDate(current_version)
                }
                Ok(UpdateCheckOutcome::Available(avail)) => {
                    AppImageUpdateStatus::Available(Box::new(avail))
                }
                Err(err) => AppImageUpdateStatus::Error(update_error_message(&err)),
            };
        });
    }

    fn on_apply_appimage_update(&mut self, wid: WindowId) {
        let Some((generation, path, avail, config)) = self.win_mut(wid).and_then(|w| {
            let Some(WindowDialog::AppImageSettings(state)) = &mut w.dialog else {
                return None;
            };
            if state.config.validate().is_err() {
                return None;
            }
            let AppImageUpdateStatus::Available(avail) = &state.status else {
                return None;
            };
            let avail = (**avail).clone();
            state.generation = state.generation.wrapping_add(1);
            state.status = AppImageUpdateStatus::Updating;
            Some((
                state.generation,
                state.path.clone(),
                avail,
                state.config.clone(),
            ))
        }) else {
            return;
        };
        let paths = AppImagePaths::current();
        let apps_dir = paths.applications_dir.clone();
        let version = avail.version.clone();
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let result =
                blocking::unblock(move || apply_update(&path, &avail, Some(&config), &paths)).await;
            sender.send(Message::AppImageUpdateApplied {
                win: wid,
                generation,
                apps_dir,
                version,
                result,
            });
        })
        .detach();
    }

    fn on_appimage_update_applied(
        &mut self,
        wid: WindowId,
        generation: u64,
        apps_dir: PathBuf,
        version: String,
        result: Result<crate::appimage::UpdateApplyOutcome, UpdateError>,
    ) {
        match result {
            Ok(crate::appimage::UpdateApplyOutcome::Updated) => {
                self.reload_panes_in(&[apps_dir]);
                self.refresh_trash_async();
                self.edit_appimage_settings(wid, |state| {
                    if state.generation == generation {
                        if !version.is_empty() {
                            state.config.current_version.clone_from(&version);
                        }
                        state.status = AppImageUpdateStatus::Updated(version);
                    }
                });
            }
            Ok(crate::appimage::UpdateApplyOutcome::Unchanged) => {
                self.edit_appimage_settings(wid, |state| {
                    if state.generation == generation {
                        state.status =
                            AppImageUpdateStatus::UpToDate(state.config.current_version.clone());
                    }
                });
            }
            Err(err) => {
                let mut shown_in_dialog = false;
                let msg = update_error_message(&err);
                self.edit_appimage_settings(wid, |state| {
                    if state.generation == generation {
                        state.status = AppImageUpdateStatus::Error(msg.clone());
                        shown_in_dialog = true;
                    }
                });
                if !shown_in_dialog {
                    self.toast(wid, msg, None);
                }
            }
        }
    }

    fn on_save_appimage_settings(&mut self, wid: WindowId) {
        let target = self.win_mut(wid).and_then(|w| {
            let Some(WindowDialog::AppImageSettings(state)) = &w.dialog else {
                return None;
            };
            let busy = matches!(
                state.status,
                AppImageUpdateStatus::Checking | AppImageUpdateStatus::Updating
            );
            if busy || state.config.validate().is_err() {
                return None;
            }
            let file_name = state.file_name.clone();
            let config = state.config.clone();
            w.dialog = None;
            Some((file_name, config))
        });
        let Some((file_name, config)) = target else {
            return;
        };
        let paths = AppImagePaths::current();
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let result = blocking::unblock(move || save_app_config(&paths, &file_name, config))
                .await
                .map_err(AppImageActionError::from);
            sender.send(Message::AppImageSettingsSaved(wid, result));
        })
        .detach();
    }

    fn on_appimage_auto_updated(&mut self, name: &str, version: &str) {
        let apps_dir = crate::appimage::applications_dir();
        self.reload_panes_in(&[apps_dir]);
        self.refresh_trash_async();
        let notice_id = format!(
            "appimage-updated-{}",
            appimage_id(std::ffi::OsStr::new(name))
        );
        let notice = Notification::new(
            notice_id,
            tr!("appimage-updated-notification-title", name = name),
        )
        .body(tr!("appimage-updated-notification-body", version = version))
        .icon(APP_ID);
        self.send_background_notification(notice);
    }
}

fn run_once_in_place(path: &Path) -> Result<(), crate::launch::LaunchError> {
    if !crate::disks::is_local_path(path) {
        return Err(crate::launch::LaunchError::RemoteProgram);
    }
    let meta = std::fs::metadata(path)?;
    if (meta.permissions().mode() & 0o111) == 0 {
        crate::launch::mark_executable(path)?;
    }
    crate::launch::run_program(path)
}

fn run_installed_with_config(
    path: &Path,
    paths: &AppImagePaths,
) -> Result<(), crate::launch::LaunchError> {
    if !crate::disks::is_local_path(path) {
        return Err(crate::launch::LaunchError::RemoteProgram);
    }
    let launch = path
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .map(|name| load_app_config(paths, name))
        .and_then(|cfg| cfg.launch_exec().ok())
        .unwrap_or_default();
    let dir = path.parent().unwrap_or_else(|| Path::new("/"));
    let mut cmd = Command::new(path);
    cmd.current_dir(dir)
        .args(&launch.args)
        .envs(launch.env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.spawn()?;
    Ok(())
}
