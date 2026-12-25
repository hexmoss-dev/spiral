//! Device mounting, busy tracking, pending transfers, and desktop drives for [`SpiralApp`].

use super::PendingDeviceAction;
use super::SLOW_DEVICE_OP;
use super::SpiralApp;
use super::desktop;
use super::state;
use crate::disks;
use crate::disks::DiskDevice;
use crate::location::Location;
use crate::tr;
use crate::ui::state::Message;
use crate::ui::state::WindowDialog;
use crate::ui::state::WindowId;
use std::path::PathBuf;
use std::rc::Rc;

impl SpiralApp {
    /// Rebuilds desktop special icons from the live `devices` and `trash_full`
    /// state and refreshes caption metadata off-thread when captions are shown.
    pub(super) fn sync_desktop_specials(&mut self) {
        self.sync_desktop_specials_with(true);
    }

    fn sync_desktop_specials_with(&mut self, refresh_facts: bool) {
        let Some(desktop) = &mut self.desktop else {
            return;
        };
        let specials = crate::desktop::specials::from_devices(
            &self.devices,
            self.trash_full,
            &self.busy_devices,
        );
        desktop
            .chosen
            .retain(|id| specials.iter().any(|item| &item.id == id));
        desktop.specials.clone_from(&specials);
        if !refresh_facts {
            return;
        }
        if !crate::prefs::desktop().show_captions {
            desktop.facts.clear();
            return;
        }
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let facts = blocking::unblock(move || desktop::place_facts(&specials)).await;
            sender.send(Message::DesktopPlaceFacts(facts));
        })
        .detach();
    }

    pub(super) fn set_device_busy(&mut self, key: String, op: disks::DeviceOp) {
        if self.busy_devices.get(&key) == Some(&op) {
            return;
        }
        Rc::make_mut(&mut self.busy_devices).insert(key, op);
        self.sync_desktop_specials_with(false);
    }

    pub(super) fn clear_device_busy(&mut self, keys: &[String]) {
        if keys.is_empty() {
            return;
        }
        let mut changed = false;
        let busy = Rc::make_mut(&mut self.busy_devices);
        for key in keys {
            if busy.remove(key).is_some() {
                changed = true;
            }
        }
        if changed {
            self.sync_desktop_specials_with(false);
        }
    }

    fn prune_busy_devices(&mut self, devs: &[DiskDevice]) -> bool {
        if self.busy_devices.is_empty() {
            return false;
        }
        let still_present = |key: &str| {
            devs.iter()
                .any(|dev| dev.busy_key() == key || dev.encrypted_path.as_deref() == Some(key))
        };
        self.pending_device_actions
            .retain(|key, _| still_present(key));
        self.device_mount_targets
            .retain(|key, _| still_present(key));
        self.device_op_tokens.retain(|key, _| still_present(key));
        self.device_slow_timers.retain(|key, _| still_present(key));
        self.device_slow_notified
            .retain(|key, _| still_present(key));
        if self.busy_devices.keys().all(|key| still_present(key)) {
            return false;
        }
        Rc::make_mut(&mut self.busy_devices).retain(|key, _| still_present(key));
        true
    }

    pub(super) fn on_devices_refreshed(&mut self, generation: u64, devs: Vec<DiskDevice>) -> bool {
        if generation != self.devices_generation {
            return false;
        }
        let devices_changed = *self.devices != devs;
        let busy_changed = self.prune_busy_devices(&devs);
        if devices_changed {
            self.devices = Rc::new(devs);
        }
        if devices_changed || busy_changed {
            self.sync_desktop_specials_with(devices_changed);
        }
        if devices_changed {
            self.refresh_trash_async();
        }
        devices_changed || busy_changed
    }

    pub(super) fn on_trash_full_refreshed(&mut self, full: bool) -> bool {
        if self.trash_full == full {
            return false;
        }
        self.trash_full = full;
        self.sync_desktop_specials();
        true
    }

    pub(super) fn refresh_devices_async(&mut self) {
        self.devices_generation = self.devices_generation.wrapping_add(1);
        if self.display.is_none() {
            return;
        }
        let generation = self.devices_generation;
        let read_remote_space = self.has_computer_page_open();
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let devs = disks::list_devices_async(read_remote_space).await;
            sender.send(Message::DevicesRefreshed(generation, devs));
        })
        .detach();
    }

    pub(super) fn on_activate_device(&mut self, wid: WindowId, dev: Box<DiskDevice>) {
        let dev = *dev;
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        if dev.busy_op(&self.busy_devices).is_some() {
            return;
        }
        if let Some(mp) = dev.mount_point {
            let pi = self.win(wid).map_or(0, |w| w.tab().active_pane);
            self.navigate_pane(wid, pi, Location::Path(mp));
        } else if dev.is_encrypted {
            if let Some(obj) = dev.object_path
                && let Some(w) = self.win_mut(wid)
            {
                let (ti, pi) = (w.active_tab, w.tab().active_pane);
                w.dialog = Some(WindowDialog::UnlockDevice {
                    object_path: obj.clone(),
                    name: dev.name,
                    passphrase: meridian_toolkit::Secret::default(),
                });
                self.device_mount_targets.insert(obj, (wid, ti, pi));
            }
        } else if let Some(obj) = dev.object_path {
            if let Some(w) = self.win(wid) {
                self.device_mount_targets
                    .insert(obj.clone(), (wid, w.active_tab, w.tab().active_pane));
            }
            self.set_device_busy(obj.clone(), disks::DeviceOp::Mounting);
            let sender = self.sender.clone();
            meridian_loop::Task::start(async move {
                let res = disks::mount_device(&obj).await;
                sender.send(Message::DeviceMounted(wid, obj, res));
            })
            .detach();
        } else if let Some(remote_uri) = dev.remote_uri
            && let Some(target) = Location::from_uri(&remote_uri)
        {
            let pi = self.win(wid).map_or(0, |w| w.tab().active_pane);
            self.navigate_pane(wid, pi, target);
        }
    }

    fn dismiss_device_dialog(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            if matches!(
                w.dialog,
                Some(WindowDialog::DeviceBusy { .. } | WindowDialog::DeviceTransfers { .. })
            ) {
                w.dialog = None;
            }
        }
    }

    fn check_active_transfers_for_device(
        &mut self,
        wid: WindowId,
        dev: &DiskDevice,
        action: state::DeviceBusyAction,
    ) -> bool {
        let active = self.jobs.active_jobs_on(&dev.mount_points());
        if active.is_empty() {
            return false;
        }
        let jobs = active
            .into_iter()
            .map(|snap| {
                (
                    snap.id,
                    snap.description,
                    snap.status == crate::ops::JobStatus::Paused,
                )
            })
            .collect();
        if let Some(w) = self.win_mut(wid) {
            w.dialog = Some(WindowDialog::DeviceTransfers {
                device: Box::new(dev.clone()),
                action,
                jobs,
            });
        }
        true
    }

    pub(super) fn begin_device_slow_timer(&mut self, wid: WindowId, busy_key: &str, name: String) {
        self.next_device_op_token = self.next_device_op_token.wrapping_add(1);
        let token = self.next_device_op_token;
        self.device_op_tokens.insert(busy_key.to_owned(), token);
        self.device_slow_notified.remove(busy_key);
        let timer = self.sender.after(
            SLOW_DEVICE_OP,
            Message::DeviceOpSlow(wid, busy_key.to_owned(), token, name),
        );
        self.device_slow_timers.insert(busy_key.to_owned(), timer);
    }

    pub(super) fn finish_device_op_tracking(&mut self, busy_key: &str) -> Option<String> {
        self.device_op_tokens.remove(busy_key);
        self.device_slow_timers.remove(busy_key);
        self.device_slow_notified.remove(busy_key)
    }

    pub(super) fn on_device_op_slow(
        &mut self,
        wid: WindowId,
        busy_key: String,
        token: u64,
        name: String,
    ) {
        if self.device_op_tokens.get(&busy_key) != Some(&token) {
            return;
        }
        self.device_slow_timers.remove(&busy_key);
        let notice = tr!("drive-writing-data", name = name.as_str());
        self.device_slow_notified.insert(busy_key, name);
        self.toast(wid, notice, None);
    }

    fn run_device_action(
        &mut self,
        wid: WindowId,
        dev: DiskDevice,
        action: state::DeviceBusyAction,
        force: bool,
    ) {
        match action {
            state::DeviceBusyAction::Eject => self.eject_device(wid, dev, force),
            state::DeviceBusyAction::Lock => self.lock_device(wid, dev, force),
        }
    }

    pub(super) fn queue_device_action(
        &mut self,
        wid: WindowId,
        dev: DiskDevice,
        action: state::DeviceBusyAction,
    ) {
        self.dismiss_device_dialog(wid);
        let mounts = dev.mount_points();
        if self.jobs.active_jobs_on(&mounts).is_empty() {
            self.run_device_action(wid, dev, action, false);
            return;
        }
        let busy_key = dev.busy_key().to_owned();
        let name = dev.name.clone();
        self.pending_device_actions.insert(
            busy_key.clone(),
            PendingDeviceAction {
                win_id: wid,
                device: dev,
                action,
                cancel_requested: false,
            },
        );
        self.set_device_busy(busy_key, disks::DeviceOp::WaitingForTransfers);
        let notice = match action {
            state::DeviceBusyAction::Eject => tr!("drive-eject-queued", name = name.as_str()),
            state::DeviceBusyAction::Lock => tr!("drive-lock-queued", name = name.as_str()),
        };
        self.toast(wid, notice, None);
    }

    pub(super) fn cancel_transfers_and_device_action(
        &mut self,
        wid: WindowId,
        dev: DiskDevice,
        action: state::DeviceBusyAction,
    ) {
        self.dismiss_device_dialog(wid);
        let active = self.jobs.active_jobs_on(&dev.mount_points());
        if active.is_empty() {
            self.run_device_action(wid, dev, action, false);
            return;
        }
        for job in active {
            self.jobs.cancel(job.id);
        }
        let busy_key = dev.busy_key().to_owned();
        let op = match action {
            state::DeviceBusyAction::Eject => disks::DeviceOp::Ejecting,
            state::DeviceBusyAction::Lock => disks::DeviceOp::Locking,
        };
        self.pending_device_actions.insert(
            busy_key.clone(),
            PendingDeviceAction {
                win_id: wid,
                device: dev,
                action,
                cancel_requested: true,
            },
        );
        self.set_device_busy(busy_key, op);
    }

    pub(super) fn advance_pending_device_actions(
        &mut self,
        ended: &crate::ops::Ended,
    ) -> Vec<WindowId> {
        if self.pending_device_actions.is_empty() {
            return Vec::new();
        }
        let mut notified = Vec::new();
        let keys: Vec<String> = self.pending_device_actions.keys().cloned().collect();
        for key in keys {
            if let Some(wid) = self.advance_one_pending_device_action(&key, ended) {
                notified.push(wid);
            }
        }
        notified
    }

    fn advance_one_pending_device_action(
        &mut self,
        key: &str,
        ended: &crate::ops::Ended,
    ) -> Option<WindowId> {
        let pending = self.pending_device_actions.get(key)?;
        let mounts = pending.device.mount_points();
        if !ended.kind.touches_any_mount(&mounts) {
            return None;
        }
        let aborted = !pending.cancel_requested && ended.status != crate::ops::JobStatus::Done;
        if aborted {
            let pending = self.pending_device_actions.remove(key)?;
            return Some(self.abort_pending_device_action(key, &pending, ended.failure.as_deref()));
        }
        if !self.jobs.active_jobs_on(&mounts).is_empty() {
            return None;
        }
        let pending = self.pending_device_actions.remove(key)?;
        self.clear_device_busy(&[key.to_owned()]);
        let live = self
            .devices
            .iter()
            .find(|d| d.busy_key() == key)
            .cloned()
            .unwrap_or(pending.device);
        let wid = self.preferred_window_for(pending.win_id);
        self.run_device_action(wid, live, pending.action, false);
        None
    }

    fn abort_pending_device_action(
        &mut self,
        key: &str,
        pending: &PendingDeviceAction,
        failure: Option<&str>,
    ) -> WindowId {
        self.clear_device_busy(&[key.to_owned()]);
        let wid = self.preferred_window_for(pending.win_id);
        let base = match pending.action {
            state::DeviceBusyAction::Eject => tr!(
                "drive-eject-queue-aborted",
                name = pending.device.name.as_str()
            ),
            state::DeviceBusyAction::Lock => tr!(
                "drive-lock-queue-aborted",
                name = pending.device.name.as_str()
            ),
        };
        let msg = match failure {
            Some(err) => format!("{base}: {err}"),
            None => base,
        };
        self.toast(wid, msg, None);
        wid
    }

    fn preferred_window_for(&self, preferred: WindowId) -> WindowId {
        if self.win(preferred).is_some() {
            preferred
        } else {
            self.preferred_window().unwrap_or(preferred)
        }
    }

    pub(super) fn eject_device(&mut self, wid: WindowId, dev: DiskDevice, force: bool) {
        self.dismiss_device_dialog(wid);
        if dev.busy_op(&self.busy_devices).is_some() {
            return;
        }
        if self.check_active_transfers_for_device(wid, &dev, state::DeviceBusyAction::Eject) {
            return;
        }
        let busy_key = dev.busy_key().to_owned();
        self.set_device_busy(busy_key.clone(), disks::DeviceOp::Ejecting);
        self.begin_device_slow_timer(wid, &busy_key, dev.name.clone());
        if self.display.is_none() {
            return;
        }
        let force_target = (!force)
            .then(|| {
                dev.vfs_mount_id
                    .as_ref()
                    .map(|id| (id.clone(), dev.name.clone()))
            })
            .flatten();
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let res = disks::unmount_device(&dev, force).await;
            let retry_dev = (!force).then(|| Box::new(dev));
            sender.send(Message::DeviceUnmounted(
                wid,
                Some(busy_key),
                force_target,
                retry_dev,
                res,
            ));
        })
        .detach();
    }

    pub(super) fn lock_device(&mut self, wid: WindowId, dev: DiskDevice, force: bool) {
        self.dismiss_device_dialog(wid);
        if dev.busy_op(&self.busy_devices).is_some() {
            return;
        }
        if self.check_active_transfers_for_device(wid, &dev, state::DeviceBusyAction::Lock) {
            return;
        }
        let busy_key = dev.busy_key().to_owned();
        self.set_device_busy(busy_key.clone(), disks::DeviceOp::Locking);
        self.begin_device_slow_timer(wid, &busy_key, dev.name.clone());
        if self.display.is_none() {
            return;
        }
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let res = disks::lock_device(&dev, force).await;
            sender.send(Message::DeviceLocked(wid, Box::new(dev), force, res));
        })
        .detach();
    }

    pub(super) fn on_device_mounted(
        &mut self,
        wid: WindowId,
        busy_key: String,
        res: Result<PathBuf, disks::MountError>,
    ) {
        let target = self.device_mount_targets.remove(&busy_key);
        self.clear_device_busy(&[busy_key]);
        self.refresh_devices_async();
        match res {
            Ok(mp) => {
                if self.desktop.is_some() {
                    desktop::open_in_files(&Location::Path(mp));
                } else if let Some((target_wid, ti, pi)) = target
                    && target_wid == wid
                    && let Some(w) = self.win(wid)
                    && ti < w.tabs.len()
                    && pi < w.tabs[ti].panes.len()
                {
                    if ti == w.active_tab {
                        self.navigate_pane(wid, pi, Location::Path(mp));
                    } else {
                        if let Some(w) = self.win_mut(wid) {
                            w.tabs[ti].panes[pi].push_location(Location::Path(mp));
                        }
                        self.load_pane(wid, ti, pi);
                    }
                } else {
                    let pi = self.win(wid).map_or(0, |w| w.tab().active_pane);
                    self.navigate_pane(wid, pi, Location::Path(mp));
                }
            }
            Err(e) => self.toast(wid, e.to_string(), None),
        }
    }

    pub(super) fn mount_desktop_device(&mut self, wid: WindowId, dev: DiskDevice, open: bool) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        if dev.busy_op(&self.busy_devices).is_some() {
            return;
        }
        let Some(obj) = dev.object_path else {
            return;
        };
        self.set_device_busy(obj.clone(), disks::DeviceOp::Mounting);
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let res = disks::mount_device(&obj).await;
            sender.send(Message::DesktopDeviceMounted(wid, obj, open, res));
        })
        .detach();
    }

    pub(super) fn on_desktop_device_mounted(
        &mut self,
        wid: WindowId,
        object_path: String,
        open: bool,
        res: Result<PathBuf, disks::MountError>,
    ) {
        self.clear_device_busy(&[object_path]);
        self.refresh_devices_async();
        match res {
            Ok(mp) if open => desktop::open_in_files(&Location::Path(mp)),
            Ok(_) => {}
            Err(e) => self.toast(wid, e.to_string(), None),
        }
    }

    pub(super) fn activate_desktop_special(&mut self, wid: WindowId, id: &str) {
        let Some(special) = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.specials.iter().find(|item| item.id == id))
            .cloned()
        else {
            return;
        };
        if let Some(device) = special
            .device_id
            .as_ref()
            .and_then(|dev_id| self.devices.iter().find(|dev| &dev.id == dev_id))
            .cloned()
        {
            if device.busy_op(&self.busy_devices).is_some() {
                return;
            }
            if let Some(mp) = device.mount_point {
                desktop::open_in_files(&Location::Path(mp));
            } else if device.is_encrypted {
                self.on_activate_device(wid, Box::new(device));
            } else if device.object_path.is_some() {
                self.mount_desktop_device(wid, device, true);
            } else if let Some(uri) = device.remote_uri
                && let Some(target) = Location::from_uri(&uri)
            {
                desktop::open_in_files(&target);
            }
            return;
        }
        if let Some(location) = special.location {
            desktop::open_in_files(&location);
        }
    }

    pub(super) fn route_devices_and_prefs_dialog(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::HideSidebarPlace(wid, key, hide) => {
                self.on_hide_sidebar_place(wid, &key, hide);
            }
            Message::ToggleSidebarShowHidden(wid) => self.on_toggle_sidebar_show_hidden(wid),
            Message::HideComputerPlace(wid, key, hide) => {
                self.on_hide_computer_place(wid, &key, hide);
            }
            Message::ToggleComputerShowHidden(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.pane_mut().computer_show_hidden = !w.pane().computer_show_hidden;
                }
            }
            Message::ActivateDevice(wid, dev) => self.on_activate_device(wid, dev),
            Message::EjectDevice(wid, dev) => self.eject_device(wid, *dev, false),
            Message::ForceEjectDevice(wid, dev) => self.eject_device(wid, *dev, true),
            Message::LockDevice(wid, dev) => self.lock_device(wid, *dev, false),
            Message::ForceLockDevice(wid, dev) => self.lock_device(wid, *dev, true),
            Message::QueueDeviceAction(wid, dev, action) => {
                self.queue_device_action(wid, *dev, action);
            }
            Message::CancelTransfersAndDeviceAction(wid, dev, action) => {
                self.cancel_transfers_and_device_action(wid, *dev, action);
            }
            Message::DeviceOpSlow(wid, busy_key, token, name) => {
                self.on_device_op_slow(wid, busy_key, token, name);
            }
            Message::DeviceMounted(wid, busy_key, res) => {
                self.on_device_mounted(wid, busy_key, res);
            }
            Message::DesktopDeviceMounted(wid, object_path, open, res) => {
                self.on_desktop_device_mounted(wid, object_path, open, res);
            }
            Message::DeviceLocked(wid, device, forced, res) => {
                self.on_device_locked(wid, device, forced, res);
            }
            Message::DeviceUnmounted(wid, busy_key, force_target, device, res) => {
                self.on_device_unmounted_with_force(wid, busy_key, force_target, device, res);
            }
            Message::ForceDisconnect(wid, mount_id, _name) => {
                self.on_force_disconnect(wid, mount_id);
            }
            Message::ForgetServer(wid, uri) => self.on_forget_server(wid, &uri),
            Message::OpenConnectServer(wid) => self.on_open_connect_server(wid),
            Message::ConnectServerAction(wid, action) => self.on_connect_server_action(wid, action),
            Message::VfsPromptRequested(wid, request, reply) => {
                self.on_vfs_prompt_requested(wid, *request, &reply);
            }
            Message::VfsPromptAction(wid, action) => self.on_vfs_prompt_action(wid, action),
            Message::VfsMounted {
                win,
                tab,
                pane,
                generation,
                target,
                from_connect,
                outcome,
            } => self.on_vfs_mounted(win, tab, pane, generation, &target, from_connect, outcome),
            Message::VfsDiscoveredRefreshed(entries) => self.on_vfs_discovered_refreshed(entries),
            Message::VfsEventReceived(event) => self.on_vfs_event(event),
            Message::OpenPreferences(wid) => self.handle(Message::OpenPreferencesAt(wid, 0)),
            Message::OpenPreferencesAt(wid, page) => self.on_open_preferences_at(wid, page),
            Message::SetPreferencesPage(wid, page) => self.on_set_preferences_page(wid, page),
            Message::SetPreferencesSearch(wid, query) => {
                self.on_set_preferences_search(wid, query);
            }
            other => return Some(other),
        }
        None
    }
}
