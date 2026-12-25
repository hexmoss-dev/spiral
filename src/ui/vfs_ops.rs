//! Remote mount navigation, discovery leasing, Connect to Server, and inline prompt
//! forwarding for [`SpiralApp`].

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use futures_channel::oneshot;
use spiral_vfs_common::{DiscoveredEntry, MountInfo, PromptReply, PromptRequest, RemoteUri};

use crate::location::Location;
use crate::tr;
use crate::ui::SpiralApp;
use crate::ui::state::{Message, ToastAction, WindowDialog, WindowId};
use crate::ui::vfs_dialogs::{
    ConnectAction, ConnectOutcome, ConnectServerState, PromptAction, VfsPromptState,
};
use crate::vfs::{self, DiscoveryLease, PromptHandler, VfsEvent};

impl SpiralApp {
    pub(super) fn wants_discovery(&self) -> bool {
        self.windows.iter().any(|win| {
            matches!(win.dialog, Some(WindowDialog::ConnectServer(_)))
                || win.tabs.iter().any(|tab| {
                    tab.panes
                        .iter()
                        .any(|pane| pane.location == Location::Network)
                })
        })
    }

    pub(super) fn sync_discovery_lease(&mut self) {
        if self.display.is_none() {
            self.discovery_lease = None;
            return;
        }
        match (self.wants_discovery(), self.discovery_lease.is_some()) {
            (true, false) => self.discovery_lease = Some(DiscoveryLease::acquire()),
            (false, true) => self.discovery_lease = None,
            _ => {}
        }
    }

    pub(super) fn vfs_prompt_handler(&self, win_id: WindowId) -> PromptHandler {
        let sender = self.sender.clone();
        Rc::new(move |request: PromptRequest| {
            let (tx, rx) = oneshot::channel();
            sender.send(Message::VfsPromptRequested(
                win_id,
                Box::new(request),
                Arc::new(Mutex::new(Some(tx))),
            ));
            rx
        })
    }

    pub(super) fn refresh_discovered_async(&self) {
        if self.display.is_none() {
            return;
        }
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            if let Ok(entries) = vfs::list_discovered().await {
                sender.send(Message::VfsDiscoveredRefreshed(entries));
            }
        })
        .detach();
    }

    pub(super) fn load_network_pane(&mut self, win_id: WindowId, tab_idx: usize, pane_idx: usize) {
        let entries = vfs::discovered_file_entries(&vfs::cached_discovered());
        if let Some(pane) = self
            .win_mut(win_id)
            .and_then(|win| win.tabs.get_mut(tab_idx))
            .and_then(|tab| tab.panes.get_mut(pane_idx))
        {
            pane.entries = Rc::new(entries);
            pane.loading = false;
            pane.listed = true;
            pane.listed_at = Some(Location::Network);
            pane.error = None;
        }
        self.sync_discovery_lease();
        self.refresh_discovered_async();
    }

    pub(super) fn load_remote_host_pane(
        &mut self,
        win_id: WindowId,
        tab_idx: usize,
        pane_idx: usize,
        generation: u64,
        host_uri: RemoteUri,
    ) {
        let handler = self.vfs_prompt_handler(win_id);
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let (entries, error) = match vfs::list_exports(host_uri.as_str(), handler).await {
                Ok(exports) => (vfs::export_file_entries(&exports), None),
                Err(err) => (Vec::new(), Some(err.to_string())),
            };
            sender.send(Message::FolderLoaded {
                win: win_id,
                tab: tab_idx,
                pane: pane_idx,
                generation,
                entries,
                error,
                finished: true,
            });
        })
        .detach();
    }

    pub(super) fn load_remote_pane(
        &mut self,
        win_id: WindowId,
        tab_idx: usize,
        pane_idx: usize,
        generation: u64,
        remote_uri: RemoteUri,
    ) {
        if let Some((_, mounted_path)) = vfs::cached_mount_for_uri(&remote_uri) {
            self.replace_pane_location(win_id, tab_idx, pane_idx, Location::Path(mounted_path));
            self.load_pane(win_id, tab_idx, pane_idx);
            return;
        }
        self.start_remote_mount(win_id, tab_idx, pane_idx, generation, remote_uri, false);
    }

    fn start_remote_mount(
        &self,
        win_id: WindowId,
        tab_idx: usize,
        pane_idx: usize,
        generation: u64,
        target: RemoteUri,
        from_connect: bool,
    ) {
        let handler = self.vfs_prompt_handler(win_id);
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let outcome = vfs::mount(target.as_str(), handler).await;
            sender.send(Message::VfsMounted {
                win: win_id,
                tab: tab_idx,
                pane: pane_idx,
                generation,
                target,
                from_connect,
                outcome,
            });
        })
        .detach();
    }

    fn replace_pane_location(
        &mut self,
        win_id: WindowId,
        tab_idx: usize,
        pane_idx: usize,
        location: Location,
    ) {
        if let Some(pane) = self
            .win_mut(win_id)
            .and_then(|win| win.tabs.get_mut(tab_idx))
            .and_then(|tab| tab.panes.get_mut(pane_idx))
        {
            let pos = pane.history_pos;
            pane.location = location.clone();
            if let Some(slot) = pane.history.get_mut(pos) {
                *slot = location;
            }
        }
    }

    pub(super) fn cancel_active_vfs_prompt(&mut self, win_id: WindowId) {
        if let Some(win) = self.win_mut(win_id)
            && let Some(WindowDialog::VfsPrompt(prompt)) = &win.dialog
        {
            prompt.cancel();
        }
    }

    pub(super) fn on_open_connect_server(&mut self, win_id: WindowId) {
        self.cancel_active_vfs_prompt(win_id);
        if let Some(win) = self.win_mut(win_id) {
            win.context_menu = None;
            win.dialog = Some(WindowDialog::ConnectServer(ConnectServerState::default()));
        }
    }

    pub(super) fn on_connect_server_action(&mut self, win_id: WindowId, action: ConnectAction) {
        let Some((outcome, tab_idx, pane_idx, generation)) = self.win_mut(win_id).and_then(|win| {
            let (tab_idx, pane_idx, generation) =
                (win.active_tab, win.tab().active_pane, win.pane().load_gen);
            let Some(WindowDialog::ConnectServer(state)) = &mut win.dialog else {
                return None;
            };
            Some((state.apply(action), tab_idx, pane_idx, generation))
        }) else {
            return;
        };
        match outcome {
            ConnectOutcome::Stay => {}
            ConnectOutcome::Cancel => self.on_dismiss_dialog(win_id),
            ConnectOutcome::Forget(uri) => self.on_forget_server(win_id, &uri),
            ConnectOutcome::Navigate(loc) => {
                self.on_dismiss_dialog(win_id);
                self.navigate_pane(win_id, pane_idx, loc);
            }
            ConnectOutcome::Mount(uri) => {
                self.start_remote_mount(win_id, tab_idx, pane_idx, generation, uri, true);
            }
        }
    }

    pub(super) fn on_vfs_prompt_requested(
        &mut self,
        win_id: WindowId,
        request: PromptRequest,
        reply: &Arc<Mutex<Option<oneshot::Sender<PromptReply>>>>,
    ) {
        let Some(sender) = reply.lock().ok().and_then(|mut slot| slot.take()) else {
            return;
        };
        self.cancel_active_vfs_prompt(win_id);
        let Some(win) = self.win_mut(win_id) else {
            let _ = sender.send(PromptReply::Cancel);
            return;
        };
        win.dialog = Some(WindowDialog::VfsPrompt(VfsPromptState::new(
            request, sender,
        )));
    }

    pub(super) fn on_vfs_prompt_action(&mut self, win_id: WindowId, action: PromptAction) {
        let Some(win) = self.win_mut(win_id) else {
            return;
        };
        let finished = match &mut win.dialog {
            Some(WindowDialog::VfsPrompt(state)) => state.apply(action),
            _ => false,
        };
        if finished {
            win.dialog = None;
        }
    }

    #[expect(clippy::too_many_arguments, reason = "matches VfsMounted payload")]
    pub(super) fn on_vfs_mounted(
        &mut self,
        win_id: WindowId,
        tab_idx: usize,
        pane_idx: usize,
        generation: u64,
        target: &RemoteUri,
        from_connect: bool,
        outcome: Result<MountInfo, vfs::VfsError>,
    ) {
        self.refresh_devices_async();
        match outcome {
            Ok(info) => {
                let dest = vfs::mount_for_uri_in(target, std::slice::from_ref(&info))
                    .map_or_else(|| PathBuf::from(&info.mount_path), |(_, path)| path);
                self.finish_vfs_mount_ok(win_id, tab_idx, pane_idx, generation, from_connect, dest);
            }
            Err(err) => {
                self.finish_vfs_mount_err(
                    win_id,
                    tab_idx,
                    pane_idx,
                    generation,
                    from_connect,
                    err.to_string(),
                );
            }
        }
    }

    fn finish_vfs_mount_ok(
        &mut self,
        win_id: WindowId,
        tab_idx: usize,
        pane_idx: usize,
        generation: u64,
        from_connect: bool,
        dest: PathBuf,
    ) {
        if from_connect {
            if self.win(win_id).is_some_and(|w| {
                matches!(
                    w.dialog,
                    Some(WindowDialog::ConnectServer(_) | WindowDialog::VfsPrompt(_))
                )
            }) {
                self.on_dismiss_dialog(win_id);
            }
            self.navigate_pane(win_id, pane_idx, Location::Path(dest));
            return;
        }
        let still_waiting = self
            .win(win_id)
            .and_then(|w| w.tabs.get(tab_idx))
            .and_then(|t| t.panes.get(pane_idx))
            .is_some_and(|p| p.load_gen == generation);
        if still_waiting {
            self.replace_pane_location(win_id, tab_idx, pane_idx, Location::Path(dest));
            self.load_pane(win_id, tab_idx, pane_idx);
        }
    }

    fn finish_vfs_mount_err(
        &mut self,
        win_id: WindowId,
        tab_idx: usize,
        pane_idx: usize,
        generation: u64,
        from_connect: bool,
        err: String,
    ) {
        if from_connect
            && let Some(win) = self.win_mut(win_id)
            && let Some(WindowDialog::ConnectServer(state)) = &mut win.dialog
        {
            state.busy = false;
            state.error = Some(err);
            return;
        }
        if !from_connect
            && let Some(pane) = self
                .win_mut(win_id)
                .and_then(|w| w.tabs.get_mut(tab_idx))
                .and_then(|t| t.panes.get_mut(pane_idx))
            && pane.load_gen == generation
        {
            pane.loading = false;
            pane.error = Some(err.clone());
        }
        self.toast(win_id, err, None);
    }

    pub(super) fn on_vfs_discovered_refreshed(&mut self, entries: Vec<DiscoveredEntry>) {
        let file_entries = Rc::new(vfs::discovered_file_entries(&entries));
        vfs::set_cached_discovered(entries);
        for win in &mut self.windows {
            for tab in &mut win.tabs {
                for pane in &mut tab.panes {
                    if pane.location == Location::Network {
                        pane.entries = Rc::clone(&file_entries);
                        pane.loading = false;
                        pane.listed = true;
                        pane.listed_at = Some(Location::Network);
                        pane.error = None;
                    }
                }
            }
        }
    }

    pub(super) fn on_vfs_event(&mut self, event: VfsEvent) {
        match event {
            VfsEvent::MountsChanged => self.refresh_devices_async(),
            VfsEvent::DaemonRestarted | VfsEvent::DiscoveryChanged => {
                self.refresh_devices_async();
                self.refresh_discovered_async();
            }
            VfsEvent::MountLost { id, reason } => {
                let mut mounts = vfs::cached_mounts();
                let lost_path = mounts
                    .iter()
                    .find(|mount| mount.id == id)
                    .map(|mount| PathBuf::from(&mount.mount_path));
                mounts.retain(|mount| mount.id != id);
                vfs::set_cached_mounts(mounts);
                self.refresh_devices_async();
                if let Some(lost_path) = lost_path {
                    let message = if reason.is_empty() {
                        tr!("device-is-not-mounted")
                    } else {
                        tr!("connection-lost-reason", reason = reason.as_str())
                    };
                    let mut notify = Vec::new();
                    for win in &mut self.windows {
                        for tab in &mut win.tabs {
                            for pane in &mut tab.panes {
                                if pane
                                    .location
                                    .as_path()
                                    .is_some_and(|path| path.starts_with(&lost_path))
                                {
                                    pane.error = Some(message.clone());
                                    Rc::make_mut(&mut pane.entries).clear();
                                    notify.push(win.id);
                                }
                            }
                        }
                    }
                    for wid in notify {
                        self.toast(wid, message.clone(), None);
                    }
                }
            }
        }
    }

    pub(super) fn on_force_disconnect(&mut self, win_id: WindowId, mount_id: String) {
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let res = vfs::unmount(&mount_id, true)
                .await
                .map(|()| crate::disks::UnmountOutcome::Ejected)
                .map_err(|err| crate::disks::UnmountError::Failed(err.to_string()));
            sender.send(Message::DeviceUnmounted(win_id, None, None, None, res));
        })
        .detach();
    }

    pub(super) fn on_forget_server(&mut self, win_id: WindowId, uri: &str) {
        vfs::forget_server_and_credentials(uri);
        if let Some(win) = self.win_mut(win_id) {
            win.context_menu = None;
        }
        self.refresh_devices_async();
    }

    pub(super) fn on_device_unmounted_with_force(
        &mut self,
        win_id: WindowId,
        busy_key: Option<String>,
        force_target: Option<(String, String)>,
        device: Option<Box<crate::disks::DiskDevice>>,
        res: Result<crate::disks::UnmountOutcome, crate::disks::UnmountError>,
    ) {
        let slow_name = busy_key
            .as_deref()
            .and_then(|key| self.finish_device_op_tracking(key));
        if let Some(key) = busy_key {
            self.clear_device_busy(&[key]);
        }
        self.refresh_devices_async();
        self.finish_if_idle();
        match res {
            Ok(crate::disks::UnmountOutcome::Ejected) => {
                let message = match slow_name {
                    Some(name) => tr!("drive-safe-to-remove", name = name.as_str()),
                    None => tr!("drive-ejected"),
                };
                self.toast(win_id, message, None);
            }
            Ok(crate::disks::UnmountOutcome::Unmounted) => {
                let message = match slow_name {
                    Some(name) => tr!("drive-safe-to-remove", name = name.as_str()),
                    None => tr!("drive-unmounted"),
                };
                self.toast(win_id, message, None);
            }
            Ok(crate::disks::UnmountOutcome::UnmountedSiblingsRemain) => {
                self.toast(win_id, tr!("drive-unmounted-siblings-remain"), None);
            }
            Err(crate::disks::UnmountError::Busy { holders }) => {
                if let Some(device) = device
                    && let Some(win) = self.win_mut(win_id)
                {
                    win.dialog = Some(crate::ui::state::WindowDialog::DeviceBusy {
                        device,
                        holders,
                        action: crate::ui::state::DeviceBusyAction::Eject,
                    });
                } else {
                    self.toast(win_id, tr!("drive-busy-generic"), None);
                }
            }
            Err(crate::disks::UnmountError::Failed(err)) => {
                let action = force_target
                    .map(|(mount_id, name)| ToastAction::ForceDisconnect(mount_id, name));
                self.toast(win_id, err, action);
            }
        }
    }

    pub(super) fn on_device_locked(
        &mut self,
        win_id: WindowId,
        device: Box<crate::disks::DiskDevice>,
        forced: bool,
        res: Result<(), crate::disks::UnmountError>,
    ) {
        self.finish_device_op_tracking(device.busy_key());
        self.clear_device_busy(&[device.busy_key().to_owned()]);
        self.refresh_devices_async();
        self.finish_if_idle();
        match res {
            Ok(()) => self.toast(
                win_id,
                tr!("drive-locked", name = device.name.as_str()),
                None,
            ),
            Err(crate::disks::UnmountError::Busy { holders }) => {
                if !forced && let Some(win) = self.win_mut(win_id) {
                    win.dialog = Some(crate::ui::state::WindowDialog::DeviceBusy {
                        device,
                        holders,
                        action: crate::ui::state::DeviceBusyAction::Lock,
                    });
                } else {
                    self.toast(win_id, tr!("drive-busy-generic"), None);
                }
            }
            Err(crate::disks::UnmountError::Failed(err)) => {
                self.toast(win_id, err, None);
            }
        }
    }
}
