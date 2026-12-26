use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};

use russh::keys::{HashAlg, PublicKey, PublicKeyOrCertificate};
use spiral_vfs_common::{HostKeyStatus, PromptReply, PromptRequest};
use spiral_vfs_fuse::{VfsError, VfsResult};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, warn};

use crate::auth::PromptSink;
use crate::path::glob_match;

const SHA1_BLOCK_LEN: usize = 64;
const SHA1_DIGEST_LEN: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyDecision {
    Trusted,
    Unknown,
    Changed { line: usize },
    Revoked { line: usize },
}

pub struct PendingHostKey {
    pub request: PromptRequest,
    pub reply_tx: oneshot::Sender<bool>,
}

#[derive(Clone)]
pub enum HostKeyPolicy {
    Interactive {
        uri: String,
        host: String,
        port: u16,
        known_hosts_path: Option<PathBuf>,
        prompt_tx: mpsc::Sender<PendingHostKey>,
        accepted: Arc<StdMutex<Option<PublicKey>>>,
        rejection: Arc<StdMutex<Option<VfsError>>>,
    },
    Pinned {
        expected: PublicKey,
        rejection: Arc<StdMutex<Option<VfsError>>>,
    },
}

pub struct InteractiveVerifier {
    pub policy: HostKeyPolicy,
    pub prompt_rx: mpsc::Receiver<PendingHostKey>,
    accepted: Arc<StdMutex<Option<PublicKey>>>,
    rejection: Arc<StdMutex<Option<VfsError>>>,
}

impl InteractiveVerifier {
    pub fn new(uri: String, host: String, port: u16, known_hosts_path: Option<PathBuf>) -> Self {
        let (prompt_tx, prompt_rx) = mpsc::channel(1);
        let accepted = Arc::new(StdMutex::new(None));
        let rejection = Arc::new(StdMutex::new(None));
        let policy = HostKeyPolicy::Interactive {
            uri,
            host,
            port,
            known_hosts_path,
            prompt_tx,
            accepted: Arc::clone(&accepted),
            rejection: Arc::clone(&rejection),
        };
        Self {
            policy,
            prompt_rx,
            accepted,
            rejection,
        }
    }

    pub fn accepted_key(&self) -> Option<PublicKey> {
        self.accepted.lock().ok().and_then(|guard| guard.clone())
    }

    pub fn take_rejection(&self) -> Option<VfsError> {
        self.rejection
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
    }
}

pub struct PinnedVerifier {
    pub policy: HostKeyPolicy,
    rejection: Arc<StdMutex<Option<VfsError>>>,
}

impl PinnedVerifier {
    pub fn new(expected: PublicKey) -> Self {
        let rejection = Arc::new(StdMutex::new(None));
        let policy = HostKeyPolicy::Pinned {
            expected,
            rejection: Arc::clone(&rejection),
        };
        Self { policy, rejection }
    }

    pub fn take_rejection(&self) -> Option<VfsError> {
        self.rejection
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
    }
}

impl HostKeyPolicy {
    pub async fn verify(&self, presented: &PublicKeyOrCertificate) -> bool {
        let key = presented.public_key();
        match self {
            Self::Pinned {
                expected,
                rejection,
            } => {
                if key.key_data() == expected.key_data() {
                    true
                } else {
                    store_rejection(rejection, VfsError::PermissionDenied);
                    false
                }
            }
            Self::Interactive {
                uri,
                host,
                port,
                known_hosts_path,
                prompt_tx,
                accepted,
                rejection,
            } => {
                if let Some(pinned) = accepted.lock().ok().and_then(|guard| guard.clone()) {
                    if key.key_data() == pinned.key_data() {
                        return true;
                    }
                    store_rejection(rejection, VfsError::PermissionDenied);
                    return false;
                }
                let decision =
                    match check_known_hosts_file(known_hosts_path.as_deref(), host, *port, &key) {
                        Ok(decision) => decision,
                        Err(err) => {
                            store_rejection(rejection, err);
                            return false;
                        }
                    };
                evaluate_interactive_decision(
                    decision, uri, host, *port, key, prompt_tx, accepted, rejection,
                )
                .await
            }
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "passes borrowed Interactive policy state without allocating a wrapper struct"
)]
async fn evaluate_interactive_decision(
    decision: HostKeyDecision,
    uri: &str,
    host: &str,
    port: u16,
    key: PublicKey,
    prompt_tx: &mpsc::Sender<PendingHostKey>,
    accepted: &Arc<StdMutex<Option<PublicKey>>>,
    rejection: &Arc<StdMutex<Option<VfsError>>>,
) -> bool {
    match decision {
        HostKeyDecision::Trusted => {
            store_accepted(accepted, key);
            true
        }
        HostKeyDecision::Revoked { line } => {
            warn!(host, port, line, "rejecting revoked SSH host key");
            store_rejection(rejection, VfsError::PermissionDenied);
            false
        }
        HostKeyDecision::Unknown => {
            let Some(request) =
                build_host_key_prompt(uri, host, port, HostKeyStatus::Unknown, &key)
            else {
                store_rejection(
                    rejection,
                    VfsError::Io("failed to encode SSH server host key".into()),
                );
                return false;
            };
            if ask_host_key(prompt_tx, request).await {
                store_accepted(accepted, key);
                true
            } else {
                store_rejection(rejection, VfsError::Canceled);
                false
            }
        }
        HostKeyDecision::Changed { line } => {
            warn!(host, port, line, "SSH host key does not match known_hosts");
            let canceled =
                match build_host_key_prompt(uri, host, port, HostKeyStatus::Changed, &key) {
                    Some(request) => !ask_host_key(prompt_tx, request).await,
                    None => false,
                };
            let err = if canceled {
                VfsError::Canceled
            } else {
                VfsError::PermissionDenied
            };
            store_rejection(rejection, err);
            false
        }
    }
}

async fn ask_host_key(prompt_tx: &mpsc::Sender<PendingHostKey>, request: PromptRequest) -> bool {
    let (reply_tx, reply_rx) = oneshot::channel();
    if prompt_tx
        .send(PendingHostKey { request, reply_tx })
        .await
        .is_err()
    {
        return false;
    }
    reply_rx.await.unwrap_or(false)
}

pub async fn forward_host_key_prompt<P: PromptSink + ?Sized>(
    pending: PendingHostKey,
    prompts: &mut P,
) {
    let accepted = match prompts.prompt(pending.request).await {
        Ok(PromptReply::Accept { .. }) => true,
        Ok(_) => false,
        Err(err) => {
            warn!(%err, "host key prompt failed on bootstrap channel");
            false
        }
    };
    let _ = pending.reply_tx.send(accepted);
}

pub fn build_host_key_prompt(
    uri: &str,
    host: &str,
    port: u16,
    status: HostKeyStatus,
    key: &PublicKey,
) -> Option<PromptRequest> {
    let (algorithm, public_key) = encode_openssh_parts(key)?;
    let sha256_fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
    Some(PromptRequest::HostKey {
        uri: uri.to_owned(),
        host: host.to_owned(),
        port,
        status,
        algorithm,
        public_key,
        sha256_fingerprint,
    })
}

pub fn encode_openssh_parts(key: &PublicKey) -> Option<(String, String)> {
    let encoded = key.to_openssh().ok()?;
    let mut parts = encoded.split_ascii_whitespace();
    let algorithm = parts.next()?.to_owned();
    let blob = parts.next()?.to_owned();
    if algorithm.is_empty() || blob.is_empty() {
        return None;
    }
    Some((algorithm, blob))
}

fn store_accepted(slot: &Arc<StdMutex<Option<PublicKey>>>, key: PublicKey) {
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(key);
    }
}

fn store_rejection(slot: &Arc<StdMutex<Option<VfsError>>>, err: VfsError) {
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(err);
    }
}

/// Bounds SSH `known_hosts` reads while accommodating large host registries.
const MAX_KNOWN_HOSTS_BYTES: u64 = 16 * 1024 * 1024;

pub fn check_known_hosts_file(
    path: Option<&Path>,
    host: &str,
    port: u16,
    presented: &PublicKey,
) -> VfsResult<HostKeyDecision> {
    let Some(known_hosts) = path else {
        return Ok(HostKeyDecision::Unknown);
    };
    let contents =
        match spiral_vfs_common::read_to_string_bounded(known_hosts, MAX_KNOWN_HOSTS_BYTES) {
            Ok(text) => text,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(HostKeyDecision::Unknown),
            Err(err) => return Err(VfsError::from_io(&err)),
        };
    Ok(verify_known_hosts(&contents, host, port, presented))
}

pub fn verify_known_hosts(
    contents: &str,
    host: &str,
    port: u16,
    presented: &PublicKey,
) -> HostKeyDecision {
    let candidates = host_candidates(host, port);
    let mut matched_trusted = false;
    let mut first_mismatch_line = None;

    for (index, raw_line) in contents.lines().enumerate() {
        let line_no = index + 1;
        let Some((revoked, patterns, recorded)) = parse_known_hosts_line(raw_line, line_no) else {
            continue;
        };
        if !candidates
            .iter()
            .any(|candidate| matches_host_pattern_list(patterns, candidate))
        {
            continue;
        }
        let same_key = recorded.key_data() == presented.key_data();
        if revoked {
            if same_key {
                return HostKeyDecision::Revoked { line: line_no };
            }
            continue;
        }
        if same_key {
            matched_trusted = true;
        } else if first_mismatch_line.is_none() {
            first_mismatch_line = Some(line_no);
        }
    }

    if matched_trusted {
        HostKeyDecision::Trusted
    } else if let Some(line) = first_mismatch_line {
        HostKeyDecision::Changed { line }
    } else {
        HostKeyDecision::Unknown
    }
}

fn host_candidates(host: &str, port: u16) -> Vec<String> {
    let lower = host.to_ascii_lowercase();
    if port == 22 {
        vec![format!("[{lower}]:22"), lower]
    } else {
        vec![format!("[{lower}]:{port}")]
    }
}

fn parse_known_hosts_line(raw_line: &str, line_no: usize) -> Option<(bool, &str, PublicKey)> {
    let trimmed = raw_line.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let mut fields = trimmed.split_ascii_whitespace();
    let first = fields.next()?;
    let (revoked, patterns) = if first.starts_with('@') {
        if first == "@revoked" {
            (true, fields.next()?)
        } else {
            return None;
        }
    } else {
        (false, first)
    };
    let key_type = fields.next()?;
    let key_blob = fields.next()?;
    let openssh = format!("{key_type} {key_blob}");
    match PublicKey::from_openssh(&openssh) {
        Ok(key) => Some((revoked, patterns, key)),
        Err(err) => {
            debug!(line = line_no, %err, "skipping malformed known_hosts entry");
            None
        }
    }
}

fn matches_host_pattern_list(pattern_list: &str, candidate: &str) -> bool {
    let mut matched = false;
    for entry in pattern_list.split(',') {
        if entry.is_empty() {
            continue;
        }
        if entry.starts_with("|1|") {
            if matches_hashed_host(entry, candidate) {
                matched = true;
            }
        } else if let Some(negated) = entry.strip_prefix('!') {
            if !negated.is_empty() && glob_match(&negated.to_ascii_lowercase(), candidate) {
                return false;
            }
        } else if glob_match(&entry.to_ascii_lowercase(), candidate) {
            matched = true;
        }
    }
    matched
}

fn matches_hashed_host(entry: &str, candidate: &str) -> bool {
    let mut parts = entry.split('|');
    let (Some(""), Some("1"), Some(salt_b64), Some(hash_b64), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return false;
    };
    let (Some(salt), Some(expected)) = (decode_base64(salt_b64), decode_base64(hash_b64)) else {
        return false;
    };
    if expected.len() != SHA1_DIGEST_LEN {
        return false;
    }
    let computed = hmac_sha1(&salt, candidate.as_bytes());
    let diff = computed
        .iter()
        .zip(expected.iter())
        .fold(0_u8, |acc, (&lhs, &rhs)| acc | (lhs ^ rhs));
    diff == 0
}

pub(crate) fn hmac_sha1(key: &[u8], data: &[u8]) -> [u8; SHA1_DIGEST_LEN] {
    let mut key_block = [0_u8; SHA1_BLOCK_LEN];
    if key.len() > SHA1_BLOCK_LEN {
        key_block[..SHA1_DIGEST_LEN].copy_from_slice(&sha1_digest(key));
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut inner = Vec::with_capacity(SHA1_BLOCK_LEN + data.len());
    inner.extend(key_block.iter().map(|&byte| byte ^ 0x36));
    inner.extend_from_slice(data);
    let inner_hash = sha1_digest(&inner);

    let mut outer = [0_u8; SHA1_BLOCK_LEN + SHA1_DIGEST_LEN];
    for (slot, &byte) in outer[..SHA1_BLOCK_LEN].iter_mut().zip(&key_block) {
        *slot = byte ^ 0x5c;
    }
    outer[SHA1_BLOCK_LEN..].copy_from_slice(&inner_hash);
    sha1_digest(&outer)
}

fn sha1_digest(data: &[u8]) -> [u8; SHA1_DIGEST_LEN] {
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % SHA1_BLOCK_LEN != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut state = [
        0x6745_2301_u32,
        0xEFCD_AB89_u32,
        0x98BA_DCFE_u32,
        0x1032_5476_u32,
        0xC3D2_E1F0_u32,
    ];
    for chunk in padded.as_chunks::<SHA1_BLOCK_LEN>().0 {
        sha1_compress(&mut state, chunk);
    }

    let mut out = [0_u8; SHA1_DIGEST_LEN];
    for (slot, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *slot = word.to_be_bytes();
    }
    out
}

fn sha1_compress(state: &mut [u32; 5], chunk: &[u8; SHA1_BLOCK_LEN]) {
    let mut schedule = [0_u32; 80];
    for (slot, &bytes) in schedule[..16].iter_mut().zip(chunk.as_chunks::<4>().0) {
        *slot = u32::from_be_bytes(bytes);
    }
    for idx in 16..80 {
        schedule[idx] =
            (schedule[idx - 3] ^ schedule[idx - 8] ^ schedule[idx - 14] ^ schedule[idx - 16])
                .rotate_left(1);
    }

    let [mut h0, mut h1, mut h2, mut h3, mut h4] = *state;
    for (idx, &word) in schedule.iter().enumerate() {
        let (mixed, constant) = match idx {
            0..=19 => ((h1 & h2) | ((!h1) & h3), 0x5A82_7999_u32),
            20..=39 => (h1 ^ h2 ^ h3, 0x6ED9_EBA1_u32),
            40..=59 => ((h1 & h2) | (h1 & h3) | (h2 & h3), 0x8F1B_BCDC_u32),
            _ => (h1 ^ h2 ^ h3, 0xCA62_C1D6_u32),
        };
        let next = h0
            .rotate_left(5)
            .wrapping_add(mixed)
            .wrapping_add(h4)
            .wrapping_add(constant)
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

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if bytes.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let mut accum = 0_u32;
    let mut bits = 0_u8;
    let mut saw_padding = false;

    for &byte in bytes {
        if byte == b'=' {
            saw_padding = true;
            continue;
        }
        if saw_padding {
            return None;
        }
        let sextet = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        accum = (accum << 6) | u32::from(sextet);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((accum >> bits) & 0xff).ok()?);
            accum &= (1_u32 << bits) - 1;
        }
    }
    if accum != 0 {
        return None;
    }
    Some(out)
}
