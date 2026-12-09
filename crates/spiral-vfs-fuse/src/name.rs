use std::ffi::OsStr;

use crate::error::{VfsError, VfsResult};

pub fn validate_entry_name(name: &str) -> VfsResult<&str> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
        return Err(VfsError::InvalidInput(format!(
            "invalid directory entry name: {name:?}"
        )));
    }
    Ok(name)
}

pub fn validate_os_entry_name(name: &OsStr) -> VfsResult<&str> {
    let text = name
        .to_str()
        .ok_or_else(|| VfsError::InvalidInput("directory entry name is not valid UTF-8".into()))?;
    validate_entry_name(text)
}
