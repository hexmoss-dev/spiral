use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::time::Duration;

use futures_util::StreamExt;

use super::LAST_OBJECTS;

const WATCH_COALESCE: Duration = Duration::from_millis(80);
pub(super) const UDEV_UEVENT_MAGIC: &[u8; 12] = b"libudev\0\xfe\xed\xca\xfe";
const UDEV_MULTICAST_GROUP: u32 = 1 << 1;
/// Matches the kernel/udev netlink uevent datagram buffer cap.
const UEVENT_PACKET_LIMIT: usize = 8192;
/// Bounds main-loop draining per readable wakeup if uevents burst.
const MAX_UEVENTS_PER_WAKE: usize = 64;

/// Keeps UDisks2, `/proc/self/mounts`, and USB hotplug watchers alive while held.
pub struct DeviceWatch {
    _udisks_task: meridian_loop::Task,
    _coalesce_task: meridian_loop::Task,
    _mounts: Option<meridian_loop::Source>,
    _usb_hotplug: Option<meridian_loop::Source>,
}

/// Watches UDisks2 `ObjectManager` (activating `udisksd` on demand),
/// `/proc/self/mounts`, and udev USB hotplug uevents so MTP phones are
/// discovered on arrival even while `spiral-vfsd` is stopped.
pub fn watch_devices(on_change: impl Fn() + 'static) -> DeviceWatch {
    let (tx, rx) = async_channel::bounded::<()>(1);
    let udisks_tx = tx.clone();
    let udisks_task = meridian_loop::Task::start(async move {
        let watched = match meridian_loop::bus::system().await {
            Ok(system) => {
                meridian_loop::bus::watch_objects(
                    &system,
                    meridian_drives::UDISKS_SERVICE,
                    meridian_drives::UDISKS_ROOT,
                    true,
                )
                .await
            }
            Err(err) => Err(err),
        };
        let mut changes = match watched {
            Ok(changes) => Box::pin(changes),
            Err(err) => {
                tracing::debug!("UDisks2 device watcher stopped: {err}");
                return;
            }
        };
        while let Some(objects) = changes.next().await {
            if let Ok(mut guard) = LAST_OBJECTS.lock() {
                *guard = Some(objects);
            }
            let _ = udisks_tx.try_send(());
        }
    });
    let usb_tx = tx.clone();
    let usb_hotplug = open_usb_uevent_socket()
        .and_then(|sock| watch_usb_uevent_fd(sock, true, usb_tx))
        .inspect_err(|err| tracing::debug!("USB hotplug watch unavailable: {err}"))
        .ok();
    let mount_tx = tx;
    let mounts = meridian_files::trash::MountTable::open()
        .and_then(|table| {
            meridian_loop::flagged(table.into(), move || {
                let _ = mount_tx.try_send(());
                true
            })
        })
        .inspect_err(|err| tracing::debug!("mount table watch unavailable: {err}"))
        .ok();
    let coalesce_task = meridian_loop::Task::start(async move {
        while rx.recv().await.is_ok() {
            meridian_loop::sleep(WATCH_COALESCE).await;
            while rx.try_recv().is_ok() {}
            on_change();
        }
    });
    DeviceWatch {
        _udisks_task: udisks_task,
        _coalesce_task: coalesce_task,
        _mounts: mounts,
        _usb_hotplug: usb_hotplug,
    }
}

#[expect(
    unsafe_code,
    reason = "netlink kobject uevent socket setup is only reached through libc"
)]
fn open_usb_uevent_socket() -> std::io::Result<OwnedFd> {
    // SAFETY: fixed netlink socket parameters; negative return turns into an error before wrapping.
    let fd = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            libc::NETLINK_KOBJECT_UEVENT,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: fd is a freshly created, valid, non-negative file descriptor.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: sockaddr_nl is a C POD struct whose all-zero bit pattern is valid.
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    addr.nl_groups = UDEV_MULTICAST_GROUP;
    // SAFETY: addr is initialized and lives for the duration of bind(2).
    let rc = unsafe {
        libc::bind(
            owned.as_raw_fd(),
            (&raw const addr).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if rc < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(owned)
}

pub(super) fn watch_usb_uevent_fd(
    sock: OwnedFd,
    require_udev_multicast: bool,
    notify: async_channel::Sender<()>,
) -> std::io::Result<meridian_loop::Source> {
    let read_fd = sock.try_clone()?;
    meridian_loop::readable(sock, move || {
        if drain_usb_uevents(read_fd.as_fd(), require_udev_multicast) {
            let _ = notify.try_send(());
        }
        true
    })
    .map_err(|err| std::io::Error::other(err.to_string()))
}

#[expect(
    unsafe_code,
    reason = "netlink recvfrom for uevent packets is only reached through libc"
)]
fn drain_usb_uevents(fd: BorrowedFd<'_>, require_udev_multicast: bool) -> bool {
    let mut buf = [0u8; UEVENT_PACKET_LIMIT];
    let mut saw_usb = false;
    for _ in 0..MAX_UEVENTS_PER_WAKE {
        // SAFETY: sockaddr_nl is a C POD struct whose all-zero bit pattern is valid.
        let mut src: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        let mut src_len = std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t;
        // SAFETY: buf and src are valid writable buffers matching the passed lengths.
        let rc = unsafe {
            libc::recvfrom(
                fd.as_raw_fd(),
                buf.as_mut_ptr().cast::<libc::c_void>(),
                buf.len(),
                libc::MSG_DONTWAIT,
                (&raw mut src).cast::<libc::sockaddr>(),
                &raw mut src_len,
            )
        };
        if rc < 0 {
            match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::ENOBUFS) => {
                    saw_usb = true;
                    break;
                }
                _ => break,
            }
        }
        if require_udev_multicast
            && (usize::try_from(src_len).unwrap_or(0) < std::mem::size_of::<libc::sockaddr_nl>()
                || src.nl_groups != UDEV_MULTICAST_GROUP)
        {
            continue;
        }
        let len = usize::try_from(rc).unwrap_or(0).min(buf.len());
        if parse_usb_hotplug_uevent(&buf[..len]) {
            saw_usb = true;
        }
    }
    saw_usb
}

pub(super) fn parse_usb_hotplug_uevent(packet: &[u8]) -> bool {
    if packet.len() < 24 || !packet.starts_with(UDEV_UEVENT_MAGIC) {
        return false;
    }
    let properties_off =
        u32::from_ne_bytes([packet[16], packet[17], packet[18], packet[19]]) as usize;
    let properties_len =
        u32::from_ne_bytes([packet[20], packet[21], packet[22], packet[23]]) as usize;
    let Some(end) = properties_off.checked_add(properties_len) else {
        return false;
    };
    let Some(props) = packet.get(properties_off..end) else {
        return false;
    };
    let mut is_usb = false;
    let mut is_hotplug_action = false;
    for entry in props.split(|&b| b == 0) {
        let Ok(text) = std::str::from_utf8(entry) else {
            continue;
        };
        let Some((key, value)) = text.split_once('=') else {
            continue;
        };
        match key {
            "SUBSYSTEM" => is_usb = value == "usb",
            "ACTION" => is_hotplug_action = matches!(value, "add" | "change" | "bind" | "remove"),
            _ => {}
        }
    }
    is_usb && is_hotplug_action
}
