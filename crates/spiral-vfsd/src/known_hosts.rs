use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use spiral_vfs_common::{HostKeyStatus, ensure_private_dir};

use crate::error::VfsdError;

const DEFAULT_SSH_PORT: u16 = 22;
const SALT_LEN: usize = 20;
const SHA1_BLOCK_LEN: usize = 64;
/// Ample for thousands of SSH host entries while bounding malformed files.
pub(crate) const MAX_KNOWN_HOSTS_BYTES: u64 = 4 * 1024 * 1024;
const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
static WRITE_LOCK: Mutex<()> = Mutex::new(());

pub fn default_ssh_dir() -> Result<PathBuf, VfsdError> {
    let home = env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| VfsdError::Io {
            path: PathBuf::from(".ssh"),
            source: io::Error::new(io::ErrorKind::NotFound, "HOME is unset or relative"),
        })?;
    Ok(home.join(".ssh"))
}

pub fn record_accepted_host_key(
    ssh_dir: &Path,
    host: &str,
    port: u16,
    status: HostKeyStatus,
    algorithm: &str,
    public_key: &str,
    expected_fingerprint: &str,
) -> Result<(), VfsdError> {
    if status != HostKeyStatus::Unknown {
        return Err(VfsdError::ChangedHostKey);
    }
    let pattern = format_host_pattern(host, port)?;
    validate_algorithm(algorithm)?;
    let key_bytes = decode_base64_strict(public_key)?;
    verify_sha256_fingerprint(&key_bytes, expected_fingerprint)?;
    let salt = random_salt()?;
    let line = format_hashed_entry(&pattern, &salt, algorithm, public_key);
    append_line_atomic(ssh_dir, &line)
}

pub fn format_host_pattern(host: &str, port: u16) -> Result<String, VfsdError> {
    if port == 0 {
        return Err(VfsdError::InvalidHostKey("port must be non-zero"));
    }
    let bare = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    if bare.is_empty() || !bare.bytes().all(is_valid_host_byte) {
        return Err(VfsdError::InvalidHostKey(
            "host contains forbidden characters",
        ));
    }
    let lower = bare.to_ascii_lowercase();
    if port == DEFAULT_SSH_PORT {
        Ok(lower)
    } else {
        Ok(format!("[{lower}]:{port}"))
    }
}

pub fn format_hashed_entry(
    pattern: &str,
    salt: &[u8; SALT_LEN],
    algorithm: &str,
    public_key: &str,
) -> String {
    let mac = hmac_sha1(salt, pattern.as_bytes());
    let salt_b64 = encode_base64(salt, true);
    let mac_b64 = encode_base64(&mac, true);
    format!("|1|{salt_b64}|{mac_b64} {algorithm} {public_key}\n")
}

pub fn sha256_fingerprint(key_bytes: &[u8]) -> String {
    let digest = Sha256::digest(key_bytes);
    format!("SHA256:{}", encode_base64(&digest, false))
}

fn is_valid_host_byte(byte: u8) -> bool {
    byte.is_ascii_graphic() && !matches!(byte, b',' | b'*' | b'?' | b'!' | b'|' | b'[' | b']')
}

fn validate_algorithm(algorithm: &str) -> Result<(), VfsdError> {
    if algorithm.is_empty()
        || !algorithm.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'@' | b'+')
        })
    {
        return Err(VfsdError::InvalidHostKey("malformed key algorithm"));
    }
    Ok(())
}

fn verify_sha256_fingerprint(key_bytes: &[u8], expected: &str) -> Result<(), VfsdError> {
    let computed = sha256_fingerprint(key_bytes);
    let expected_bytes = expected.as_bytes();
    let computed_bytes = computed.as_bytes();
    if expected_bytes.len() != computed_bytes.len() {
        return Err(VfsdError::InvalidHostKey(
            "public key does not match fingerprint",
        ));
    }
    let diff = expected_bytes
        .iter()
        .zip(computed_bytes)
        .fold(0_u8, |acc, (left, right)| acc | (left ^ right));
    if diff != 0 {
        return Err(VfsdError::InvalidHostKey(
            "public key does not match fingerprint",
        ));
    }
    Ok(())
}

fn random_salt() -> Result<[u8; SALT_LEN], VfsdError> {
    let path = Path::new("/dev/urandom");
    let mut file = File::open(path).map_err(|source| VfsdError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut salt = [0_u8; SALT_LEN];
    file.read_exact(&mut salt).map_err(|source| VfsdError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(salt)
}

fn ensure_ssh_dir(ssh_dir: &Path) -> Result<(), VfsdError> {
    match fs::symlink_metadata(ssh_dir) {
        Ok(meta) if meta.file_type().is_dir() => Ok(()),
        Ok(_) => Err(VfsdError::Io {
            path: ssh_dir.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::InvalidInput,
                ".ssh path is not a real directory",
            ),
        }),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            ensure_private_dir(ssh_dir).map_err(|source| VfsdError::Io {
                path: ssh_dir.to_path_buf(),
                source,
            })
        }
        Err(source) => Err(VfsdError::Io {
            path: ssh_dir.to_path_buf(),
            source,
        }),
    }
}

fn read_existing_known_hosts(path: &Path) -> Result<Vec<u8>, VfsdError> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(VfsdError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let meta = file.metadata().map_err(|source| VfsdError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if !meta.file_type().is_file() {
        return Err(VfsdError::Io {
            path: path.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::InvalidInput,
                "known_hosts is not a regular file",
            ),
        });
    }
    if meta.len() > MAX_KNOWN_HOSTS_BYTES {
        return Err(VfsdError::Io {
            path: path.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::InvalidData,
                format!("known_hosts exceeds {MAX_KNOWN_HOSTS_BYTES} bytes"),
            ),
        });
    }
    let mut existing = Vec::new();
    file.take(MAX_KNOWN_HOSTS_BYTES.saturating_add(1))
        .read_to_end(&mut existing)
        .map_err(|source| VfsdError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if u64::try_from(existing.len()).unwrap_or(u64::MAX) > MAX_KNOWN_HOSTS_BYTES {
        return Err(VfsdError::Io {
            path: path.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::InvalidData,
                format!("known_hosts exceeds {MAX_KNOWN_HOSTS_BYTES} bytes"),
            ),
        });
    }
    Ok(existing)
}

fn append_line_atomic(ssh_dir: &Path, line: &str) -> Result<(), VfsdError> {
    let _write_guard = WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    ensure_ssh_dir(ssh_dir)?;
    let target = ssh_dir.join("known_hosts");
    let mut content = read_existing_known_hosts(&target)?;
    if !content.is_empty() && !content.ends_with(b"\n") {
        content.push(b'\n');
    }
    content.extend_from_slice(line.as_bytes());
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp_path = ssh_dir.join(format!(".known_hosts.tmp-{}-{seq}", std::process::id()));
    let write_outcome = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(0o600)
            .open(&temp_path)?;
        file.write_all(&content)?;
        file.sync_all()?;
        fs::rename(&temp_path, &target)
    })();
    if let Err(source) = write_outcome {
        let _ = fs::remove_file(&temp_path);
        return Err(VfsdError::Io {
            path: target,
            source,
        });
    }
    Ok(())
}

pub fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    let mut key_block = [0_u8; SHA1_BLOCK_LEN];
    if key.len() > SHA1_BLOCK_LEN {
        key_block[..20].copy_from_slice(&sha1_digest(key));
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(SHA1_BLOCK_LEN + message.len());
    let mut outer = [0_u8; SHA1_BLOCK_LEN + 20];
    for (index, byte) in key_block.into_iter().enumerate() {
        inner.push(byte ^ 0x36);
        outer[index] = byte ^ 0x5c;
    }
    inner.extend_from_slice(message);
    let inner_hash = sha1_digest(&inner);
    outer[SHA1_BLOCK_LEN..].copy_from_slice(&inner_hash);
    sha1_digest(&outer)
}

fn sha1_digest(input: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];
    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(input.len() + 9 + SHA1_BLOCK_LEN);
    padded.extend_from_slice(input);
    padded.push(0x80);
    while padded.len() % SHA1_BLOCK_LEN != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in padded.as_chunks::<SHA1_BLOCK_LEN>().0 {
        sha1_compress(&mut state, chunk);
    }
    let mut out = [0_u8; 20];
    for (slot, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *slot = word.to_be_bytes();
    }
    out
}

fn sha1_compress(state: &mut [u32; 5], block: &[u8; SHA1_BLOCK_LEN]) {
    let mut words = [0_u32; 80];
    for (word, &raw) in words[..16].iter_mut().zip(block.as_chunks::<4>().0) {
        *word = u32::from_be_bytes(raw);
    }
    for index in 16..80 {
        words[index] =
            (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                .rotate_left(1);
    }
    let [mut h0, mut h1, mut h2, mut h3, mut h4] = *state;
    for (index, &word) in words.iter().enumerate() {
        let (mixed, round_key) = match index {
            0..=19 => ((h1 & h2) | ((!h1) & h3), 0x5a82_7999_u32),
            20..=39 => (h1 ^ h2 ^ h3, 0x6ed9_eba1_u32),
            40..=59 => ((h1 & h2) | (h1 & h3) | (h2 & h3), 0x8f1b_bcdc_u32),
            _ => (h1 ^ h2 ^ h3, 0xca62_c1d6_u32),
        };
        let next = h0
            .rotate_left(5)
            .wrapping_add(mixed)
            .wrapping_add(h4)
            .wrapping_add(round_key)
            .wrapping_add(word);
        h4 = h3;
        h3 = h2;
        h2 = h1.rotate_left(30);
        h1 = h0;
        h0 = next;
    }
    for (slot, delta) in state.iter_mut().zip([h0, h1, h2, h3, h4]) {
        *slot = slot.wrapping_add(delta);
    }
}

fn encode_base64(bytes: &[u8], pad: bool) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = usize::from(chunk[0]);
        let b1 = usize::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = usize::from(chunk.get(2).copied().unwrap_or(0));
        out.push(B64_ALPHABET[b0 >> 2] as char);
        out.push(B64_ALPHABET[((b0 & 0x03) << 4) | (b1 >> 4)] as char);
        if chunk.len() > 1 {
            out.push(B64_ALPHABET[((b1 & 0x0f) << 2) | (b2 >> 6)] as char);
        } else if pad {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_ALPHABET[b2 & 0x3f] as char);
        } else if pad {
            out.push('=');
        }
    }
    out
}

fn decode_base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_base64_strict(input: &str) -> Result<Vec<u8>, VfsdError> {
    let raw = input.as_bytes();
    if raw.is_empty() || !raw.len().is_multiple_of(4) {
        return Err(VfsdError::InvalidHostKey(
            "public key is not valid padded base64",
        ));
    }
    let mut out = Vec::with_capacity((raw.len() / 4) * 3);
    let chunk_count = raw.len() / 4;
    for (idx, &chunk) in raw.as_chunks::<4>().0.iter().enumerate() {
        let is_last = idx + 1 == chunk_count;
        decode_base64_quad(chunk, is_last, &mut out)?;
    }
    Ok(out)
}

fn decode_base64_quad(chunk: [u8; 4], is_last: bool, out: &mut Vec<u8>) -> Result<(), VfsdError> {
    let err = || VfsdError::InvalidHostKey("public key contains invalid base64 characters");
    let v0 = decode_base64_value(chunk[0]).ok_or_else(err)?;
    let v1 = decode_base64_value(chunk[1]).ok_or_else(err)?;
    match (chunk[2], chunk[3]) {
        (b'=', b'=') if is_last && v1.trailing_zeros() >= 4 => {
            out.push((v0 << 2) | (v1 >> 4));
            Ok(())
        }
        (c2, b'=') if is_last => {
            let v2 = decode_base64_value(c2).ok_or_else(err)?;
            if v2.trailing_zeros() < 2 {
                return Err(err());
            }
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
            Ok(())
        }
        (c2, c3) => {
            let v2 = decode_base64_value(c2).ok_or_else(err)?;
            let v3 = decode_base64_value(c3).ok_or_else(err)?;
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
            out.push((v2 << 6) | v3);
            Ok(())
        }
    }
}
