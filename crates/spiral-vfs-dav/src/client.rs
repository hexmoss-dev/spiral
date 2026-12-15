use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use spiral_vfs_fuse::{VfsError, VfsResult};
use tokio::sync::Semaphore;
use ureq::http::{Request, Response};
use ureq::{Agent, Body, Error as UreqError, SendBody};
use url::Url;
use zeroize::Zeroizing;

use crate::auth::{AuthCredentials, AuthState, UnauthorizedAction};
use crate::path::{bare_host, build_request_url, request_target};
use crate::tls::{PinnedCert, build_agent, resolve_redirect, same_origin};

pub const MAX_REDIRECTS: usize = 5;
const MAX_CONCURRENT_REQUESTS: usize = 8;

pub(crate) enum DavError {
    Unauthorized {
        realm: Option<String>,
    },
    TlsCertificate {
        host: String,
        port: u16,
        detail: String,
    },
    Vfs(VfsError),
}

impl DavError {
    pub(crate) fn into_vfs(self) -> VfsError {
        match self {
            Self::Unauthorized { .. } => VfsError::PermissionDenied,
            Self::TlsCertificate { host, port, detail } => VfsError::Io(format!(
                "TLS certificate verification failed for {host}:{port}: {detail}"
            )),
            Self::Vfs(err) => err,
        }
    }
}

impl From<VfsError> for DavError {
    fn from(err: VfsError) -> Self {
        Self::Vfs(err)
    }
}

pub(crate) enum RequestBody {
    Empty,
    Bytes(Vec<u8>),
    File {
        file: File,
        len: u64,
        cancel: Arc<AtomicBool>,
    },
}

struct CancelableFileReader {
    file: File,
    cancel: Arc<AtomicBool>,
}

impl Read for CancelableFileReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "upload canceled",
            ));
        }
        self.file.read(buf)
    }
}

pub(crate) struct RawResponse {
    pub(crate) response: Response<Body>,
    pub(crate) final_url: Url,
}

pub(crate) struct DavClient {
    agent: Agent,
    base_url: Url,
    base_segments: Vec<String>,
    https_only: bool,
    auth: Arc<AuthState>,
    semaphore: Arc<Semaphore>,
}

impl Clone for DavClient {
    fn clone(&self) -> Self {
        Self {
            agent: self.agent.clone(),
            base_url: self.base_url.clone(),
            base_segments: self.base_segments.clone(),
            https_only: self.https_only,
            auth: Arc::clone(&self.auth),
            semaphore: Arc::clone(&self.semaphore),
        }
    }
}

impl DavClient {
    pub(crate) fn build(
        base_url: Url,
        base_segments: Vec<String>,
        https_only: bool,
        credentials: Option<AuthCredentials>,
        pinned: Option<PinnedCert>,
    ) -> VfsResult<Self> {
        let agent = build_agent(https_only, pinned)?;
        Ok(Self {
            agent,
            base_url,
            base_segments,
            https_only,
            auth: Arc::new(AuthState::with_credentials(credentials)),
            semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS)),
        })
    }

    pub(crate) fn with_pinned_cert(&self, pinned: PinnedCert) -> VfsResult<Self> {
        let agent = build_agent(self.https_only, Some(pinned))?;
        Ok(Self {
            agent,
            ..self.clone()
        })
    }

    pub(crate) fn set_credentials(&self, credentials: Option<AuthCredentials>) -> VfsResult<()> {
        self.auth.set_credentials(credentials)
    }

    pub(crate) fn request_url(&self, rel_path: &str, trailing_slash: bool) -> VfsResult<Url> {
        build_request_url(
            &self.base_url,
            &self.base_segments,
            rel_path,
            trailing_slash,
        )
    }

    pub(crate) fn base_host_port(&self) -> (String, u16) {
        let host = self.base_url.host_str().map(bare_host).unwrap_or_default();
        let port = self.base_url.port_or_known_default().unwrap_or(443);
        (host, port)
    }

    pub(crate) async fn run_blocking<T, F>(&self, operation: F) -> Result<T, DavError>
    where
        T: Send + 'static,
        F: FnOnce(&Self) -> Result<T, DavError> + Send + 'static,
    {
        let permit = Arc::clone(&self.semaphore)
            .acquire_owned()
            .await
            .map_err(|_| DavError::Vfs(VfsError::Canceled))?;
        let client = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            operation(&client)
        })
        .await
        .map_err(|err| DavError::Vfs(VfsError::Io(format!("HTTP worker task failed: {err}"))))?
    }

    pub(crate) fn send_blocking(
        &self,
        method: &str,
        initial_url: &Url,
        headers: &[(String, String)],
        mut body: RequestBody,
    ) -> Result<RawResponse, DavError> {
        let mut current_url = initial_url.clone();
        let mut current_method = method.to_owned();
        let mut redirects = 0_usize;
        let mut left_origin = false;
        let mut auth_retried = false;
        let mut stale_retried = false;

        loop {
            left_origin |= !same_origin(initial_url, &current_url);
            let is_same_origin = !left_origin;
            let auth_header = self.build_auth_if_same_origin(
                is_same_origin,
                &current_method,
                &current_url,
                &body,
            )?;
            let response = dispatch_once(
                &self.agent,
                &current_method,
                &current_url,
                headers,
                auth_header.as_ref(),
                &mut body,
            )?;
            let status = response.status().as_u16();
            if is_redirect(status) {
                current_url = step_redirect(
                    &response,
                    status,
                    &current_url,
                    self.https_only,
                    &mut redirects,
                    &mut current_method,
                    &mut body,
                )?;
                auth_retried = false;
                stale_retried = false;
                continue;
            }
            if status == 401 {
                self.step_unauthorized(
                    &response,
                    is_same_origin,
                    &mut auth_retried,
                    &mut stale_retried,
                )?;
                continue;
            }
            return Ok(RawResponse {
                response,
                final_url: current_url,
            });
        }
    }

    fn build_auth_if_same_origin(
        &self,
        is_same_origin: bool,
        method: &str,
        url: &Url,
        body: &RequestBody,
    ) -> Result<Option<Zeroizing<String>>, DavError> {
        if !is_same_origin {
            return Ok(None);
        }
        let target = request_target(url);
        let body_bytes = match body {
            RequestBody::Bytes(bytes) => Some(bytes.as_slice()),
            RequestBody::Empty | RequestBody::File { .. } => None,
        };
        Ok(self
            .auth
            .authorization_header(method, &target, body_bytes)?)
    }

    fn step_unauthorized(
        &self,
        response: &Response<Body>,
        is_same_origin: bool,
        auth_retried: &mut bool,
        stale_retried: &mut bool,
    ) -> Result<(), DavError> {
        if !is_same_origin {
            return Err(DavError::Vfs(VfsError::PermissionDenied));
        }
        let challenges = collect_www_authenticate(response);
        match self
            .auth
            .on_unauthorized(&challenges, *auth_retried, *stale_retried)?
        {
            UnauthorizedAction::Retry { stale } => {
                if stale {
                    *stale_retried = true;
                } else {
                    *auth_retried = true;
                }
                Ok(())
            }
            UnauthorizedAction::Prompt { realm } => Err(DavError::Unauthorized { realm }),
        }
    }
}

fn step_redirect(
    response: &Response<Body>,
    status: u16,
    current_url: &Url,
    https_only: bool,
    redirects: &mut usize,
    method: &mut String,
    body: &mut RequestBody,
) -> Result<Url, DavError> {
    if *redirects >= MAX_REDIRECTS {
        return Err(DavError::Vfs(VfsError::Io(
            "too many HTTP redirects".to_owned(),
        )));
    }
    let location = extract_location(response, status)?;
    let next_url = resolve_redirect(current_url, &location, https_only)?;
    if status == 303 {
        "GET".clone_into(method);
        *body = RequestBody::Empty;
    }
    *redirects += 1;
    Ok(next_url)
}

pub(crate) fn map_http_status(status: u16, context: &str) -> VfsError {
    match status {
        401 | 403 | 423 => VfsError::PermissionDenied,
        404 | 409 | 410 => VfsError::NotFound,
        405 | 501 => VfsError::Unsupported,
        408 | 504 => VfsError::TimedOut,
        412 => VfsError::AlreadyExists,
        413 | 507 => VfsError::NoSpace,
        _ => VfsError::Io(format!("{context}: HTTP {status}")),
    }
}

fn dispatch_once(
    agent: &Agent,
    method: &str,
    url: &Url,
    headers: &[(String, String)],
    auth_header: Option<&Zeroizing<String>>,
    body: &mut RequestBody,
) -> Result<Response<Body>, DavError> {
    let mut builder = Request::builder().method(method).uri(url.as_str());
    for (name, value) in headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    if let Some(value) = auth_header {
        builder = builder.header("Authorization", value.as_str());
    }
    let outcome = match body {
        RequestBody::Empty => {
            let req = builder.body(()).map_err(|err| map_http_build_error(&err))?;
            agent.run(req)
        }
        RequestBody::Bytes(bytes) => {
            let req = builder
                .header("Content-Length", bytes.len().to_string())
                .body(bytes.as_slice())
                .map_err(|err| map_http_build_error(&err))?;
            agent.run(req)
        }
        RequestBody::File { file, len, cancel } => {
            if cancel.load(Ordering::Acquire) {
                return Err(DavError::Vfs(VfsError::Canceled));
            }
            let mut cloned = file
                .try_clone()
                .map_err(|err| DavError::Vfs(VfsError::from_io(&err)))?;
            cloned
                .seek(SeekFrom::Start(0))
                .map_err(|err| DavError::Vfs(VfsError::from_io(&err)))?;
            let reader = CancelableFileReader {
                file: cloned,
                cancel: Arc::clone(cancel),
            };
            let req = builder
                .header("Content-Length", len.to_string())
                .body(SendBody::from_owned_reader(reader))
                .map_err(|err| map_http_build_error(&err))?;
            agent.run(req)
        }
    };
    outcome.map_err(|err| map_transport_error(err, url))
}

fn map_http_build_error(err: &ureq::http::Error) -> DavError {
    DavError::Vfs(VfsError::Io(format!(
        "failed to construct HTTP request: {err}"
    )))
}

fn map_transport_error(err: UreqError, url: &Url) -> DavError {
    match err {
        UreqError::Timeout(_) => DavError::Vfs(VfsError::TimedOut),
        UreqError::Rustls(rustls::Error::InvalidCertificate(cert_err)) => {
            DavError::TlsCertificate {
                host: url.host_str().map(bare_host).unwrap_or_default(),
                port: url.port_or_known_default().unwrap_or(443),
                detail: format!("{cert_err:?}"),
            }
        }
        UreqError::RequireHttpsOnly(_) => DavError::Vfs(VfsError::Io(
            "refused redirect downgrade from HTTPS to HTTP".to_owned(),
        )),
        UreqError::Io(io_err) if io_err.kind() == io::ErrorKind::Interrupted => {
            DavError::Vfs(VfsError::Canceled)
        }
        UreqError::Io(io_err) if io_err.kind() == io::ErrorKind::TimedOut => {
            DavError::Vfs(VfsError::TimedOut)
        }
        other => DavError::Vfs(VfsError::Io(other.to_string())),
    }
}

const fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn extract_location(response: &Response<Body>, status: u16) -> Result<String, DavError> {
    let raw = response.headers().get("location").ok_or_else(|| {
        DavError::Vfs(VfsError::Io(format!(
            "HTTP {status} redirect missing Location header"
        )))
    })?;
    let text = raw.to_str().map_err(|_| {
        DavError::Vfs(VfsError::Io(format!(
            "HTTP {status} redirect Location header is not valid ASCII"
        )))
    })?;
    Ok(text.to_owned())
}

fn collect_www_authenticate(response: &Response<Body>) -> Vec<String> {
    response
        .headers()
        .get_all("www-authenticate")
        .iter()
        .filter_map(|value| value.to_str().ok().map(str::to_owned))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use ureq::unversioned::resolver::DefaultResolver;
    use ureq::unversioned::transport::{Buffers, ConnectionDetails, Connector, TcpConnector};

    use super::*;
    use crate::tls::base_agent_config;

    #[derive(Debug)]
    struct LoopbackHttpsMarkerConnector(TcpConnector);

    #[derive(Debug)]
    struct LoopbackHttpsTransport<T>(T);

    impl<T: ureq::unversioned::transport::Transport> ureq::unversioned::transport::Transport
        for LoopbackHttpsTransport<T>
    {
        fn buffers(&mut self) -> &mut dyn Buffers {
            self.0.buffers()
        }

        fn transmit_output(
            &mut self,
            amount: usize,
            timeout: ureq::unversioned::transport::NextTimeout,
        ) -> Result<(), ureq::Error> {
            self.0.transmit_output(amount, timeout)
        }

        fn await_input(
            &mut self,
            timeout: ureq::unversioned::transport::NextTimeout,
        ) -> Result<bool, ureq::Error> {
            self.0.await_input(timeout)
        }

        fn is_open(&mut self) -> bool {
            self.0.is_open()
        }

        fn is_tls(&self) -> bool {
            true
        }
    }

    impl Connector<()> for LoopbackHttpsMarkerConnector {
        type Out = LoopbackHttpsTransport<<TcpConnector as Connector<()>>::Out>;

        fn connect(
            &self,
            details: &ConnectionDetails<'_>,
            chained: Option<()>,
        ) -> Result<Option<Self::Out>, ureq::Error> {
            Ok(self
                .0
                .connect(details, chained)?
                .map(LoopbackHttpsTransport))
        }
    }

    #[test]
    fn https_only_client_refuses_http_redirect_downgrade_over_tcp() {
        let plain_listener = TcpListener::bind("127.0.0.1:0").expect("bind plain");
        let plain_addr = plain_listener.local_addr().expect("plain addr");
        plain_listener.set_nonblocking(true).expect("nonblocking");
        let plain_hits = Arc::new(AtomicUsize::new(0));
        let plain_hits_ref = Arc::clone(&plain_hits);

        let tls_listener = TcpListener::bind("127.0.0.1:0").expect("bind origin");
        let tls_addr = tls_listener.local_addr().expect("origin addr");
        let server = thread::spawn(move || {
            let (mut stream, _) = tls_listener.accept().expect("accept");
            let mut buf = [0_u8; 1024];
            let _ = stream.read(&mut buf);
            let reply = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://{plain_addr}/downgraded/\r\nContent-Length: 0\r\n\r\n"
            );
            stream.write_all(reply.as_bytes()).expect("write redirect");
            if plain_listener.accept().is_ok() {
                plain_hits_ref.fetch_add(1, Ordering::SeqCst);
            }
        });

        let config = base_agent_config(true);
        let agent = Agent::with_parts(
            config,
            LoopbackHttpsMarkerConnector(TcpConnector::default()),
            DefaultResolver::default(),
        );
        let base_url = Url::parse(&format!("https://{tls_addr}/")).expect("base url");
        let client = DavClient {
            agent,
            base_url: base_url.clone(),
            base_segments: Vec::new(),
            https_only: true,
            auth: Arc::new(AuthState::with_credentials(None)),
            semaphore: Arc::new(Semaphore::new(2)),
        };

        let result = client.send_blocking("PROPFIND", &base_url, &[], RequestBody::Empty);
        let err = match result {
            Ok(_) => panic!("HTTPS to HTTP downgrade must fail"),
            Err(err) => err.into_vfs(),
        };
        assert!(
            err.to_string().contains("downgrade"),
            "unexpected error: {err}"
        );
        server.join().expect("server thread");
        assert_eq!(plain_hits.load(Ordering::SeqCst), 0);
    }
}
