use std::fmt;
use std::sync::Mutex;

use digest_auth::{AuthContext, HttpMethod, WwwAuthenticateHeader};
use spiral_vfs_fuse::{VfsError, VfsResult};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub(crate) struct AuthCredentials {
    pub(crate) username: String,
    pub(crate) password: String,
}

impl fmt::Debug for AuthCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthCredentials")
            .field("username", &self.username)
            .field("password", &"[redacted]")
            .finish()
    }
}

#[derive(Clone)]
enum AuthScheme {
    None,
    Basic,
    Digest(WwwAuthenticateHeader),
}

enum ParsedChallenge {
    Basic { realm: Option<String> },
    Digest(WwwAuthenticateHeader),
}

pub(crate) enum UnauthorizedAction {
    Retry { stale: bool },
    Prompt { realm: Option<String> },
}

struct AuthInner {
    credentials: Option<AuthCredentials>,
    scheme: AuthScheme,
}

/// Thread-safe credential holder that serializes HTTP Digest `nc` increments.
pub(crate) struct AuthState {
    inner: Mutex<AuthInner>,
}

impl AuthState {
    pub(crate) fn with_credentials(credentials: Option<AuthCredentials>) -> Self {
        Self {
            inner: Mutex::new(AuthInner {
                credentials,
                scheme: AuthScheme::None,
            }),
        }
    }

    pub(crate) fn set_credentials(&self, credentials: Option<AuthCredentials>) -> VfsResult<()> {
        self.lock()?.credentials = credentials;
        Ok(())
    }

    pub(crate) fn authorization_header(
        &self,
        method: &str,
        target_uri: &str,
        body: Option<&[u8]>,
    ) -> VfsResult<Option<Zeroizing<String>>> {
        let mut guard = self.lock()?;
        let Some(creds) = guard.credentials.clone() else {
            return Ok(None);
        };
        match &mut guard.scheme {
            AuthScheme::None => Ok(None),
            AuthScheme::Basic => Ok(Some(format_basic_header(&creds.username, &creds.password))),
            AuthScheme::Digest(challenge) => {
                let context = AuthContext::new_with_method(
                    creds.username.as_str(),
                    creds.password.as_str(),
                    target_uri,
                    body,
                    HttpMethod::from(method),
                );
                let header = challenge
                    .respond(&context)
                    .map_err(|err| VfsError::Io(format!("HTTP digest response failed: {err}")))?;
                Ok(Some(Zeroizing::new(header.to_string())))
            }
        }
    }

    pub(crate) fn on_unauthorized(
        &self,
        www_authenticate: &[String],
        auth_retried: bool,
        stale_retried: bool,
    ) -> VfsResult<UnauthorizedAction> {
        let mut guard = self.lock()?;
        let parsed = select_challenge(www_authenticate);
        let (realm, is_stale, challenge_changed) = apply_challenge(&mut guard.scheme, parsed);
        if guard.credentials.is_none() {
            return Ok(UnauthorizedAction::Prompt { realm });
        }
        if is_stale && !stale_retried {
            return Ok(UnauthorizedAction::Retry { stale: true });
        }
        if !auth_retried && challenge_changed {
            return Ok(UnauthorizedAction::Retry { stale: false });
        }
        Ok(UnauthorizedAction::Prompt { realm })
    }

    fn lock(&self) -> VfsResult<std::sync::MutexGuard<'_, AuthInner>> {
        self.inner
            .lock()
            .map_err(|_| VfsError::Io("authentication state lock poisoned".to_owned()))
    }
}

fn apply_challenge(
    slot: &mut AuthScheme,
    parsed: Option<ParsedChallenge>,
) -> (Option<String>, bool, bool) {
    match parsed {
        Some(ParsedChallenge::Digest(digest)) => {
            let realm = (!digest.realm.is_empty()).then(|| digest.realm.clone());
            let stale = digest.stale;
            let changed = match slot {
                AuthScheme::Digest(prev) => {
                    prev.nonce != digest.nonce || prev.realm != digest.realm
                }
                AuthScheme::None | AuthScheme::Basic => true,
            };
            *slot = AuthScheme::Digest(digest);
            (realm, stale, changed)
        }
        Some(ParsedChallenge::Basic { realm }) => {
            let changed = !matches!(slot, AuthScheme::Basic);
            *slot = AuthScheme::Basic;
            (realm, false, changed)
        }
        None => (None, false, false),
    }
}

fn select_challenge(headers: &[String]) -> Option<ParsedChallenge> {
    let mut basic = None;
    for header in headers {
        for raw in split_challenges(header) {
            if starts_with_scheme(raw, "digest")
                && let Ok(parsed) = digest_auth::parse(raw)
            {
                return Some(ParsedChallenge::Digest(parsed));
            }
            if starts_with_scheme(raw, "basic") && basic.is_none() {
                basic = Some(ParsedChallenge::Basic {
                    realm: extract_realm(raw),
                });
            }
        }
    }
    basic
}

fn starts_with_scheme(challenge: &str, scheme: &str) -> bool {
    let trimmed = challenge.trim_start();
    if trimmed.len() < scheme.len() || !trimmed[..scheme.len()].eq_ignore_ascii_case(scheme) {
        return false;
    }
    trimmed[scheme.len()..]
        .bytes()
        .next()
        .is_none_or(|byte| byte.is_ascii_whitespace())
}

fn split_challenges(header: &str) -> Vec<&str> {
    let bytes = header.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut idx = 0;
    let mut in_quotes = false;
    while idx < bytes.len() {
        let byte = bytes[idx];
        if in_quotes {
            if byte == b'\\' && idx + 1 < bytes.len() {
                idx += 2;
                continue;
            }
            if byte == b'"' {
                in_quotes = false;
            }
        } else if byte == b'"' {
            in_quotes = true;
        } else if byte == b',' && next_token_is_scheme(header, idx + 1) {
            let slice = header[start..idx].trim();
            if !slice.is_empty() {
                parts.push(slice);
            }
            start = idx + 1;
        }
        idx += 1;
    }
    let tail = header[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn next_token_is_scheme(header: &str, offset: usize) -> bool {
    let rest = header[offset..].trim_start();
    let token_len = rest
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'-' || *byte == b'_')
        .count();
    if token_len == 0 {
        return false;
    }
    let after = rest[token_len..].trim_start();
    !after.starts_with('=')
}

fn extract_realm(challenge: &str) -> Option<String> {
    let lower = challenge.to_ascii_lowercase();
    let pos = lower.find("realm=")?;
    let rest = challenge[pos + 6..].trim_start();
    if let Some(quoted) = rest.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = quoted.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => {
                    if let Some(escaped) = chars.next() {
                        out.push(escaped);
                    }
                }
                '"' => return (!out.is_empty()).then_some(out),
                other => out.push(other),
            }
        }
        return None;
    }
    let token = rest.split([',', ' ', '\t']).next().unwrap_or_default();
    (!token.is_empty()).then(|| token.to_owned())
}

fn format_basic_header(username: &str, password: &str) -> Zeroizing<String> {
    let combined = Zeroizing::new(format!("{username}:{password}"));
    let encoded = encode_base64(combined.as_bytes());
    Zeroizing::new(format!("Basic {}", encoded.as_str()))
}

fn encode_base64(input: &[u8]) -> Zeroizing<String> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Zeroizing::new(String::with_capacity(input.len().div_ceil(3) * 4));
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_rfc4648_basic_header_and_redacts_debug() {
        let creds = AuthCredentials {
            username: "Aladdin".to_owned(),
            password: "open sesame".to_owned(),
        };
        assert!(!format!("{creds:?}").contains("open sesame"));
        assert_eq!(
            format_basic_header(&creds.username, &creds.password).as_str(),
            "Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ=="
        );
    }

    #[test]
    fn prefers_digest_when_combined_with_basic_challenge() {
        let header = r#"Basic realm="files", Digest realm="files", qop="auth, auth-int", nonce="abc123", algorithm=MD5"#;
        let parts = split_challenges(header);
        assert_eq!(parts.len(), 2);
        assert!(matches!(
            select_challenge(&[header.to_owned()]),
            Some(ParsedChallenge::Digest(_))
        ));
    }
}
