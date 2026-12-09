use std::fmt;
use std::future::Future;

use spiral_vfs_common::{AuthScope, Credentials, PromptReply, PromptRequest, RemoteUri};
use spiral_vfs_fuse::{PromptChannel, VfsError, VfsResult, WorkerError};
use tracing::debug;
use zeroize::{Zeroize, ZeroizeOnDrop};

pub const MAX_AUTH_ATTEMPTS: usize = 3;
pub const GUEST_USERNAME: &str = "Guest";

#[derive(Clone, Default, Zeroize, ZeroizeOnDrop)]
pub struct SecretCredentials {
    pub username: String,
    pub domain: String,
    pub password: String,
    pub anonymous: bool,
    pub use_guest_name: bool,
}

impl SecretCredentials {
    pub fn from_ipc(mut creds: Credentials) -> Self {
        if creds.anonymous {
            return Self::anonymous_null();
        }
        Self {
            username: std::mem::take(&mut creds.username),
            domain: std::mem::take(&mut creds.domain),
            password: std::mem::take(&mut creds.password),
            anonymous: false,
            use_guest_name: false,
        }
    }

    pub fn anonymous_null() -> Self {
        Self {
            username: String::new(),
            domain: String::new(),
            password: String::new(),
            anonymous: true,
            use_guest_name: false,
        }
    }

    pub fn anonymous_guest() -> Self {
        Self {
            username: String::new(),
            domain: String::new(),
            password: String::new(),
            anonymous: true,
            use_guest_name: true,
        }
    }

    pub fn wire_fields(&self) -> (&str, &str, &str) {
        if self.anonymous {
            let user = if self.use_guest_name {
                GUEST_USERNAME
            } else {
                ""
            };
            return (user, "", "");
        }
        (&self.username, &self.password, &self.domain)
    }

    fn from_reply(mut reply: PromptReply) -> VfsResult<Self> {
        match &mut reply {
            PromptReply::Credentials {
                username,
                domain,
                password,
                anonymous,
                ..
            } => {
                if *anonymous {
                    Ok(Self::anonymous_null())
                } else {
                    Ok(Self {
                        username: std::mem::take(username),
                        domain: std::mem::take(domain),
                        password: std::mem::take(password),
                        anonymous: false,
                        use_guest_name: false,
                    })
                }
            }
            PromptReply::Cancel => Err(VfsError::Canceled),
            PromptReply::Accept { .. } | PromptReply::Retry => Err(VfsError::InvalidInput(
                "unexpected prompt reply for SMB credentials".to_owned(),
            )),
        }
    }
}

impl fmt::Debug for SecretCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretCredentials")
            .field("username", &self.username)
            .field("domain", &self.domain)
            .field("password", &"[redacted]")
            .field("anonymous", &self.anonymous)
            .field("use_guest_name", &self.use_guest_name)
            .finish()
    }
}

pub trait PromptSource {
    fn request_credentials(
        &mut self,
        request: PromptRequest,
    ) -> impl Future<Output = Result<PromptReply, WorkerError>> + Send;
}

impl PromptSource for PromptChannel {
    fn request_credentials(
        &mut self,
        request: PromptRequest,
    ) -> impl Future<Output = Result<PromptReply, WorkerError>> + Send {
        self.prompt(request)
    }
}

/// Prompts before dialing when credentials are absent, retrying authentication refusals up to `MAX_AUTH_ATTEMPTS`.
pub async fn authenticate_with_prompts<P, T, F, Fut>(
    uri: &RemoteUri,
    initial: Option<Credentials>,
    prompts: &mut P,
    mut attempt_connect: F,
) -> VfsResult<(T, SecretCredentials)>
where
    P: PromptSource,
    F: FnMut(SecretCredentials) -> Fut,
    Fut: Future<Output = Result<T, crate::error::DialError>>,
{
    let mut last_username = uri.username().unwrap_or_default().to_owned();
    let mut last_domain = String::new();
    let mut current = if let Some(creds) = initial {
        let secret = SecretCredentials::from_ipc(creds);
        secret.username.clone_into(&mut last_username);
        secret.domain.clone_into(&mut last_domain);
        secret
    } else {
        let message = format!("Enter SMB credentials for {}", uri.host());
        prompt_credentials(prompts, uri, message, &last_username, &last_domain).await?
    };

    for attempt in 1..=MAX_AUTH_ATTEMPTS {
        let outcome = try_credentials(&current, &mut attempt_connect).await;
        match outcome {
            Ok((connected, effective)) => return Ok((connected, effective)),
            Err(crate::error::DialError::Auth(reason)) if attempt < MAX_AUTH_ATTEMPTS => {
                debug!(%reason, host = uri.host(), attempt, "SMB authentication rejected");
                if !current.anonymous {
                    current.username.clone_into(&mut last_username);
                    current.domain.clone_into(&mut last_domain);
                }
                let message = format!("Authentication failed for {}; try again", uri.host());
                current =
                    prompt_credentials(prompts, uri, message, &last_username, &last_domain).await?;
            }
            Err(err) => return Err(err.into_vfs()),
        }
    }
    Err(VfsError::PermissionDenied)
}

async fn prompt_credentials<P: PromptSource>(
    prompts: &mut P,
    uri: &RemoteUri,
    message: String,
    username: &str,
    domain: &str,
) -> VfsResult<SecretCredentials> {
    let prompt = PromptRequest::Credentials {
        uri: uri.as_str().to_owned(),
        message,
        username: username.to_owned(),
        domain: domain.to_owned(),
        allow_anonymous: true,
        show_domain: true,
        default_scope: AuthScope::Forget,
    };
    let reply = prompts
        .request_credentials(prompt)
        .await
        .map_err(|err| VfsError::Io(err.to_string()))?;
    SecretCredentials::from_reply(reply)
}

async fn try_credentials<T, F, Fut>(
    creds: &SecretCredentials,
    attempt_connect: &mut F,
) -> Result<(T, SecretCredentials), crate::error::DialError>
where
    F: FnMut(SecretCredentials) -> Fut,
    Fut: Future<Output = Result<T, crate::error::DialError>>,
{
    match attempt_connect(creds.clone()).await {
        Ok(connected) => Ok((connected, creds.clone())),
        Err(crate::error::DialError::Auth(_)) if creds.anonymous && !creds.use_guest_name => {
            let guest = SecretCredentials::anonymous_guest();
            let connected = attempt_connect(guest.clone()).await?;
            Ok((connected, guest))
        }
        Err(err) => Err(err),
    }
}
