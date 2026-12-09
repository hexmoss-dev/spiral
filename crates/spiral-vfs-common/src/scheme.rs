use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use zvariant::Type;

pub const FSTYPE_SMB: &str = "fuse.spiral-smb";
pub const FSTYPE_SFTP: &str = "fuse.spiral-sftp";
pub const FSTYPE_DAV: &str = "fuse.spiral-dav";
pub const FSTYPE_DAVS: &str = "fuse.spiral-davs";
pub const FSTYPE_MTP: &str = "fuse.spiral-mtp";
pub const FSTYPE_NFS: &str = "fuse.spiral-nfs";

#[derive(Debug, Error, PartialEq, Eq)]
#[error("unsupported remote scheme: {0}")]
pub struct SchemeParseError(pub String);

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Type,
)]
#[zvariant(signature = "s")]
#[serde(rename_all = "lowercase")]
pub enum Scheme {
    Smb,
    Sftp,
    Dav,
    Davs,
    Mtp,
    Nfs,
}

impl Scheme {
    pub const ALL: [Self; 6] = [
        Self::Smb,
        Self::Sftp,
        Self::Dav,
        Self::Davs,
        Self::Mtp,
        Self::Nfs,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Smb => "smb",
            Self::Sftp => "sftp",
            Self::Dav => "dav",
            Self::Davs => "davs",
            Self::Mtp => "mtp",
            Self::Nfs => "nfs",
        }
    }

    pub const fn protocol_tag(self) -> &'static str {
        match self {
            Self::Smb => "SMB",
            Self::Sftp => "SFTP",
            Self::Dav => "DAV",
            Self::Davs => "DAVS",
            Self::Mtp => "MTP",
            Self::Nfs => "NFS",
        }
    }

    pub const fn fstype(self) -> &'static str {
        match self {
            Self::Smb => FSTYPE_SMB,
            Self::Sftp => FSTYPE_SFTP,
            Self::Dav => FSTYPE_DAV,
            Self::Davs => FSTYPE_DAVS,
            Self::Mtp => FSTYPE_MTP,
            Self::Nfs => FSTYPE_NFS,
        }
    }

    pub const fn fuse_subtype(self) -> &'static str {
        match self {
            Self::Smb => "spiral-smb",
            Self::Sftp => "spiral-sftp",
            Self::Dav => "spiral-dav",
            Self::Davs => "spiral-davs",
            Self::Mtp => "spiral-mtp",
            Self::Nfs => "spiral-nfs",
        }
    }

    pub const fn worker_binary(self) -> &'static str {
        match self {
            Self::Smb => "spiral-vfs-smb",
            Self::Sftp => "spiral-vfs-sftp",
            Self::Dav | Self::Davs => "spiral-vfs-dav",
            Self::Mtp => "spiral-vfs-mtp",
            Self::Nfs => "spiral-vfs-nfs",
        }
    }

    pub const fn default_port(self) -> Option<u16> {
        match self {
            Self::Smb => Some(445),
            Self::Sftp => Some(22),
            Self::Dav => Some(80),
            Self::Davs => Some(443),
            Self::Mtp => None,
            Self::Nfs => Some(2049),
        }
    }

    pub const fn is_removable(self) -> bool {
        matches!(self, Self::Mtp)
    }

    pub const fn icon_name(self) -> &'static str {
        if self.is_removable() {
            "phone-symbolic"
        } else {
            "folder-remote-symbolic"
        }
    }
}

impl fmt::Display for Scheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Scheme {
    type Err = SchemeParseError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.to_ascii_lowercase().as_str() {
            "smb" => Ok(Self::Smb),
            "sftp" | "ssh" => Ok(Self::Sftp),
            "dav" => Ok(Self::Dav),
            "davs" => Ok(Self::Davs),
            "mtp" => Ok(Self::Mtp),
            "nfs" => Ok(Self::Nfs),
            _ => Err(SchemeParseError(raw.to_owned())),
        }
    }
}

pub fn scheme_from_fstype(fstype: &str) -> Option<Scheme> {
    match fstype {
        FSTYPE_SMB => Some(Scheme::Smb),
        FSTYPE_SFTP => Some(Scheme::Sftp),
        FSTYPE_DAV => Some(Scheme::Dav),
        FSTYPE_DAVS => Some(Scheme::Davs),
        FSTYPE_MTP => Some(Scheme::Mtp),
        FSTYPE_NFS => Some(Scheme::Nfs),
        _ => None,
    }
}

pub fn is_managed_fstype(fstype: &str) -> bool {
    scheme_from_fstype(fstype).is_some()
}

pub fn tag_from_fstype(fstype: &str) -> Option<&'static str> {
    scheme_from_fstype(fstype).map(Scheme::protocol_tag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_schemes_and_ssh_alias() {
        assert_eq!("SSH".parse::<Scheme>(), Ok(Scheme::Sftp));
        assert_eq!("Smb".parse::<Scheme>(), Ok(Scheme::Smb));
        assert_eq!("davs".parse::<Scheme>(), Ok(Scheme::Davs));
        assert!("ftp".parse::<Scheme>().is_err());
    }

    #[test]
    fn fstype_helpers_round_trip() {
        for scheme in Scheme::ALL {
            let fstype = scheme.fstype();
            assert!(is_managed_fstype(fstype));
            assert_eq!(scheme_from_fstype(fstype), Some(scheme));
            assert_eq!(tag_from_fstype(fstype), Some(scheme.protocol_tag()));
            assert_eq!(fstype, format!("fuse.{}", scheme.fuse_subtype()));
        }
        assert!(!is_managed_fstype("fuse.sshfs"));
        assert_eq!(tag_from_fstype("ext4"), None);
    }
}
