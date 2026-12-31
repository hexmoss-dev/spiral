//! Computer overview page, storage summary, and device tiles.

use super::PaneChrome;
use super::drop_highlight;
use super::dropped_files;
use super::in_pane;
use super::pane_focus_key;
use super::protocol_sticker;
use crate::disks::DeviceGroup;
use crate::disks::DeviceOp;
use crate::disks::DiskDevice;
use crate::location::Location;
use crate::tr;
use crate::ui::state::Message;
use crate::ui::state::PaneState;
use crate::ui::state::WindowId;
use meridian_style::DIM;
use meridian_style::DISABLED;
use meridian_toolkit::Align;
use meridian_toolkit::Axis;
use meridian_toolkit::DragData;
use meridian_toolkit::DropAction;
use meridian_toolkit::DropEvent;
use meridian_toolkit::Font;
use meridian_toolkit::Insets;
use meridian_toolkit::Paint;
use meridian_toolkit::View;
use meridian_toolkit::Widget;
use meridian_toolkit::WidgetAccess;
use meridian_toolkit::WidgetInput;
use meridian_toolkit::WidgetLayout;
use meridian_toolkit::WidgetLook;
use meridian_toolkit::button;
use meridian_toolkit::column;
use meridian_toolkit::empty_state;
use meridian_toolkit::first_fitting;
use meridian_toolkit::icon_button;
use meridian_toolkit::label;
use meridian_toolkit::lazy_grid;
use meridian_toolkit::level_bar;
use meridian_toolkit::memo;
use meridian_toolkit::overlay;
use meridian_toolkit::paint;
use meridian_toolkit::row;
use meridian_toolkit::scroll;
use meridian_toolkit::spinner;
use meridian_toolkit::themed_icon;
use std::collections::HashMap;
use std::collections::HashSet;
use std::rc::Rc;

struct ComputerKey {
    win_id: WindowId,
    pane_idx: usize,
    pane_id: u64,
    list_mode: bool,
    show_hidden: bool,
    compact_pane: bool,
    top_clearance: f32,
    bottom_clearance: f32,
    restore_scroll_y: f32,
    restore_gen: u64,
    devices: Rc<Vec<DiskDevice>>,
    busy_devices: Rc<HashMap<String, DeviceOp>>,
    prefs_gen: u64,
    density: meridian_toolkit::Density,
}

impl PartialEq for ComputerKey {
    fn eq(&self, other: &Self) -> bool {
        self.win_id == other.win_id
            && self.pane_idx == other.pane_idx
            && self.pane_id == other.pane_id
            && self.list_mode == other.list_mode
            && self.show_hidden == other.show_hidden
            && self.compact_pane == other.compact_pane
            && self.top_clearance.to_bits() == other.top_clearance.to_bits()
            && self.bottom_clearance.to_bits() == other.bottom_clearance.to_bits()
            && self.restore_scroll_y.to_bits() == other.restore_scroll_y.to_bits()
            && self.restore_gen == other.restore_gen
            && Rc::ptr_eq(&self.devices, &other.devices)
            && Rc::ptr_eq(&self.busy_devices, &other.busy_devices)
            && self.prefs_gen == other.prefs_gen
            && self.density == other.density
    }
}

fn render_computer_pane(key: &ComputerKey) -> View<Message> {
    let (win_id, pane_idx) = (key.win_id, key.pane_idx);
    let actions = ComputerActions {
        activate: Rc::new(move |dev: &DiskDevice| {
            in_pane(
                win_id,
                pane_idx,
                Message::ActivateDevice(win_id, Box::new(dev.clone())),
            )
        }),
        open_new_tab: Some(Rc::new(move |dev: &DiskDevice| {
            dev.mount_point
                .as_ref()
                .map(|mp| Message::NewTab(win_id, Some(Location::Path(mp.clone()))))
        })),
        eject: Some(Rc::new(move |dev: &DiskDevice| {
            Message::EjectDevice(win_id, Box::new(dev.clone()))
        })),
        menu: Some(Rc::new(move |dev: &DiskDevice, hidden, at| {
            in_pane(
                win_id,
                pane_idx,
                Message::OpenComputerTileMenu(win_id, Box::new(dev.clone()), hidden, at),
            )
        })),
        show_hidden: Some((
            key.show_hidden,
            in_pane(win_id, pane_idx, Message::ToggleComputerShowHidden(win_id)),
        )),
        on_drop: Some(Rc::new(move |dev: &DiskDevice, ev: DropEvent| {
            let mp = dev.mount_point.as_ref()?;
            dropped_files(win_id, &Location::Path(mp.clone()), ev)
        })),
        ask_drop: crate::prefs::ask_on_drop(),
        connect_server: Some(in_pane(
            win_id,
            pane_idx,
            Message::OpenConnectServer(win_id),
        )),
        busy_devices: Rc::clone(&key.busy_devices),
    };
    let pane_width = key.compact_pane.then_some(COMPUTER_GRID_MIN_WIDTH - 1.0);
    let chrome = PaneChrome {
        top: key.top_clearance,
        bottom: key.bottom_clearance,
    };
    let content = match computer_page_body(
        key.devices.as_slice(),
        key.list_mode,
        pane_width,
        chrome,
        &actions,
    ) {
        ComputerBody::Scroll(scroller) => {
            let mut scroller =
                scroller.on_scrolled(move |offset| Message::PaneScrolled(win_id, pane_idx, offset));
            if key.restore_gen > 0 && key.restore_scroll_y > 0.0 {
                scroller = scroller.jump_to(key.restore_scroll_y, key.restore_gen);
            }
            scroller
                .expand()
                .key(("computer-scroll", key.pane_id))
                .into()
        }
        ComputerBody::Empty(empty_view) => empty_view,
    };
    content
        .focusable(true)
        .focus_within()
        .key(pane_focus_key(win_id, pane_idx))
}

pub(super) fn pane_computer_view(
    win_id: WindowId,
    pane_idx: usize,
    pane: &PaneState,
    pane_width: Option<f32>,
    devices: &Rc<Vec<DiskDevice>>,
    busy_devices: &Rc<HashMap<String, DeviceOp>>,
    chrome: PaneChrome,
) -> View<Message> {
    let key = ComputerKey {
        win_id,
        pane_idx,
        pane_id: pane.id,
        list_mode: pane.computer_list_mode,
        show_hidden: pane.computer_show_hidden,
        compact_pane: pane_width.is_some_and(|w| w < COMPUTER_GRID_MIN_WIDTH),
        top_clearance: chrome.top,
        bottom_clearance: chrome.bottom,
        restore_scroll_y: pane.scroll.restore_y,
        restore_gen: pane.scroll.restore_gen,
        devices: Rc::clone(devices),
        busy_devices: Rc::clone(busy_devices),
        prefs_gen: crate::prefs::generation(),
        density: meridian_toolkit::density(),
    };
    memo(key, render_computer_pane).expand()
}

/// What a press on a drive tells.
pub(crate) type DevicePress<M> = Rc<dyn Fn(&DiskDevice) -> M>;

/// What a middle-click on a drive tells when it can open in a tab.
pub(crate) type DeviceTab<M> = Rc<dyn Fn(&DiskDevice) -> Option<M>>;

/// What asking for a drive's menu tells, given whether the drive is hidden
/// and where it was asked for.
pub(crate) type DeviceMenu<M> = Rc<dyn Fn(&DiskDevice, bool, (f32, f32)) -> M>;

/// What a drop on a mounted drive tells.
pub(crate) type DeviceDrop<M> = Rc<dyn Fn(&DiskDevice, DropEvent) -> Option<M>>;

/// What the controls of a Computer page tell.
pub(crate) struct ComputerActions<M> {
    pub activate: DevicePress<M>,
    pub open_new_tab: Option<DeviceTab<M>>,
    pub eject: Option<DevicePress<M>>,
    pub menu: Option<DeviceMenu<M>>,
    /// Whether drives hidden from the page show, and what turns that over;
    /// without it they never do.
    pub show_hidden: Option<(bool, M)>,
    pub on_drop: Option<DeviceDrop<M>>,
    pub ask_drop: bool,
    pub connect_server: Option<M>,
    pub busy_devices: Rc<HashMap<String, DeviceOp>>,
}

impl<M> Clone for ComputerActions<M>
where
    M: Clone,
{
    fn clone(&self) -> Self {
        Self {
            activate: Rc::clone(&self.activate),
            open_new_tab: self.open_new_tab.clone(),
            eject: self.eject.clone(),
            menu: self.menu.clone(),
            show_hidden: self.show_hidden.clone(),
            on_drop: self.on_drop.clone(),
            ask_drop: self.ask_drop,
            connect_server: self.connect_server.clone(),
            busy_devices: Rc::clone(&self.busy_devices),
        }
    }
}

fn computer_identity_row<M: 'static>(
    info: &crate::disks::OsSummary,
    min_text_w: f32,
) -> meridian_toolkit::Row<M> {
    row![
        themed_icon([info.logo.clone()], 40.0).align(Align::Center, Align::Center),
        column![
            label(info.hostname.clone())
                .font(Font::TITLE)
                .ellipsize()
                .align(Align::Start, Align::Center),
            label(info.pretty_os.clone())
                .font(Font::SMALL)
                .opacity(DIM)
                .ellipsize()
                .align(Align::Start, Align::Center),
        ]
        .spacing(2.0)
        .min_size(min_text_w, 0.0)
        .expand_width(),
    ]
    .spacing(14.0)
}

fn computer_storage_meter<M: 'static>(used_frac: f32, text: String, wide: bool) -> View<M> {
    let bar = level_bar(used_frac, 1.0)
        .danger_at(0.9)
        .key("computer-storage-bar");
    let (bar, align) = if wide {
        (bar.min_width(140.0).max_width(220.0), Align::End)
    } else {
        (bar, Align::Start)
    };
    column![
        bar,
        label(text)
            .font(Font::SMALL)
            .opacity(DIM)
            .ellipsize()
            .align(align, Align::Center),
    ]
    .spacing(4.0)
    .align(align, Align::Center)
    .into()
}

fn computer_summary_card<M: Clone + 'static>(devices: &[DiskDevice]) -> View<M> {
    let info = crate::disks::os_summary();
    let (total_free, total_size) = total_local_storage(devices);
    let header: View<M> = if total_size > 0 {
        #[expect(clippy::cast_precision_loss, reason = "share of storage")]
        let used_frac = (total_size.saturating_sub(total_free)) as f32 / total_size.max(1) as f32;
        let text = tr!(
            "free-free-of-total",
            free = crate::prefs::size(total_free),
            total = crate::prefs::size(total_size)
        );
        let wide = row![
            computer_identity_row(&info, 120.0).expand_width(),
            computer_storage_meter(used_frac, text.clone(), true),
        ]
        .spacing(14.0)
        .margin(Insets::all(16.0));
        let compact = column![
            computer_identity_row(&info, 0.0),
            computer_storage_meter(used_frac, text, false),
        ]
        .spacing(10.0)
        .margin(Insets::all(16.0));
        first_fitting([View::from(wide), View::from(compact)]).expand_width()
    } else {
        computer_identity_row(&info, 0.0)
            .margin(Insets::all(16.0))
            .into()
    };
    overlay![header]
        .radius(14.0)
        .background(paint::CARD)
        .border(1.0, Paint::Foreground(meridian_style::LINE))
        .key("computer-summary")
        .into()
}

/// Minimum pane width where `lazy_grid` with `DEVICE_TILE` and page margins fits cleanly.
pub(crate) const COMPUTER_GRID_MIN_WIDTH: f32 = DEVICE_TILE.0 + 40.0;

fn computer_group_heading<M: Clone + 'static>(
    heading: String,
    connect_btn: Option<View<M>>,
    compact_pane: bool,
) -> View<M> {
    let title = label(heading)
        .font(Font::HEADING)
        .ellipsize()
        .align(Align::Start, Align::Center);
    let Some(btn) = connect_btn else {
        return title.into();
    };
    if compact_pane {
        column![title, btn.align(Align::Start, Align::Center)]
            .spacing(6.0)
            .into()
    } else {
        row![title.expand_width(), btn].spacing(8.0).into()
    }
}

fn computer_group_body<M: Clone + 'static>(
    tiles: Vec<(DiskDevice, bool, String)>,
    list_mode: bool,
    compact_pane: bool,
    actions: &ComputerActions<M>,
) -> View<M> {
    if list_mode || compact_pane {
        return column(
            tiles
                .iter()
                .map(|(dev, is_h, key)| device_tile(actions, dev, *is_h, list_mode, true, key)),
        )
        .spacing(if list_mode { 6.0 } else { 12.0 })
        .into();
    }
    let count = tiles.len();
    let actions = actions.clone();
    lazy_grid(1, count, DEVICE_TILE, move |at| {
        let (dev, is_h, key) = &tiles[at];
        device_tile(&actions, dev, *is_h, false, false, key)
    })
    .spacing(12.0)
    .fit_columns(1, 4)
    .keep_cell_width()
    .into()
}

fn computer_group_section<M: Clone + 'static>(
    group: &DeviceGroup,
    heading: String,
    devices: &[DiskDevice],
    hidden: &[String],
    list_mode: bool,
    compact_pane: bool,
    actions: &ComputerActions<M>,
) -> Option<View<M>> {
    let show_hidden = actions
        .show_hidden
        .as_ref()
        .is_some_and(|(shown, _)| *shown);
    let is_hidden = |id: &str| hidden.iter().any(|h| h == id);
    let group_devs: Vec<&DiskDevice> = devices
        .iter()
        .filter(|d| d.group == *group && (!is_hidden(&d.id) || show_hidden))
        .collect();
    let connect_btn = (*group == DeviceGroup::Network)
        .then(|| actions.connect_server.clone())
        .flatten()
        .map(|msg| {
            button(tr!("connect-to-server-ellipsis"))
                .flat()
                .on_press(msg)
                .key("computer-connect-to-server")
                .into()
        });
    if group_devs.is_empty() && connect_btn.is_none() {
        return None;
    }
    let heading_view = computer_group_heading(heading, connect_btn, compact_pane);
    if group_devs.is_empty() {
        return Some(column![heading_view].spacing(10.0).into());
    }
    let mut seen_keys = HashMap::new();
    let tiles: Vec<(DiskDevice, bool, String)> = group_devs
        .into_iter()
        .map(|dev| {
            let key = crate::disks::unique_device_key(&dev.id, &mut seen_keys);
            (dev.clone(), is_hidden(&dev.id), key)
        })
        .collect();
    let body = computer_group_body(tiles, list_mode, compact_pane, actions);
    Some(column![heading_view, body].spacing(10.0).into())
}

fn computer_hidden_toggle<M: Clone + 'static>(
    actions: &ComputerActions<M>,
    hidden_count: usize,
) -> Option<View<M>> {
    let (show_hidden, toggle) = actions.show_hidden.clone()?;
    if hidden_count == 0 {
        return None;
    }
    let toggle_lbl = if show_hidden {
        tr!("hide-hidden-drives")
    } else {
        tr!("show-count-hidden-drive", count = hidden_count as u32)
    };
    Some(
        button(toggle_lbl)
            .flat()
            .on_press(toggle)
            .align(Align::Start, Align::Center)
            .into(),
    )
}

enum ComputerBody<M> {
    Scroll(meridian_toolkit::Scroll<M>),
    Empty(View<M>),
}

/// The drives of the computer by kind, as cards or a list.
pub(crate) fn computer_page<M: Clone + 'static>(
    devices: &[DiskDevice],
    list_mode: bool,
    pane_width: Option<f32>,
    chrome: PaneChrome,
    actions: &ComputerActions<M>,
) -> View<M> {
    match computer_page_body(devices, list_mode, pane_width, chrome, actions) {
        ComputerBody::Scroll(scroller) => scroller.expand().into(),
        ComputerBody::Empty(empty_view) => empty_view,
    }
}

fn computer_page_body<M: Clone + 'static>(
    devices: &[DiskDevice],
    list_mode: bool,
    pane_width: Option<f32>,
    chrome: PaneChrome,
    actions: &ComputerActions<M>,
) -> ComputerBody<M> {
    let hidden = crate::prefs::hidden_on_computer();
    let compact_pane = pane_width.is_some_and(|w| w < COMPUTER_GRID_MIN_WIDTH);
    let page_margin = if compact_pane { 14.0 } else { 20.0 };
    let mut sections_views: Vec<View<M>> = Vec::new();
    if crate::prefs::with_views(|v| v.show_computer_summary) {
        sections_views.push(computer_summary_card(devices));
    }
    let use_network = crate::prefs::use_network();
    for (group, heading) in [
        (DeviceGroup::Local, tr!("this-computer")),
        (DeviceGroup::Removable, tr!("removable-drives")),
        (DeviceGroup::Network, tr!("network")),
    ] {
        if group == DeviceGroup::Network && !use_network {
            continue;
        }
        if let Some(section) = computer_group_section(
            &group,
            heading,
            devices,
            &hidden,
            list_mode,
            compact_pane,
            actions,
        ) {
            sections_views.push(section);
        }
    }
    if let Some(toggle) = computer_hidden_toggle(actions, hidden.len()) {
        sections_views.push(toggle);
    }
    if sections_views.is_empty() {
        return ComputerBody::Empty(
            overlay![
                empty_state("drive-harddisk-symbolic", tr!("no-drives-found")).margin(Insets {
                    top: chrome.top,
                    bottom: chrome.bottom,
                    ..Insets::default()
                })
            ]
            .expand()
            .into(),
        );
    }
    ComputerBody::Scroll(
        scroll(
            Axis::Down,
            column(sections_views)
                .spacing(20.0)
                .margin(Insets::all(page_margin)),
        )
        .scroll_insets(chrome.top, chrome.bottom),
    )
}

/// How large a drive's tile is on the Computer page's grid, whatever its
/// name: up to four in a row, and a lone one in a row as wide as the page.
pub(super) const DEVICE_TILE: (f32, f32) = (304.0, 76.0);

fn device_usage(dev: &DiskDevice, busy_op: Option<DeviceOp>) -> Option<(Option<f32>, String)> {
    if let Some(status) = busy_op.and_then(DeviceOp::status_label) {
        Some((None, status))
    } else if let (true, Some(frac), Some(free), Some(total)) = (
        dev.is_mounted,
        dev.used_fraction(),
        dev.free_bytes,
        dev.total_bytes,
    ) {
        let subtitle = tr!(
            "free-free-of-total",
            free = crate::prefs::size(free),
            total = crate::prefs::size(total)
        );
        Some((Some(frac), subtitle))
    } else if dev.is_encrypted && !dev.is_mounted {
        Some((None, tr!("locked-click-to-unlock")))
    } else if dev.is_saved_server && !dev.is_mounted {
        Some((None, tr!("not-connected")))
    } else if !dev.is_mounted {
        Some((None, tr!("not-mounted-click-to-mount")))
    } else {
        dev.subtitle.as_ref().map(|sub| (None, sub.clone()))
    }
}

fn device_tile<M: Clone + 'static>(
    actions: &ComputerActions<M>,
    dev: &DiskDevice,
    is_hidden: bool,
    list_mode: bool,
    fill_width: bool,
    tile_key: &str,
) -> View<M> {
    let icon_name = if dev.is_encrypted && !dev.is_mounted {
        "changes-prevent-symbolic"
    } else {
        &dev.icon_name
    };
    let busy_op = dev.busy_op(&actions.busy_devices);
    let usage = device_usage(dev, busy_op);

    let spinning = busy_op.is_some_and(DeviceOp::shows_spinner);
    let eject_label = if dev.group == DeviceGroup::Network {
        tr!("disconnect")
    } else {
        tr!("eject")
    };
    let trailing: Option<View<M>> = if spinning {
        Some(
            spinner()
                .min_size(16.0, 16.0)
                .align(Align::Center, Align::Center)
                .key(("computer-spinner", tile_key.to_owned())),
        )
    } else {
        (actions.eject.as_ref())
            .filter(|_| dev.is_mounted && dev.can_eject)
            .map(|eject| {
                icon_button("media-eject-symbolic", eject_label.clone())
                    .flat()
                    .small()
                    .on_press(eject(dev))
                    .into()
            })
    };

    let bar = usage
        .as_ref()
        .and_then(|(frac, _)| frac.map(|frac| level_bar(frac, 1.0).danger_at(0.9)));
    let sub = usage
        .as_ref()
        .map(|(_, s)| label(s.clone()).font(Font::SMALL).opacity(DIM).ellipsize());

    let content = row![
        themed_icon(
            [icon_name.to_owned(), "drive-harddisk".to_owned()],
            if list_mode { 28.0 } else { 36.0 }
        )
        .align(Align::Center, Align::Center),
        column![
            row![
                label(dev.name.clone())
                    .font(Font::HEADING)
                    .ellipsize()
                    .align(Align::Start, Align::Center),
                ..dev.protocol_tag.as_deref().map(protocol_sticker),
            ]
            .spacing(6.0)
            .align(Align::Start, Align::Center),
            ..bar,
            ..sub.map(|sub| sub.align(Align::Start, Align::Center)),
        ]
        .spacing(4.0)
        .expand_width(),
        ..trailing,
    ]
    .spacing(12.0)
    .margin(Insets::all(if list_mode { 10.0 } else { 14.0 }));

    let mut card = overlay![content]
        .radius(12.0)
        .background(paint::CARD)
        .border(1.0, Paint::Foreground(meridian_style::LINE))
        .hover_background(paint::LIST_ROW_HOVER)
        .pressed_background(paint::LIST_ROW_PRESSED)
        .tooltip(dev.tooltip())
        .accessible_name(dev.name.clone())
        .on_press((actions.activate)(dev));
    if let Some(msg) = actions.open_new_tab.as_ref().and_then(|f| f(dev)) {
        card = card.on_middle_press(msg);
    }
    if let Some(menu) = actions.menu.clone() {
        let dev = dev.clone();
        card = card.on_secondary_press(move |x, y| menu(&dev, is_hidden, (x, y)));
    }
    if dev.is_mounted
        && let Some(on_drop) = actions.on_drop.clone()
    {
        if actions.ask_drop {
            card = card.drop_action(DropAction::Ask);
        }
        let opens = (actions.activate)(dev);
        let dev_drop = dev.clone();
        card = drop_highlight(
            card.spring_loaded(move |carried| (*carried == DragData::Files).then(|| opens.clone()))
                .on_drop(move |ev| on_drop(&dev_drop, ev)),
        );
    }

    if fill_width {
        card = card.expand_width();
    }
    if is_hidden || !dev.is_mounted {
        card = card.opacity(DISABLED);
    }
    card.key(("disk", tile_key.to_owned())).into()
}

/// Combined `(free, total)` bytes across mounted local filesystems, deduplicated by backing device.
pub(super) fn total_local_storage(devices: &[DiskDevice]) -> (u64, u64) {
    let mut seen: HashSet<(&str, u64)> = HashSet::new();
    let mut free = 0u64;
    let mut total = 0u64;
    for dev in devices {
        if dev.group != DeviceGroup::Local || !dev.is_mounted {
            continue;
        }
        let key = dev.device_path.as_deref().unwrap_or(&dev.id);
        if let (Some(f), Some(t)) = (dev.free_bytes, dev.total_bytes)
            && seen.insert((key, t))
        {
            free = free.saturating_add(f);
            total = total.saturating_add(t);
        }
    }
    (free, total)
}
