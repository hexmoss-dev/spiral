//! Zero-idle `inotify` monitor for `~/Applications` with 300 ms debounce.
//! Watches `~/Applications` directly when present, or `~` for `Applications` creation
//! when absent, and re-syncs managed desktop entries off the main thread.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};

use super::integrate::{AppImagePaths, SyncReport, sync_all};
use super::{APPLICATIONS_DIR_NAME, is_ignored_filename};

pub(crate) const DEBOUNCE: Duration = Duration::from_millis(300);

const APPS_DIR_FLAGS: WatchFlags = WatchFlags::CLOSE_WRITE
    .union(WatchFlags::MOVED_TO)
    .union(WatchFlags::MOVED_FROM)
    .union(WatchFlags::DELETE)
    .union(WatchFlags::ATTRIB)
    .union(WatchFlags::DELETE_SELF)
    .union(WatchFlags::MOVE_SELF);

const HOME_DIR_FLAGS: WatchFlags = WatchFlags::CREATE
    .union(WatchFlags::MOVED_TO)
    .union(WatchFlags::DELETE_SELF)
    .union(WatchFlags::MOVE_SELF);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WatchTarget {
    ApplicationsDir,
    HomeDir,
    Detached,
}

/// Low-level `inotify` state tracking either `~/Applications` or `~`.
pub(crate) struct AppImageWatchState {
    fd: OwnedFd,
    applications_dir: PathBuf,
    home_dir: PathBuf,
    wd: Option<i32>,
    target: WatchTarget,
}

impl AppImageWatchState {
    pub(crate) fn new(applications_dir: PathBuf) -> io::Result<Self> {
        let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?;
        let home_dir = applications_dir
            .parent()
            .map_or_else(meridian_dirs::home, PathBuf::from);
        let mut state = Self {
            fd,
            applications_dir,
            home_dir,
            wd: None,
            target: WatchTarget::Detached,
        };
        state.rearm();
        Ok(state)
    }

    #[cfg(test)]
    pub(crate) fn target(&self) -> WatchTarget {
        self.target
    }

    pub(crate) fn clone_fd(&self) -> io::Result<OwnedFd> {
        self.fd.as_fd().try_clone_to_owned()
    }

    fn clear_watch(&mut self) {
        if let Some(wd) = self.wd.take() {
            let _ = inotify::remove_watch(&self.fd, wd);
        }
        self.target = WatchTarget::Detached;
    }

    /// Arm the watch on `~/Applications` if it exists as a directory, else on `~`.
    pub(crate) fn rearm(&mut self) {
        self.clear_watch();
        if self.applications_dir.is_dir()
            && let Ok(wd) = inotify::add_watch(&self.fd, &self.applications_dir, APPS_DIR_FLAGS)
        {
            self.wd = Some(wd);
            self.target = WatchTarget::ApplicationsDir;
            return;
        }
        if let Ok(wd) = inotify::add_watch(&self.fd, &self.home_dir, HOME_DIR_FLAGS) {
            self.wd = Some(wd);
            self.target = WatchTarget::HomeDir;
        }
    }

    /// Drain pending `inotify` events, updating watch placement if `~/Applications`
    /// appeared or disappeared, and return whether a sync should be scheduled.
    pub(crate) fn poll_needs_sync(&mut self) -> bool {
        let mut buffer = [MaybeUninit::<u8>::uninit(); 4096];
        let mut reader = inotify::Reader::new(&self.fd, &mut buffer);
        let mut needs_sync = false;
        let mut should_rearm = false;
        let apps_name = self
            .applications_dir
            .file_name()
            .unwrap_or_else(|| OsStr::new(APPLICATIONS_DIR_NAME));

        loop {
            let event = match reader.next() {
                Ok(event) => event,
                Err(rustix::io::Errno::INTR) => continue,
                Err(_) => break,
            };
            let flags = event.events();
            if flags.contains(ReadFlags::QUEUE_OVERFLOW) {
                needs_sync = true;
                should_rearm = true;
                continue;
            }
            if self.wd != Some(event.wd()) {
                continue;
            }
            if flags.intersects(ReadFlags::DELETE_SELF | ReadFlags::MOVE_SELF | ReadFlags::IGNORED)
            {
                needs_sync = true;
                should_rearm = true;
                continue;
            }
            match self.target {
                WatchTarget::ApplicationsDir => {
                    let relevant = match event.file_name() {
                        Some(name) => {
                            let name = OsStr::from_bytes(name.to_bytes());
                            name.to_str().is_none_or(|text| !is_ignored_filename(text))
                        }
                        None => true,
                    };
                    if relevant {
                        needs_sync = true;
                    }
                }
                WatchTarget::HomeDir => {
                    if let Some(name) = event.file_name()
                        && OsStr::from_bytes(name.to_bytes()) == apps_name
                    {
                        needs_sync = true;
                        should_rearm = true;
                    }
                }
                WatchTarget::Detached => {
                    should_rearm = true;
                }
            }
        }

        if should_rearm {
            self.rearm();
        }
        needs_sync
    }
}

/// Live `~/Applications` monitor driven by `meridian_loop`. Dropping it stops watching.
#[expect(
    dead_code,
    reason = "RAII handles held for Drop to keep the inotify source and debounce task alive"
)]
pub(crate) struct AppImageMonitor {
    source: meridian_loop::Source,
    task: meridian_loop::Task,
}

impl AppImageMonitor {
    pub(crate) fn start(
        paths: AppImagePaths,
        on_synced: impl Fn(SyncReport) + 'static,
    ) -> io::Result<Self> {
        let state = Rc::new(RefCell::new(AppImageWatchState::new(
            paths.applications_dir.clone(),
        )?));
        let fd = state.borrow().clone_fd()?;
        let (tx, rx) = async_channel::bounded::<()>(1);
        let state_for_cb = Rc::clone(&state);
        let source = meridian_loop::readable(fd, move || {
            if state_for_cb.borrow_mut().poll_needs_sync() {
                let _ = tx.try_send(());
            }
            true
        })?;

        let task = meridian_loop::Task::start(async move {
            run_sync_once(&paths, &on_synced).await;
            while rx.recv().await.is_ok() {
                debounce_events(&rx).await;
                run_sync_once(&paths, &on_synced).await;
            }
        });

        Ok(Self { source, task })
    }
}

async fn debounce_events(rx: &async_channel::Receiver<()>) {
    loop {
        let next = rx.recv();
        let timer = meridian_loop::sleep(DEBOUNCE);
        match futures_util::future::select(std::pin::pin!(next), std::pin::pin!(timer)).await {
            futures_util::future::Either::Left((Ok(()), _)) => {}
            futures_util::future::Either::Left((Err(_), _))
            | futures_util::future::Either::Right(_) => break,
        }
    }
}

async fn run_sync_once(paths: &AppImagePaths, on_synced: &impl Fn(SyncReport)) {
    let sync_paths = paths.clone();
    match blocking::unblock(move || sync_all(&sync_paths)).await {
        Ok(report) => {
            tracing::debug!(
                "AppImage sync: {} integrated, {} removed, {} unchanged",
                report.integrated,
                report.removed,
                report.unchanged
            );
            on_synced(report);
        }
        Err(err) => tracing::warn!("AppImage sync failed: {err}"),
    }
}
