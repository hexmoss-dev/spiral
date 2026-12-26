//! Bounded ELF32/ELF64 inspection for Type 2 `AppImage` architecture (`e_machine`) and
//! embedded `.upd_info` update metadata.

use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use url::Url;

use super::{ELF_HEADER_BYTES, TYPE2_MAGIC};

/// Maximum number of ELF section headers inspected when locating `.upd_info`.
const MAX_SECTION_HEADERS: usize = 256;
/// Upper bound on `.shstrtab` section size read into memory.
const MAX_SHSTRTAB_BYTES: u64 = 256 * 1024;
/// Upper bound on `.upd_info` section size read into memory.
const MAX_UPD_INFO_BYTES: u64 = 4096;

#[cfg(any(test, target_arch = "x86"))]
pub(crate) const EM_386: u16 = 3;
#[cfg(any(test, target_arch = "arm"))]
pub(crate) const EM_ARM: u16 = 40;
#[cfg(any(test, target_arch = "x86_64"))]
pub(crate) const EM_X86_64: u16 = 62;
#[cfg(target_arch = "aarch64")]
pub(crate) const EM_AARCH64: u16 = 183;
#[cfg(target_arch = "riscv64")]
pub(crate) const EM_RISCV: u16 = 243;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ElfInfo {
    pub is_64bit: bool,
    pub little_endian: bool,
    pub machine: u16,
    pub shoff: u64,
    pub shentsize: u16,
    pub shnum: u16,
    pub shstrndx: u16,
    pub image_offset: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EmbeddedUpdateInfo {
    pub update_url: String,
    pub asset_pattern: Option<String>,
}

/// Host CPU architecture ELF `e_machine` identifier.
#[expect(
    clippy::unnecessary_wraps,
    reason = "returns None on architectures without an ELF e_machine mapping"
)]
pub(crate) const fn host_elf_machine() -> Option<u16> {
    #[cfg(target_arch = "x86_64")]
    {
        Some(EM_X86_64)
    }
    #[cfg(target_arch = "aarch64")]
    {
        Some(EM_AARCH64)
    }
    #[cfg(target_arch = "x86")]
    {
        Some(EM_386)
    }
    #[cfg(target_arch = "arm")]
    {
        Some(EM_ARM)
    }
    #[cfg(target_arch = "riscv64")]
    {
        Some(EM_RISCV)
    }
    #[cfg(not(any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "x86",
        target_arch = "arm",
        target_arch = "riscv64"
    )))]
    {
        None
    }
}

/// Architecture glob placeholder matching the current host CPU.
pub(crate) const fn default_arch_placeholder() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    {
        "*x86_64*.AppImage"
    }
    #[cfg(target_arch = "aarch64")]
    {
        "*aarch64*.AppImage"
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        "*.AppImage"
    }
}

/// Whether `machine` matches the running host CPU architecture.
pub(crate) const fn matches_host_arch(machine: u16) -> bool {
    match host_elf_machine() {
        Some(host) => host == machine,
        None => false,
    }
}

/// Parse an ELF32 or ELF64 header carrying Type 2 `AppImage` (`AI\x02`) magic.
pub(crate) fn parse_type2_elf_header(head: &[u8]) -> Option<ElfInfo> {
    if head.get(..4)? != b"\x7fELF" || head.get(8..11)? != TYPE2_MAGIC {
        return None;
    }
    let is_64bit = match head.get(4)? {
        1 => false,
        2 => true,
        _ => return None,
    };
    let little_endian = match head.get(5)? {
        1 => true,
        2 => false,
        _ => return None,
    };
    let machine = read_u16(head, 0x12, little_endian)?;
    let (shoff, shentsize, shnum, shstrndx) = if is_64bit {
        (
            read_u64(head, 0x28, little_endian)?,
            read_u16(head, 0x3a, little_endian)?,
            read_u16(head, 0x3c, little_endian)?,
            read_u16(head, 0x3e, little_endian)?,
        )
    } else {
        (
            u64::from(read_u32(head, 0x20, little_endian)?),
            read_u16(head, 0x2e, little_endian)?,
            read_u16(head, 0x30, little_endian)?,
            read_u16(head, 0x32, little_endian)?,
        )
    };
    let table_bytes = u64::from(shentsize).checked_mul(u64::from(shnum))?;
    let image_offset = shoff.checked_add(table_bytes)?;
    Some(ElfInfo {
        is_64bit,
        little_endian,
        machine,
        shoff,
        shentsize,
        shnum,
        shstrndx,
        image_offset,
    })
}

/// Read Type 2 ELF header metadata from `path` without following symlinks or blocking.
pub(crate) fn read_type2_elf_info(path: &Path) -> Option<ElfInfo> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let head = read_exact_bounded(&mut file, ELF_HEADER_BYTES)?;
    let info = parse_type2_elf_header(&head)?;
    (meta.len() >= info.image_offset).then_some(info)
}

/// Read and parse the embedded `.upd_info` section from a Type 2 `AppImage` ELF binary.
pub(crate) fn read_upd_info(path: &Path) -> Option<EmbeddedUpdateInfo> {
    let raw = read_upd_info_raw(path)?;
    parse_upd_info(&raw)
}

pub(crate) fn read_upd_info_raw(path: &Path) -> Option<String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let file_len = meta.len();
    let head = read_exact_bounded(&mut file, ELF_HEADER_BYTES)?;
    let info = parse_type2_elf_header(&head)?;
    let min_ent: u16 = if info.is_64bit { 64 } else { 40 };
    if info.shnum == 0
        || usize::from(info.shnum) > MAX_SECTION_HEADERS
        || info.shentsize < min_ent
        || info.shstrndx >= info.shnum
        || info.image_offset > file_len
    {
        return None;
    }
    let sh_size = usize::from(info.shentsize).checked_mul(usize::from(info.shnum))?;
    file.seek(SeekFrom::Start(info.shoff)).ok()?;
    let sh_table = read_exact_bounded(&mut file, sh_size)?;
    let shstrtab_entry = section_slice(&sh_table, info.shentsize, info.shstrndx)?;
    let (_, shstr_off, shstr_size) = parse_section_header(shstrtab_entry, info)?;
    if shstr_size == 0 || shstr_size > MAX_SHSTRTAB_BYTES {
        return None;
    }
    let shstrtab = read_file_range(&mut file, file_len, shstr_off, shstr_size)?;

    for idx in 0..info.shnum {
        let entry = section_slice(&sh_table, info.shentsize, idx)?;
        let (name_off, sec_off, sec_size) = parse_section_header(entry, info)?;
        let name = read_cstr(&shstrtab, name_off)?;
        if name != ".upd_info" && name != "upd_info" {
            continue;
        }
        if sec_size == 0 || sec_size > MAX_UPD_INFO_BYTES {
            return None;
        }
        let raw = read_file_range(&mut file, file_len, sec_off, sec_size)?;
        let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        let text = std::str::from_utf8(&raw[..end]).ok()?.trim();
        return (!text.is_empty()).then(|| text.to_owned());
    }
    None
}

/// Parse an embedded `upd_info` string (`gh-releases-zsync|...`, `zsync|https://...`, or HTTPS URL).
pub(crate) fn parse_upd_info(raw: &str) -> Option<EmbeddedUpdateInfo> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("gh-releases-zsync|") {
        let parts: Vec<&str> = rest.split('|').collect();
        if parts.len() < 4 {
            return None;
        }
        let owner = parts[0].trim();
        let repo = parts[1].trim();
        let pattern_raw = parts[3].trim();
        if !is_safe_repo_segment(owner) || !is_safe_repo_segment(repo) {
            return None;
        }
        let update_url = format!("https://github.com/{owner}/{repo}");
        let pattern = strip_zsync_suffix(pattern_raw);
        let asset_pattern = (!pattern.is_empty()).then(|| pattern.to_owned());
        return Some(EmbeddedUpdateInfo {
            update_url,
            asset_pattern,
        });
    }
    if let Some(rest) = trimmed.strip_prefix("zsync|") {
        let cleaned = strip_zsync_suffix(rest.trim());
        let parsed = Url::parse(cleaned).ok()?;
        if parsed.scheme() != "https" || parsed.host_str().is_none() {
            return None;
        }
        return Some(EmbeddedUpdateInfo {
            update_url: parsed.into(),
            asset_pattern: None,
        });
    }
    let parsed = Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https" || parsed.host_str().is_none() {
        return None;
    }
    Some(EmbeddedUpdateInfo {
        update_url: parsed.into(),
        asset_pattern: None,
    })
}

fn strip_zsync_suffix(input: &str) -> &str {
    const SUFFIX: &str = ".zsync";
    if input.len() >= SUFFIX.len()
        && input[input.len() - SUFFIX.len()..].eq_ignore_ascii_case(SUFFIX)
    {
        &input[..input.len() - SUFFIX.len()]
    } else {
        input
    }
}

fn is_safe_repo_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg.len() <= 128
        && seg != "."
        && seg != ".."
        && seg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn section_slice(table: &[u8], ent_size: u16, idx: u16) -> Option<&[u8]> {
    let start = usize::from(ent_size).checked_mul(usize::from(idx))?;
    let end = start.checked_add(usize::from(ent_size))?;
    table.get(start..end)
}

fn parse_section_header(entry: &[u8], info: ElfInfo) -> Option<(usize, u64, u64)> {
    let name_off = usize::try_from(read_u32(entry, 0, info.little_endian)?).ok()?;
    if info.is_64bit {
        let offset = read_u64(entry, 0x18, info.little_endian)?;
        let size = read_u64(entry, 0x20, info.little_endian)?;
        Some((name_off, offset, size))
    } else {
        let offset = u64::from(read_u32(entry, 0x10, info.little_endian)?);
        let size = u64::from(read_u32(entry, 0x14, info.little_endian)?);
        Some((name_off, offset, size))
    }
}

fn read_file_range(
    file: &mut std::fs::File,
    file_len: u64,
    offset: u64,
    size: u64,
) -> Option<Vec<u8>> {
    let end = offset.checked_add(size)?;
    if end > file_len {
        return None;
    }
    let len = usize::try_from(size).ok()?;
    file.seek(SeekFrom::Start(offset)).ok()?;
    read_exact_bounded(file, len)
}

fn read_exact_bounded(file: &mut std::fs::File, len: usize) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; len];
    let mut read = 0;
    while read < len {
        match file.read(&mut buf[read..]) {
            Ok(0) => return None,
            Ok(n) => read += n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    Some(buf)
}

fn read_cstr(table: &[u8], offset: usize) -> Option<&str> {
    let slice = table.get(offset..)?;
    let end = slice.iter().position(|&b| b == 0)?;
    std::str::from_utf8(&slice[..end]).ok()
}

fn read_u16(bytes: &[u8], at: usize, little: bool) -> Option<u16> {
    let raw: [u8; 2] = bytes.get(at..at + 2)?.try_into().ok()?;
    Some(if little {
        u16::from_le_bytes(raw)
    } else {
        u16::from_be_bytes(raw)
    })
}

fn read_u32(bytes: &[u8], at: usize, little: bool) -> Option<u32> {
    let raw: [u8; 4] = bytes.get(at..at + 4)?.try_into().ok()?;
    Some(if little {
        u32::from_le_bytes(raw)
    } else {
        u32::from_be_bytes(raw)
    })
}

fn read_u64(bytes: &[u8], at: usize, little: bool) -> Option<u64> {
    let raw: [u8; 8] = bytes.get(at..at + 8)?.try_into().ok()?;
    Some(if little {
        u64::from_le_bytes(raw)
    } else {
        u64::from_be_bytes(raw)
    })
}
