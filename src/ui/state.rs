//! UI state types and messages for the Spiral file manager windows.

mod dialogs;
mod message;
mod pane;

use std::path::PathBuf;
#[cfg(test)]
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use meridian_toolkit::surface::Output;
use meridian_toolkit::{Band, Drag, DragPhase, Modifiers};

#[cfg(test)]
use crate::entry::FileEntry;
use crate::location::Location;
use crate::metadata::Facts;

#[cfg(test)]
use pane::{MAX_LEFT_SEARCH_CACHES, MAX_LEFT_SEARCH_ENTRIES};

pub use dialogs::{
    Choosing, ContextMenu, DeviceBusyAction, DiskPage, DropChoice, Dropped, NamedPlace, Pasting,
    Reply, SidebarMenuTarget, StripMenuTarget, ToastAction, ToastNotice, WindowDialog,
};
pub use message::Message;
pub(crate) use pane::PathLookup;
pub use pane::{Left, LeftSearch, PaneState, StripColumn};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowId(pub u64);

static NEXT_TAB_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct TabState {
    pub id: u64,
    pub active_pane: usize,
    pub panes: Vec<PaneState>,
    pub split_ratio: f32,
    pub split_width: f32,
    pub split_drag_from: Option<f32>,
    pub narrow_restore_pane: Option<usize>,
}

impl TabState {
    pub fn new(location: Location) -> Self {
        Self {
            id: NEXT_TAB_ID.fetch_add(1, Ordering::Relaxed),
            active_pane: 0,
            panes: vec![PaneState::new(location)],
            split_ratio: 0.5,
            split_width: 0.0,
            split_drag_from: None,
            narrow_restore_pane: None,
        }
    }

    pub fn pane(&self) -> &PaneState {
        &self.panes[self.active_pane.min(self.panes.len().saturating_sub(1))]
    }

    pub fn pane_mut(&mut self) -> &mut PaneState {
        let idx = self.active_pane.min(self.panes.len().saturating_sub(1));
        &mut self.panes[idx]
    }

    pub fn title(&self) -> String {
        self.pane().location.display_name()
    }

    pub fn prepare_scroll_restore(&mut self) {
        for pane in &mut self.panes {
            pane.scroll.prepare_restore(pane.stepped);
        }
    }
}

/// A sidebar section whose rows can be reordered by drag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarSection {
    Bookmarks,
    Tags,
}

/// Live drag state while a sidebar bookmark or tag row is being reordered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarDrag {
    pub win: WindowId,
    pub section: SidebarSection,
    /// Stable key of the dragged row: bookmark URI or tag name.
    pub item: String,
    /// Current preview index within the section's visible movable rows.
    pub at: usize,
}

/// A tab dragged, from where its drag began to where it is now.
#[derive(Debug, Clone, Copy)]
pub struct TabDrag {
    pub from: (WindowId, usize),
    /// The tab its window showed as its drag began.
    pub shown: usize,
    pub at: (WindowId, usize),
    /// The window the drag opened for it, once it left every other.
    pub detached: Option<WindowId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BandPick {
    pub cells: Vec<usize>,
    pub keys: Modifiers,
    pub ended: bool,
}

impl From<Band> for BandPick {
    fn from(band: Band) -> Self {
        Self {
            cells: band.cells,
            keys: band.keys,
            ended: band.ended,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DragStep {
    pub phase: DragPhase,
    pub dx: f32,
    pub dy: f32,
    pub x: f32,
    pub y: f32,
    pub keys: Modifiers,
}

impl From<Drag> for DragStep {
    fn from(drag: Drag) -> Self {
        Self {
            phase: drag.phase,
            dx: drag.dx,
            dy: drag.dy,
            x: drag.x,
            y: drag.y,
            keys: drag.keys,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopOutput {
    pub name: String,
    pub description: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl From<Output> for DesktopOutput {
    fn from(output: Output) -> Self {
        Self {
            name: output.name,
            description: output.description,
            x: output.x,
            y: output.y,
            width: output.width,
            height: output.height,
        }
    }
}

pub struct WindowState {
    pub id: WindowId,
    pub kind: WindowKind,
    pub details_visible: bool,
    pub window_size: Option<(f32, f32)>,
    pub narrow: bool,
    pub tabs: Vec<TabState>,
    pub active_tab: usize,
    pub closed_tabs: Vec<Location>,
    pub sidebar_show_hidden: bool,
    pub context_menu: Option<ContextMenu>,
    pub dialog: Option<WindowDialog>,
    pub details_path: Option<PathBuf>,
    pub details_facts: Option<Arc<Facts>>,
    pub toast: Option<ToastNotice>,
    /// The toolbar left out the edit button beside the path for want of
    /// room, and the window menu holds it.
    pub edit_left_out: bool,
    pub maximized: bool,
    pub last_size: Option<(u32, u32)>,
    pub action_pill_clearance: f32,
}

#[cfg(test)]
impl WindowState {
    pub(crate) fn test_window(tab: TabState, size: (f32, f32)) -> Self {
        Self {
            id: WindowId(1),
            kind: WindowKind::Window,
            details_visible: false,
            window_size: Some(size),
            narrow: false,
            tabs: vec![tab],
            active_tab: 0,
            closed_tabs: Vec::new(),
            sidebar_show_hidden: false,
            context_menu: None,
            dialog: None,
            details_path: None,
            details_facts: None,
            toast: None,
            edit_left_out: false,
            maximized: false,
            last_size: None,
            action_pill_clearance: meridian_toolkit::Page::action_pill_clearance_for(0.0),
        }
    }
}

impl WindowState {
    pub fn tab(&self) -> &TabState {
        &self.tabs[self.active_tab.min(self.tabs.len().saturating_sub(1))]
    }

    pub fn tab_mut(&mut self) -> &mut TabState {
        let idx = self.active_tab.min(self.tabs.len().saturating_sub(1));
        &mut self.tabs[idx]
    }

    pub fn pane(&self) -> &PaneState {
        self.tab().pane()
    }

    pub fn pane_mut(&mut self) -> &mut PaneState {
        self.tab_mut().pane_mut()
    }
}

/// A window of the file manager, or the desktop's icons on a layer under
/// every window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowKind {
    Window,
    Desktop,
}

#[cfg(test)]
mod tests;
