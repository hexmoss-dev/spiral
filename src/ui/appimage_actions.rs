//! `AppImage` install, run-once, uninstall, on-demand sync, and live monitor lifecycle for [`SpiralApp`].

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::SpiralApp;
use crate::appimage::watch::AppImageMonitor;
use crate::appimage::{AppImageActionError, AppImagePaths};
use crate::tr;
use crate::ui::state::{Message, ToastAction, WindowDialog, WindowId};

impl SpiralApp {
    /// Start or stop the live `~/Applications` `inotify` monitor in `spiral-desktop`
    /// according to the opt-in `AppImage Management` preference.
    pub(super) fn sync_appimage_monitor(&mut self) {
        if self.desktop.is_none() || !crate::prefs::manage_appimages() {
            self.background_watches.appimage_monitor = None;
            return;
        }
        if self.background_watches.appimage_monitor.is_some() {
            return;
        }
        let paths = AppImagePaths::current();
        match AppImageMonitor::start(paths, |_| {}) {
            Ok(monitor) => {
                self.background_watches.appimage_monitor = Some(monitor);
            }
            Err(err) => {
                tracing::warn!("could not start AppImage folder monitor: {err}");
            }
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
            other => return Some(other),
        }
        None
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

        if run_after && let Err(err) = crate::launch::run_program(&dest) {
            self.toast(wid, err.to_string(), None);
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
                self.toast(wid, tr!("uninstalled-appimage-name", name = name), None);
            }
            Err(err) => {
                self.toast(wid, err.to_string(), None);
            }
        }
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
