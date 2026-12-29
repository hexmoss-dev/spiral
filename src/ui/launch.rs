//! Launch argument parsing, target opening, and transfer event forwarding for [`SpiralApp`].

use std::fs;
use std::path::PathBuf;

use meridian_toolkit::{OpenTarget, Sender};

use crate::dbus::connect;
use crate::dbus::transfers;
use crate::location::Location;
use crate::ui::SpiralApp;
use crate::ui::state::{Message, WindowId};

/// How CLI arguments or forwarded targets open in the file manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LaunchMode {
    Tabs,
    Windows,
    Select,
    Skip,
}

impl SpiralApp {
    pub(super) fn on_open_arguments(&mut self, args: &[String]) {
        let parsed = parse_launch_args(args);
        if parsed.quit {
            self.pending_launch = parsed.has_positional.then_some(LaunchMode::Skip);
            self.on_quit();
            return;
        }
        if parsed.has_positional {
            self.pending_launch = Some(parsed.mode);
            return;
        }
        self.pending_launch = None;
        self.open_window(Self::default_start_location());
    }

    pub(super) fn on_open_targets(&mut self, targets: Vec<OpenTarget>) {
        let mode = self.pending_launch.take().unwrap_or(LaunchMode::Tabs);
        if mode == LaunchMode::Skip {
            return;
        }
        let locs: Vec<Location> = targets.into_iter().filter_map(location_of_target).collect();
        if locs.is_empty() {
            if self.windows.is_empty() {
                self.open_window(Self::default_start_location());
            }
            return;
        }
        match mode {
            LaunchMode::Select => self.open_locations_selected(locs),
            LaunchMode::Windows => {
                for loc in locs {
                    self.open_location_in_window(loc);
                }
            }
            LaunchMode::Tabs => self.open_locations_in_tabs(locs),
            LaunchMode::Skip => {}
        }
    }

    fn open_location_in_window(&mut self, loc: Location) -> WindowId {
        self.open_window(loc)
    }

    fn open_locations_in_tabs(&mut self, locs: Vec<Location>) {
        let mut iter = locs.into_iter();
        let Some(first) = iter.next() else {
            return;
        };
        let wid = self.open_location_in_window(first);
        for loc in iter {
            self.on_new_tab(wid, Some(loc));
        }
    }

    fn open_locations_selected(&mut self, locs: Vec<Location>) {
        let mut paths = Vec::new();
        let mut other = Vec::new();
        for loc in locs {
            match loc {
                Location::Path(p) => paths.push(p),
                loc => other.push(loc),
            }
        }
        self.open_selected_paths_by_parent(paths);
        for loc in other {
            self.open_window(loc);
        }
    }

    pub(super) fn open_selected_paths_by_parent(&mut self, paths: Vec<PathBuf>) {
        let mut groups: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
        for path in paths {
            let Some(parent) = path.parent() else {
                self.open_window(Location::Path(path));
                continue;
            };
            if let Some((_, items)) = groups.iter_mut().find(|(dir, _)| dir == parent) {
                items.push(path);
            } else {
                groups.push((parent.to_path_buf(), vec![path]));
            }
        }
        for (parent, items) in groups {
            self.open_window_with_select(Location::Path(parent), items);
        }
    }
}

struct ParsedLaunchArgs {
    quit: bool,
    mode: LaunchMode,
    has_positional: bool,
}

pub(super) fn spawn_transfers_rx_task(
    rx: async_channel::Receiver<transfers::TransferEvent>,
    sender: Sender<Message>,
) -> meridian_loop::Task {
    meridian_loop::Task::start(async move {
        while let Ok(event) = rx.recv().await {
            sender.send(Message::TransferEvent(event));
        }
        sender.send(Message::TransferEvent(transfers::TransferEvent::Shown(
            false,
        )));
    })
}

pub(super) fn spawn_connect_rx_task(
    rx: async_channel::Receiver<connect::ConnectEvent>,
    sender: Sender<Message>,
) -> meridian_loop::Task {
    meridian_loop::Task::start(async move {
        while let Ok(connect::ConnectEvent::DevicesUpdated(devices)) = rx.recv().await {
            sender.send(Message::ConnectDevicesChanged(devices));
        }
        sender.send(Message::ConnectDevicesChanged(Vec::new()));
    })
}

fn parse_launch_args(args: &[String]) -> ParsedLaunchArgs {
    let mut quit = false;
    let mut mode = LaunchMode::Tabs;
    let mut has_positional = false;
    let mut literal = false;
    for arg in args {
        if !literal {
            if arg == "--" {
                literal = true;
                continue;
            }
            match arg.as_str() {
                "-q" | "--quit" => {
                    quit = true;
                    continue;
                }
                "-s" | "--select" => {
                    mode = LaunchMode::Select;
                    continue;
                }
                "-w" | "--new-window" => {
                    if mode != LaunchMode::Select {
                        mode = LaunchMode::Windows;
                    }
                    continue;
                }
                other if other.starts_with('-') => continue,
                _ => {}
            }
        }
        if !arg.is_empty() {
            has_positional = true;
        }
    }
    ParsedLaunchArgs {
        quit,
        mode,
        has_positional,
    }
}

fn location_of_target(target: OpenTarget) -> Option<Location> {
    match target {
        OpenTarget::Path(path) => Some(Location::Path(path)),
        OpenTarget::Uri(uri) => Location::from_uri(&uri),
    }
}

/// Splits a non-directory file or broken-symlink location into its parent
/// folder and target path so opening it in a tab or window reveals the item.
pub(super) fn split_file_target(loc: Location) -> (Location, Option<PathBuf>) {
    if let Location::Path(ref path) = loc
        && fs::symlink_metadata(path).is_ok()
        && !path.is_dir()
        && let Some(parent) = path.parent()
    {
        return (Location::Path(parent.to_path_buf()), Some(path.clone()));
    }
    (loc, None)
}
