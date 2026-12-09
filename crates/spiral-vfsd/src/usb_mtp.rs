use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_channel::Receiver;
use async_io::Timer;
use futures_util::future::{Either, select};
use futures_util::{StreamExt, pin_mut};
use nusb::{DeviceInfo, MaybeFuture};
use spiral_vfs_common::{DiscoveredEntry, RemoteUri, Scheme};
use tracing::warn;

use crate::discovery::{DiscoveryHub, DiscoveryRecord, PRIORITY_USB};

const SETTLE_DEBOUNCE: Duration = Duration::from_millis(300);
const USB_CLASS_IMAGING: u8 = 6;
const USB_SUBCLASS_STILL_IMAGE: u8 = 1;
const USB_PROTOCOL_PTP: u8 = 1;
const USB_CLASS_VENDOR_SPECIFIC: u8 = 0xff;
const MTP_ICON_NAME: &str = "phone";

#[derive(Debug, Clone, Copy)]
pub struct InterfaceSummary<'a> {
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub name: Option<&'a str>,
}

pub async fn run_usb_mtp_monitor(hub: Arc<DiscoveryHub>, shutdown: Receiver<()>) {
    refresh_mtp_devices(&hub);
    let mut watch = match nusb::watch_devices() {
        Ok(watch) => watch,
        Err(err) => {
            warn!(%err, "failed to watch USB devices for MTP discovery");
            let _ = shutdown.recv().await;
            return;
        }
    };
    loop {
        let next_event = watch.next();
        let stop = shutdown.recv();
        pin_mut!(next_event, stop);
        match select(next_event, stop).await {
            Either::Left((Some(_), _)) => {
                if !wait_settle(&mut watch, &shutdown).await {
                    break;
                }
                refresh_mtp_devices(&hub);
            }
            Either::Left((None, _)) | Either::Right(_) => break,
        }
    }
}

async fn wait_settle(watch: &mut nusb::hotplug::HotplugWatch, shutdown: &Receiver<()>) -> bool {
    let mut timer = Timer::after(SETTLE_DEBOUNCE);
    loop {
        let next_event = watch.next();
        let stop = shutdown.recv();
        pin_mut!(next_event, stop);
        let event_or_timer = select(next_event, &mut timer);
        match select(event_or_timer, stop).await {
            Either::Left((Either::Left((Some(_), _)), _)) => {
                timer = Timer::after(SETTLE_DEBOUNCE);
            }
            Either::Left((Either::Left((None, _)), _)) | Either::Right(_) => return false,
            Either::Left((Either::Right(_), _)) => return true,
        }
    }
}

fn refresh_mtp_devices(hub: &DiscoveryHub) {
    let devices = match nusb::list_devices().wait() {
        Ok(list) => list,
        Err(err) => {
            warn!(%err, "failed to enumerate cached USB descriptors");
            return;
        }
    };
    let mut discovered = HashMap::new();
    for info in devices {
        if let Some((key, record)) = record_from_device(&info) {
            discovered.insert(key, record);
        }
    }
    hub.replace_mtp(discovered);
}

fn record_from_device(info: &DeviceInfo) -> Option<(String, DiscoveryRecord)> {
    // Inspect only OS-cached USB descriptors without opening or claiming any interface.
    let matches_mtp = info.interfaces().any(|iface| {
        is_probable_mtp_interface(InterfaceSummary {
            class: iface.class(),
            subclass: iface.subclass(),
            protocol: iface.protocol(),
            name: iface.interface_string(),
        })
    });
    if !matches_mtp {
        return None;
    }
    let bus = info.busnum();
    let address = info.device_address();
    let uri = format_mtp_uri(bus, address, info.serial_number())?;
    let bus_device = format!("{bus:03}:{address:03}");
    let display_name = format_device_label(info.manufacturer_string(), info.product_string());
    let id = uri.mount_id();
    let entry = DiscoveredEntry {
        id: id.clone(),
        uri: uri.as_str().to_owned(),
        display_name,
        icon_name: MTP_ICON_NAME.to_owned(),
        protocol_tag: Scheme::Mtp.protocol_tag().to_owned(),
        is_removable: true,
        bus_device,
    };
    let record = DiscoveryRecord {
        scheme: Scheme::Mtp,
        canonical_host: uri.host().to_owned(),
        resolved_ips: Vec::new(),
        effective_port: None,
        path: uri.path().to_owned(),
        entry,
        priority: PRIORITY_USB,
    };
    Some((id, record))
}

pub fn is_probable_mtp_interface(iface: InterfaceSummary<'_>) -> bool {
    if iface.class == USB_CLASS_IMAGING
        && iface.subclass == USB_SUBCLASS_STILL_IMAGE
        && iface.protocol == USB_PROTOCOL_PTP
    {
        return true;
    }
    matches!(iface.class, USB_CLASS_IMAGING | USB_CLASS_VENDOR_SPECIFIC)
        && iface
            .name
            .is_some_and(|label| label.to_ascii_lowercase().contains("mtp"))
}

pub fn format_mtp_uri(bus: u8, address: u8, serial: Option<&str>) -> Option<RemoteUri> {
    if let Some(raw_serial) = serial.map(str::trim).filter(|value| is_valid_serial(value)) {
        let lower = raw_serial.to_ascii_lowercase();
        if !lower.starts_with("usb-")
            && let Ok(uri) = RemoteUri::parse(&format!("mtp://{lower}/"))
        {
            return Some(uri);
        }
    }
    if bus == 0 || address == 0 {
        return None;
    }
    RemoteUri::parse(&format!("mtp://usb-{bus:03}-{address:03}/")).ok()
}

fn is_valid_serial(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-')
}

fn format_device_label(manufacturer: Option<&str>, product: Option<&str>) -> String {
    let maker = manufacturer.map(str::trim).filter(|text| !text.is_empty());
    let model = product.map(str::trim).filter(|text| !text.is_empty());
    match (maker, model) {
        (Some(maker), Some(model))
            if model
                .to_ascii_lowercase()
                .starts_with(&maker.to_ascii_lowercase()) =>
        {
            model.to_owned()
        }
        (Some(maker), Some(model)) => format!("{maker} {model}"),
        (None, Some(model)) => model.to_owned(),
        (Some(maker), None) => maker.to_owned(),
        (None, None) => "MTP Device".to_owned(),
    }
}
