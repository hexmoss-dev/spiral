use spiral_vfs_common::{RemoteUri, Scheme};
use spiral_vfs_fuse::{VfsError, VfsResult};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceTarget {
    BusAddress { bus: u8, address: u8 },
    Serial(String),
}

impl DeviceTarget {
    pub fn matches(&self, bus: u8, address: u8, serial: Option<&str>) -> bool {
        match self {
            Self::BusAddress {
                bus: expected_bus,
                address: expected_address,
            } => bus == *expected_bus && address == *expected_address,
            // RemoteUri lowercases domain authorities, so compare serials case-insensitively.
            Self::Serial(expected) => {
                serial.is_some_and(|candidate| candidate.eq_ignore_ascii_case(expected))
            }
        }
    }
}

pub fn parse_device_target(uri: &RemoteUri) -> VfsResult<DeviceTarget> {
    if uri.scheme() != Scheme::Mtp {
        return Err(VfsError::InvalidInput(format!(
            "expected mtp:// URI, got {}",
            uri.scheme().as_str()
        )));
    }
    if uri.username().is_some() {
        return Err(VfsError::InvalidInput(
            "mtp:// URI must not specify a username".to_owned(),
        ));
    }
    if uri.port().is_some() {
        return Err(VfsError::InvalidInput(
            "mtp:// URI must not specify a port".to_owned(),
        ));
    }
    if uri.path() != "/" {
        return Err(VfsError::InvalidInput(format!(
            "mtp:// URI must address the device root, got {}",
            uri.path()
        )));
    }
    parse_authority(uri.host())
}

pub fn parse_authority(authority: &str) -> VfsResult<DeviceTarget> {
    if authority.is_empty()
        || authority == "."
        || authority == ".."
        || authority
            .bytes()
            .any(|byte| byte <= 0x20 || byte == 0x7f || matches!(byte, b'/' | b'\\' | b':'))
    {
        return Err(VfsError::InvalidInput(format!(
            "invalid MTP authority: {authority:?}"
        )));
    }
    let lowered = authority.to_ascii_lowercase();
    if let Some(rest) = lowered.strip_prefix("usb-") {
        return parse_bus_address(authority, rest);
    }
    Ok(DeviceTarget::Serial(authority.to_owned()))
}

fn parse_bus_address(raw_authority: &str, rest: &str) -> VfsResult<DeviceTarget> {
    let mut parts = rest.split('-');
    let (Some(bus_part), Some(addr_part), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(VfsError::InvalidInput(format!(
            "invalid MTP USB bus/address authority: {raw_authority:?}"
        )));
    };
    let bus = parse_usb_number(raw_authority, bus_part)?;
    let address = parse_usb_number(raw_authority, addr_part)?;
    Ok(DeviceTarget::BusAddress { bus, address })
}

fn parse_usb_number(raw_authority: &str, digits: &str) -> VfsResult<u8> {
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(VfsError::InvalidInput(format!(
            "invalid MTP USB bus/address authority: {raw_authority:?}"
        )));
    }
    let parsed = digits.parse::<u8>().map_err(|_| {
        VfsError::InvalidInput(format!(
            "MTP USB bus/address out of range: {raw_authority:?}"
        ))
    })?;
    if parsed == 0 {
        return Err(VfsError::InvalidInput(format!(
            "MTP USB bus and address must be non-zero: {raw_authority:?}"
        )));
    }
    Ok(parsed)
}
