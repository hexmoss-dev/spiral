use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use bytes::Bytes;
use digest_auth::{AuthContext, AuthorizationHeader, HttpMethod};
use percent_encoding::percent_decode_str;
use spiral_vfs_common::{
    AuthScope, BootstrapPayload, Credentials, PromptReply, PromptRequest, RemoteUri,
    SupervisorToWorker, WorkerMode, encode_frame,
};
use spiral_vfs_dav::{DavBackend, DavFactory, MAX_AUTH_PROMPTS, resolve_redirect};
use spiral_vfs_fuse::{
    BackendCapabilities, ConnectRequest, NodeKind, OpenHandle, SandboxProfile, SetAttr,
    SpoolConfig, VfsBackend, VfsError, WorkerError, run_worker_with_stream,
};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;
use url::Url;

#[derive(Clone, Debug)]
struct RecordedRequest {
    method: String,
    target: String,
    headers: HashMap<String, Vec<String>>,
    body: Vec<u8>,
}

impl RecordedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .and_then(|vals| vals.first())
            .map(String::as_str)
    }

    fn header_count(&self, name: &str) -> usize {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map_or(0, Vec::len)
    }
}

struct MockResponse {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl MockResponse {
    fn empty(status: u16, reason: &'static str) -> Self {
        Self {
            status,
            reason,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn with_body(status: u16, reason: &'static str, content_type: &str, body: Vec<u8>) -> Self {
        Self {
            status,
            reason,
            headers: vec![("Content-Type".to_owned(), content_type.to_owned())],
            body,
        }
    }

    fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_owned(), value.into()));
        self
    }
}

type Handler = Arc<dyn Fn(&RecordedRequest) -> MockResponse + Send + Sync>;

struct MockServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    recorded: Arc<Mutex<Vec<RecordedRequest>>>,
    thread: Option<JoinHandle<()>>,
}

impl MockServer {
    fn start(handler: impl Fn(&RecordedRequest) -> MockResponse + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        listener.set_nonblocking(true).expect("nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_ref = Arc::clone(&stop);
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let recorded_ref = Arc::clone(&recorded);
        let handler: Handler = Arc::new(handler);

        let thread = thread::spawn(move || {
            while !stop_ref.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = serve_connection(stream, &handler, &recorded_ref);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(std::time::Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            stop,
            recorded,
            thread: Some(thread),
        }
    }

    fn dav_uri(&self, path: &str) -> RemoteUri {
        RemoteUri::parse(&format!("dav://{}{path}", self.addr)).expect("valid dav uri")
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.recorded.lock().expect("lock recorded").clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn serve_connection(
    mut stream: TcpStream,
    handler: &Handler,
    recorded: &Mutex<Vec<RecordedRequest>>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    let mut parts = request_line.trim_end().split_ascii_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let target = parts.next().unwrap_or_default().to_owned();
    let mut headers: HashMap<String, Vec<String>> = HashMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.trim_end_matches(['\r', '\n']).split_once(':') {
            headers
                .entry(name.trim().to_ascii_lowercase())
                .or_default()
                .push(value.trim().to_owned());
        }
    }
    let content_len = headers
        .get("content-length")
        .and_then(|vals| vals.first())
        .and_then(|text| text.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0_u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body)?;
    }
    let req = RecordedRequest {
        method,
        target,
        headers,
        body,
    };
    recorded.lock().expect("lock recorded").push(req.clone());
    let resp = handler(&req);
    write!(
        stream,
        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        resp.status,
        resp.reason,
        resp.body.len()
    )?;
    for (name, value) in resp.headers {
        write!(stream, "{name}: {value}\r\n")?;
    }
    write!(stream, "\r\n")?;
    stream.write_all(&resp.body)?;
    stream.flush()
}

fn connect_request(
    uri: RemoteUri,
    spool: &TempDir,
    credentials: Option<Credentials>,
) -> ConnectRequest {
    ConnectRequest {
        uri,
        credentials,
        options: BTreeMap::new(),
        spool_dir: Some(spool.path().to_path_buf()),
        resolved_addrs: Vec::new(),
    }
}

fn multistatus_dir(href: &str, extra_props: &str, children_xml: &str) -> MockResponse {
    let xml = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>{href}</D:href>
    <D:propstat>
      <D:prop>
        <D:resourcetype><D:collection/></D:resourcetype>
        <D:getlastmodified>Sun, 06 Nov 1994 08:49:37 GMT</D:getlastmodified>
        {extra_props}
      </D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
  {children_xml}
</D:multistatus>"#
    );
    MockResponse::with_body(
        207,
        "Multi-Status",
        "application/xml; charset=utf-8",
        xml.into_bytes(),
    )
}

fn multistatus_file(href: &str, len: usize) -> MockResponse {
    let xml = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:">
  <d:response>
    <d:href>{href}</d:href>
    <d:propstat>
      <d:prop>
        <d:resourcetype/>
        <d:getcontentlength>{len}</d:getcontentlength>
        <d:getlastmodified>Sun, 06 Nov 1994 08:49:37 GMT</d:getlastmodified>
        <d:creationdate>1994-11-06T08:49:37Z</d:creationdate>
      </d:prop>
      <d:status>HTTP/1.1 200 OK</d:status>
    </d:propstat>
  </d:response>
</d:multistatus>"#
    );
    MockResponse::with_body(
        207,
        "Multi-Status",
        "application/xml; charset=utf-8",
        xml.into_bytes(),
    )
}

#[derive(Default)]
struct MemoryDav {
    dirs: Vec<String>,
    files: HashMap<String, Vec<u8>>,
    fail_put_status: Option<(u16, &'static str)>,
}

impl MemoryDav {
    fn seeded() -> Arc<Mutex<Self>> {
        let mut state = Self::default();
        state.dirs.push("/".to_owned());
        Arc::new(Mutex::new(state))
    }

    fn decode_path(target: &str) -> String {
        let raw = target.split(['?', '#']).next().unwrap_or("/");
        let trimmed = raw.trim_end_matches('/');
        if trimmed.is_empty() {
            return "/".to_owned();
        }
        percent_decode_str(trimmed).decode_utf8_lossy().into_owned()
    }

    fn handle(&mut self, req: &RecordedRequest) -> MockResponse {
        let path = Self::decode_path(&req.target);
        match req.method.as_str() {
            "PROPFIND" => self.handle_propfind(&path, req.header("depth").unwrap_or("0")),
            "GET" => self.handle_get(&path, req.header("range")),
            "PUT" => self.handle_put(&path, &req.body),
            "MKCOL" => self.handle_mkcol(&path),
            "DELETE" => self.handle_delete(&path),
            "MOVE" => self.handle_move_or_copy(&path, req, true),
            "COPY" => self.handle_move_or_copy(&path, req, false),
            _ => MockResponse::empty(405, "Method Not Allowed"),
        }
    }

    fn handle_propfind(&self, path: &str, depth: &str) -> MockResponse {
        if let Some(data) = self.files.get(path) {
            return multistatus_file(path, data.len());
        }
        if !self.dirs.iter().any(|dir| dir == path) {
            return MockResponse::empty(404, "Not Found");
        }
        let self_href = if path == "/" {
            "/".to_owned()
        } else {
            format!("{path}/")
        };
        if depth == "0" {
            return multistatus_dir(&self_href, "", "");
        }
        let mut children = String::new();
        let prefix = if path == "/" {
            "/".to_owned()
        } else {
            format!("{path}/")
        };
        for dir in &self.dirs {
            if let Some(rest) = dir.strip_prefix(&prefix)
                && !rest.is_empty()
                && !rest.contains('/')
            {
                let _ = write!(
                    children,
                    "<D:response><D:href>{dir}/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
                );
            }
        }
        for (file, data) in &self.files {
            if let Some(rest) = file.strip_prefix(&prefix)
                && !rest.contains('/')
            {
                let _ = write!(
                    children,
                    "<D:response><D:href>{file}</D:href><D:propstat><D:prop><D:resourcetype/><D:getcontentlength>{}</D:getcontentlength></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
                    data.len()
                );
            }
        }
        multistatus_dir(&self_href, "", &children)
    }

    fn handle_get(&self, path: &str, range: Option<&str>) -> MockResponse {
        let Some(data) = self.files.get(path) else {
            return MockResponse::empty(404, "Not Found");
        };
        let Some(spec) = range.and_then(|val| val.strip_prefix("bytes=")) else {
            return MockResponse::with_body(200, "OK", "application/octet-stream", data.clone());
        };
        let (start_s, end_s) = spec.split_once('-').unwrap_or(("0", ""));
        let start = start_s.parse::<usize>().unwrap_or(0);
        if start >= data.len() {
            return MockResponse::empty(416, "Range Not Satisfiable")
                .header("Content-Range", format!("bytes */{}", data.len()));
        }
        let end = end_s
            .parse::<usize>()
            .unwrap_or(data.len() - 1)
            .min(data.len() - 1);
        MockResponse::with_body(
            206,
            "Partial Content",
            "application/octet-stream",
            data[start..=end].to_vec(),
        )
        .header(
            "Content-Range",
            format!("bytes {start}-{end}/{}", data.len()),
        )
    }

    fn handle_put(&mut self, path: &str, body: &[u8]) -> MockResponse {
        if let Some((status, reason)) = self.fail_put_status {
            return MockResponse::empty(status, reason);
        }
        self.files.insert(path.to_owned(), body.to_vec());
        MockResponse::empty(201, "Created")
    }

    fn handle_mkcol(&mut self, path: &str) -> MockResponse {
        if self.dirs.iter().any(|dir| dir == path) || self.files.contains_key(path) {
            return MockResponse::empty(405, "Method Not Allowed");
        }
        self.dirs.push(path.to_owned());
        MockResponse::empty(201, "Created")
    }

    fn handle_delete(&mut self, path: &str) -> MockResponse {
        if self.files.remove(path).is_some() {
            return MockResponse::empty(204, "No Content");
        }
        let before = self.dirs.len();
        let prefix = format!("{path}/");
        self.dirs
            .retain(|dir| dir != path && !dir.starts_with(&prefix));
        self.files.retain(|file, _| !file.starts_with(&prefix));
        if self.dirs.len() < before {
            MockResponse::empty(204, "No Content")
        } else {
            MockResponse::empty(404, "Not Found")
        }
    }

    fn handle_move_or_copy(
        &mut self,
        path: &str,
        req: &RecordedRequest,
        remove_source: bool,
    ) -> MockResponse {
        let Some(dest_header) = req.header("destination") else {
            return MockResponse::empty(400, "Bad Request");
        };
        let dest_url = Url::parse(dest_header).expect("absolute destination url");
        let dest = Self::decode_path(dest_url.path());
        let overwrite = req.header("overwrite") != Some("F");
        let dest_exists = self.files.contains_key(&dest) || self.dirs.iter().any(|d| d == &dest);
        if dest_exists && !overwrite {
            return MockResponse::empty(412, "Precondition Failed");
        }
        let Some(data) = self.files.get(path).cloned() else {
            return MockResponse::empty(404, "Not Found");
        };
        if remove_source {
            self.files.remove(path);
        }
        self.files.insert(dest, data);
        MockResponse::empty(if dest_exists { 204 } else { 201 }, "OK")
    }
}

async fn connect_anonymous(server: &MockServer, path: &str, spool: &TempDir) -> DavBackend {
    DavBackend::connect_with_prompt(
        connect_request(server.dav_uri(path), spool, None),
        |_| async { panic!("unexpected prompt") },
    )
    .await
    .expect("anonymous connect")
}

#[tokio::test]
async fn propfind_parses_varied_prefixes_filters_self_and_strips_traversal() {
    let server = MockServer::start(|req| {
        assert_eq!(req.method, "PROPFIND");
        let depth = req.header("depth").unwrap_or("0");
        if depth == "0" {
            return multistatus_dir("/docs", "", "");
        }
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<multistatus xmlns="DAV:" xmlns:D="DAV:" xmlns:d="DAV:">
  <D:response>
    <D:href>/docs/</D:href>
    <D:propstat>
      <D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
  <d:response>
    <d:href>/docs/docs</d:href>
    <d:propstat>
      <d:prop><d:resourcetype/><d:getcontentlength>12</d:getcontentlength></d:prop>
      <d:status>HTTP/1.1 200 OK</d:status>
    </d:propstat>
  </d:response>
  <response>
    <href>/docs/hello%20world%20%C3%A9.txt</href>
    <propstat>
      <prop><resourcetype/><getcontentlength>7</getcontentlength></prop>
      <status>HTTP/1.1 200 OK</status>
    </propstat>
  </response>
  <D:response>
    <D:href>/docs/../evil</D:href>
    <D:propstat>
      <D:prop><D:resourcetype/><D:getcontentlength>99</D:getcontentlength></D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
  <D:response>
    <D:href>/docs/..%2Fevil</D:href>
    <D:propstat>
      <D:prop><D:resourcetype/><D:getcontentlength>99</D:getcontentlength></D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
  <D:response>
    <D:href>http://foreign.example/docs/spoof.txt</D:href>
    <D:propstat>
      <D:prop><D:resourcetype/><D:getcontentlength>5</D:getcontentlength></D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
</multistatus>"#;
        MockResponse::with_body(
            207,
            "Multi-Status",
            "application/xml",
            xml.as_bytes().to_vec(),
        )
    });
    let spool = TempDir::new().expect("spool dir");
    let backend = connect_anonymous(&server, "/docs", &spool).await;
    let mut entries = backend.readdir(&backend.root_id()).await.expect("readdir");
    entries.sort_by(|left, right| left.name.cmp(&right.name));
    let summary: Vec<(String, NodeKind, u64)> = entries
        .into_iter()
        .map(|entry| (entry.name, entry.attr.kind, entry.attr.size))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("docs".to_owned(), NodeKind::File, 12),
            ("hello world é.txt".to_owned(), NodeKind::File, 7),
        ]
    );
}

#[tokio::test]
async fn propfind_rejects_response_exceeding_byte_cap() {
    let server = MockServer::start(|req| {
        if req.header("depth") == Some("0") {
            return multistatus_dir("/", "", "");
        }
        let padding = "x".repeat(1024);
        multistatus_dir("/", &format!("<!-- {padding} -->"), "")
    });
    let spool = TempDir::new().expect("spool dir");
    let backend = connect_anonymous(&server, "/", &spool)
        .await
        .with_propfind_limit(256);
    let err = backend
        .readdir(&backend.root_id())
        .await
        .expect_err("oversized body rejected");
    assert!(matches!(err, VfsError::Io(ref msg) if msg.contains("256")));
}

#[tokio::test]
async fn basic_auth_retries_401_and_caps_prompts() {
    let server = MockServer::start(|req| {
        if req.header("authorization") == Some("Basic YWxpY2U6c2VjcmV0") {
            multistatus_dir("/", "", "")
        } else {
            MockResponse::empty(401, "Unauthorized")
                .header("WWW-Authenticate", r#"Basic realm="vault""#)
        }
    });
    let spool = TempDir::new().expect("spool dir");
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_ref = Arc::clone(&attempts);
    let backend = DavBackend::connect_with_prompt(
        connect_request(server.dav_uri("/"), &spool, None),
        move |prompt| {
            let count = attempts_ref.fetch_add(1, Ordering::SeqCst);
            async move {
                assert!(matches!(
                    prompt,
                    PromptRequest::Credentials { ref message, .. } if message.contains("vault")
                ));
                let password = if count == 0 { "wrong" } else { "secret" };
                Ok(PromptReply::Credentials {
                    username: "alice".to_owned(),
                    domain: String::new(),
                    password: password.to_owned(),
                    anonymous: false,
                    scope: AuthScope::Forget,
                })
            }
        },
    )
    .await
    .expect("basic auth succeeded on second prompt");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert!(backend.readdir(&backend.root_id()).await.is_ok());

    let bad_attempts = Arc::new(AtomicUsize::new(0));
    let bad_ref = Arc::clone(&bad_attempts);
    let err = DavBackend::connect_with_prompt(
        connect_request(server.dav_uri("/"), &spool, None),
        move |_| {
            bad_ref.fetch_add(1, Ordering::SeqCst);
            async {
                Ok(PromptReply::Credentials {
                    username: "alice".to_owned(),
                    domain: String::new(),
                    password: "wrong".to_owned(),
                    anonymous: false,
                    scope: AuthScope::Forget,
                })
            }
        },
    )
    .await
    .err()
    .expect("exhausted prompts must fail");
    assert_eq!(err, VfsError::PermissionDenied);
    assert_eq!(bad_attempts.load(Ordering::SeqCst), MAX_AUTH_PROMPTS);
}

#[tokio::test]
async fn digest_auth_retries_401_and_tracks_nonce_count() {
    let seen_nc = Arc::new(Mutex::new(Vec::new()));
    let seen_nc_ref = Arc::clone(&seen_nc);
    let nonce = "dcd98b7102dd2f0e8b11d0f600bfb0c093";
    let challenge = format!(
        r#"Digest realm="dav-realm", qop="auth", nonce="{nonce}", opaque="5ccc069c403ebaf9f0171e9517f40e41", algorithm=SHA-256"#
    );
    let server = MockServer::start(move |req| {
        if let Some(raw_auth) = req.header("authorization")
            && let Ok(parsed) = AuthorizationHeader::parse(raw_auth)
        {
            let mut expected = parsed.clone();
            let ctx = AuthContext::new_with_method(
                "bob",
                "hunter2",
                req.target.as_str(),
                None::<&[u8]>,
                HttpMethod::from(req.method.as_str()),
            );
            expected.digest(&ctx);
            if parsed.nonce == nonce && parsed.response == expected.response {
                seen_nc_ref.lock().expect("nc lock").push(parsed.nc);
                return multistatus_dir("/", "", "");
            }
        }
        MockResponse::empty(401, "Unauthorized").header("WWW-Authenticate", challenge.clone())
    });
    let spool = TempDir::new().expect("spool dir");
    let creds = Credentials {
        username: "bob".to_owned(),
        domain: String::new(),
        password: "hunter2".to_owned(),
        anonymous: false,
    };
    let backend = DavBackend::connect_with_prompt(
        connect_request(server.dav_uri("/"), &spool, Some(creds)),
        |_| async { panic!("supplied digest credentials should not prompt") },
    )
    .await
    .expect("digest connect");
    backend
        .readdir(&backend.root_id())
        .await
        .expect("digest readdir");
    assert_eq!(*seen_nc.lock().expect("nc lock"), vec![1, 2]);
}

#[tokio::test]
async fn cross_origin_redirect_strips_authorization_header() {
    let target = MockServer::start(|req| match req.target.as_str() {
        "/payload.txt" => MockResponse::with_body(200, "OK", "text/plain", b"redirected".to_vec()),
        "/protected.txt" => MockResponse::empty(401, "Unauthorized")
            .header("WWW-Authenticate", r#"Basic realm="foreign""#),
        _ => MockResponse::empty(404, "Not Found"),
    });
    let target_addr = target.addr;
    let origin = MockServer::start(move |req| {
        if req.header("authorization") != Some("Basic YWxpY2U6c2VjcmV0") {
            return MockResponse::empty(401, "Unauthorized")
                .header("WWW-Authenticate", r#"Basic realm="origin""#);
        }
        match (req.method.as_str(), req.target.as_str()) {
            ("PROPFIND", "/") => multistatus_dir("/", "", ""),
            ("PROPFIND", "/redirect.txt" | "/foreign-auth.txt") => {
                multistatus_file(&req.target, 10)
            }
            ("GET", "/redirect.txt") => MockResponse::empty(302, "Found")
                .header("Location", format!("http://{target_addr}/payload.txt")),
            ("GET", "/foreign-auth.txt") => MockResponse::empty(302, "Found")
                .header("Location", format!("http://{target_addr}/protected.txt")),
            _ => MockResponse::empty(404, "Not Found"),
        }
    });
    let spool = TempDir::new().expect("spool dir");
    let creds = Credentials {
        username: "alice".to_owned(),
        domain: String::new(),
        password: "secret".to_owned(),
        anonymous: false,
    };
    let backend = DavBackend::connect_with_prompt(
        connect_request(origin.dav_uri("/"), &spool, Some(creds)),
        |_| async { panic!("unexpected prompt") },
    )
    .await
    .expect("origin connect");

    let attr = backend
        .lookup(&backend.root_id(), "redirect.txt")
        .await
        .expect("lookup");
    let handle = backend.open_read(&attr.id).await.expect("open_read");
    let bytes = backend.read(handle, 0, 10).await.expect("read redirected");
    assert_eq!(bytes, Bytes::from_static(b"redirected"));

    let foreign = backend
        .lookup(&backend.root_id(), "foreign-auth.txt")
        .await
        .expect("lookup foreign");
    let foreign_handle = backend.open_read(&foreign.id).await.expect("open foreign");
    assert_eq!(
        backend.read(foreign_handle, 0, 10).await,
        Err(VfsError::PermissionDenied)
    );
    let target_requests = target.requests();
    assert_eq!(target_requests.len(), 2);
    assert!(
        target_requests
            .iter()
            .all(|req| req.header("authorization").is_none())
    );
}

#[test]
fn https_redirect_downgrade_is_refused() {
    let origin = Url::parse("https://cloud.example/dav/").expect("url");
    let err = resolve_redirect(&origin, "http://cloud.example/dav/", true)
        .expect_err("downgrade rejected");
    assert!(matches!(err, VfsError::Io(ref msg) if msg.contains("downgrade")));
}

#[tokio::test]
async fn range_reads_handle_206_416_read_ahead_and_200_fallback() {
    let store = MemoryDav::seeded();
    store
        .lock()
        .expect("store")
        .files
        .insert("/sample.bin".to_owned(), b"0123456789abcdef".to_vec());
    let store_ref = Arc::clone(&store);
    let server = MockServer::start(move |req| {
        if req.method == "GET" && req.target == "/full-only.bin" {
            return MockResponse::with_body(
                200,
                "OK",
                "application/octet-stream",
                b"abcdefghij".to_vec(),
            );
        }
        if req.method == "PROPFIND" && req.target == "/full-only.bin" {
            return multistatus_file("/full-only.bin", 10);
        }
        store_ref.lock().expect("store").handle(req)
    });
    let spool = TempDir::new().expect("spool dir");
    let backend = connect_anonymous(&server, "/", &spool).await;

    let sample = backend
        .lookup(&backend.root_id(), "sample.bin")
        .await
        .expect("lookup");
    let rh = backend.open_read(&sample.id).await.expect("open_read");
    assert_eq!(
        backend.read(rh, 2, 4).await.expect("first slice"),
        Bytes::from_static(b"2345")
    );
    assert_eq!(
        backend.read(rh, 6, 4).await.expect("cached slice"),
        Bytes::from_static(b"6789")
    );
    let gets_before_eof = server
        .requests()
        .iter()
        .filter(|req| req.method == "GET" && req.target == "/sample.bin")
        .count();
    assert_eq!(gets_before_eof, 1);
    assert_eq!(
        backend.read(rh, 64, 8).await.expect("past eof"),
        Bytes::new()
    );
    backend
        .release(OpenHandle::Read(rh))
        .await
        .expect("release");

    let full = backend
        .lookup(&backend.root_id(), "full-only.bin")
        .await
        .expect("lookup full");
    let full_rh = backend.open_read(&full.id).await.expect("open full");
    assert_eq!(
        backend.read(full_rh, 4, 3).await.expect("unranged slice"),
        Bytes::from_static(b"efg")
    );
}

#[tokio::test]
async fn spool_write_commits_on_flush_with_exact_content_length() {
    let store = MemoryDav::seeded();
    let store_ref = Arc::clone(&store);
    let server = MockServer::start(move |req| store_ref.lock().expect("store").handle(req));
    let spool = TempDir::new().expect("spool dir");
    let backend = connect_anonymous(&server, "/", &spool).await;

    let (attr, wh) = backend
        .create(
            &backend.root_id(),
            "note.txt",
            0o644,
            libc::O_RDWR.cast_unsigned(),
        )
        .await
        .expect("create");
    backend
        .write(wh, 0, Bytes::from_static(b"hello world"))
        .await
        .expect("write");
    assert_eq!(
        backend
            .getattr(&attr.id)
            .await
            .expect("staged getattr")
            .size,
        11
    );
    let rh = backend.open_read(&attr.id).await.expect("open staged read");
    assert_eq!(
        backend.read(rh, 0, 11).await.expect("read staged"),
        Bytes::from_static(b"hello world")
    );
    backend
        .release(OpenHandle::Read(rh))
        .await
        .expect("release read");
    assert!(!server.requests().iter().any(|req| req.method == "PUT"));

    backend.flush(wh).await.expect("flush upload");
    backend
        .flush(wh)
        .await
        .expect("clean repeat flush skips upload");
    backend
        .release(OpenHandle::Write(wh))
        .await
        .expect("release write");

    let puts: Vec<RecordedRequest> = server
        .requests()
        .into_iter()
        .filter(|req| req.method == "PUT")
        .collect();
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0].header("content-length"), Some("11"));
    assert_eq!(puts[0].header_count("content-length"), 1);
    assert_eq!(puts[0].header("transfer-encoding"), None);
    assert_eq!(puts[0].body, b"hello world");

    let edit_wh = backend
        .open_write(&attr.id, libc::O_RDWR.cast_unsigned())
        .await
        .expect("open_write");
    backend
        .write(edit_wh, 6, Bytes::from_static(b"earth"))
        .await
        .expect("patch write");
    backend.flush(edit_wh).await.expect("flush patch");
    backend
        .release(OpenHandle::Write(edit_wh))
        .await
        .expect("release patch");
    assert_eq!(
        store
            .lock()
            .expect("store")
            .files
            .get("/note.txt")
            .map(Vec::as_slice),
        Some(b"hello earth".as_slice())
    );

    let trunc_wh = backend
        .open_write(&attr.id, (libc::O_WRONLY | libc::O_TRUNC).cast_unsigned())
        .await
        .expect("open trunc");
    backend.flush(trunc_wh).await.expect("flush trunc");
    backend
        .release(OpenHandle::Write(trunc_wh))
        .await
        .expect("release trunc");
    assert_eq!(
        store
            .lock()
            .expect("store")
            .files
            .get("/note.txt")
            .map(Vec::as_slice),
        Some(b"".as_slice())
    );
}

#[tokio::test]
async fn spool_write_maps_507_and_enforces_spool_cap() {
    let store = MemoryDav::seeded();
    store.lock().expect("store").fail_put_status = Some((507, "Insufficient Storage"));
    let store_ref = Arc::clone(&store);
    let server = MockServer::start(move |req| store_ref.lock().expect("store").handle(req));
    let spool = TempDir::new().expect("spool dir");
    let backend = connect_anonymous(&server, "/", &spool).await;

    let (_, full_wh) = backend
        .create(
            &backend.root_id(),
            "big.bin",
            0o644,
            libc::O_WRONLY.cast_unsigned(),
        )
        .await
        .expect("create big");
    backend
        .write(full_wh, 0, Bytes::from_static(b"data"))
        .await
        .expect("write big");
    assert_eq!(backend.flush(full_wh).await, Err(VfsError::NoSpace));
    backend
        .release(OpenHandle::Write(full_wh))
        .await
        .expect("release big");

    let capped = backend.with_spool_config(SpoolConfig {
        max_bytes: 8,
        min_free_bytes: 0,
    });
    let (_, cap_wh) = capped
        .create(
            &capped.root_id(),
            "over.bin",
            0o644,
            libc::O_WRONLY.cast_unsigned(),
        )
        .await
        .expect("create over");
    assert_eq!(
        capped
            .write(cap_wh, 0, Bytes::from_static(b"0123456789"))
            .await,
        Err(VfsError::NoSpace)
    );
}

#[tokio::test]
async fn rmdir_rejects_non_empty_collection_and_unlink_rejects_directory() {
    let store = MemoryDav::seeded();
    {
        let mut guard = store.lock().expect("store");
        guard.dirs.push("/folder".to_owned());
        guard
            .files
            .insert("/folder/item.txt".to_owned(), b"x".to_vec());
    }
    let store_ref = Arc::clone(&store);
    let server = MockServer::start(move |req| store_ref.lock().expect("store").handle(req));
    let spool = TempDir::new().expect("spool dir");
    let backend = connect_anonymous(&server, "/", &spool).await;

    assert_eq!(
        backend.rmdir(&backend.root_id(), "folder").await,
        Err(VfsError::DirectoryNotEmpty)
    );
    assert_eq!(
        backend.unlink(&backend.root_id(), "folder").await,
        Err(VfsError::IsDirectory)
    );
    assert!(!server.requests().iter().any(|req| req.method == "DELETE"));

    let folder = backend
        .lookup(&backend.root_id(), "folder")
        .await
        .expect("lookup folder");
    backend
        .unlink(&folder.id, "item.txt")
        .await
        .expect("unlink file");
    backend
        .rmdir(&backend.root_id(), "folder")
        .await
        .expect("rmdir empty");
    assert_eq!(
        backend.lookup(&backend.root_id(), "folder").await,
        Err(VfsError::NotFound)
    );
}

#[tokio::test]
async fn move_mkdir_and_copy_file_range_follow_rfc4918_semantics() {
    let store = MemoryDav::seeded();
    {
        let mut guard = store.lock().expect("store");
        guard
            .files
            .insert("/alpha.txt".to_owned(), b"original".to_vec());
        guard
            .files
            .insert("/beta.txt".to_owned(), b"existing".to_vec());
    }
    let store_ref = Arc::clone(&store);
    let server = MockServer::start(move |req| store_ref.lock().expect("store").handle(req));
    let spool = TempDir::new().expect("spool dir");
    let backend = connect_anonymous(&server, "/", &spool).await;
    let root = backend.root_id();

    let created_dir = backend.mkdir(&root, "sub", 0o755).await.expect("mkdir");
    assert_eq!(created_dir.kind, NodeKind::Directory);
    assert_eq!(
        backend.mkdir(&root, "sub", 0o755).await,
        Err(VfsError::AlreadyExists)
    );

    assert_eq!(
        backend
            .rename(
                &root,
                "alpha.txt",
                &root,
                "beta.txt",
                libc::RENAME_NOREPLACE
            )
            .await,
        Err(VfsError::AlreadyExists)
    );
    let alpha = backend
        .lookup(&root, "alpha.txt")
        .await
        .expect("lookup alpha");
    let open_alpha = backend
        .open_write(&alpha.id, libc::O_RDWR.cast_unsigned())
        .await
        .expect("open alpha");
    backend
        .rename(&root, "alpha.txt", &root, "beta.txt", 0)
        .await
        .expect("overwrite move");
    backend
        .write(open_alpha, 0, Bytes::from_static(b"relocated"))
        .await
        .expect("write relocated");
    backend.flush(open_alpha).await.expect("flush relocated");
    backend
        .release(OpenHandle::Write(open_alpha))
        .await
        .expect("release");
    {
        let guard = store.lock().expect("store");
        assert!(!guard.files.contains_key("/alpha.txt"));
        assert_eq!(
            guard.files.get("/beta.txt").map(Vec::as_slice),
            Some(b"relocated".as_slice())
        );
    }

    let src_attr = backend
        .lookup(&root, "beta.txt")
        .await
        .expect("lookup beta");
    let src_rh = backend.open_read(&src_attr.id).await.expect("open src");
    let (_, dst_wh) = backend
        .create(&root, "copy.txt", 0o644, libc::O_WRONLY.cast_unsigned())
        .await
        .expect("create dst");
    assert_eq!(
        backend.copy_file_range(src_rh, 1, dst_wh, 0, 4).await,
        Err(VfsError::Unsupported)
    );
    assert_eq!(
        backend.copy_file_range(src_rh, 0, dst_wh, 0, 9).await,
        Ok(9)
    );
    backend.flush(dst_wh).await.expect("flush after copy");
    backend
        .release(OpenHandle::Read(src_rh))
        .await
        .expect("release src");
    backend
        .release(OpenHandle::Write(dst_wh))
        .await
        .expect("release dst");
    assert_eq!(
        store
            .lock()
            .expect("store")
            .files
            .get("/copy.txt")
            .map(Vec::as_slice),
        Some(b"relocated".as_slice())
    );
}

#[tokio::test]
async fn statfs_maps_quota_bytes_and_list_exports_is_unsupported() {
    let server = MockServer::start(|_| {
        multistatus_dir(
            "/",
            "<D:quota-available-bytes>81920</D:quota-available-bytes><D:quota-used-bytes>40960</D:quota-used-bytes>",
            "",
        )
    });
    let spool = TempDir::new().expect("spool dir");
    let backend = connect_anonymous(&server, "/", &spool).await;
    assert_eq!(
        backend.capabilities(),
        BackendCapabilities {
            can_copy_range: true,
            has_random_write: false,
            has_xattrs: false,
            is_read_only: false,
        }
    );
    let stats = backend.statfs().await.expect("statfs");
    assert_eq!(stats.bsize, 4096);
    assert_eq!(stats.bavail, 20);
    assert_eq!(stats.bfree, 20);
    assert_eq!(stats.blocks, 30);
}

#[tokio::test]
async fn list_exports_returns_unsupported_in_sandboxed_worker() {
    const CHILD_ENV: &str = "SPIRAL_DAV_LIST_EXPORTS_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        let exe = std::env::current_exe().expect("test binary path");
        let status = std::process::Command::new(exe)
            .args([
                "--exact",
                "list_exports_returns_unsupported_in_sandboxed_worker",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .status()
            .expect("spawn sandboxed child");
        assert!(status.success(), "child exited with {status}");
        return;
    }
    let (mut supervisor, worker) = UnixStream::pair().expect("unix pair");
    let uri = RemoteUri::parse("dav://127.0.0.1/").expect("valid uri");
    let frame = encode_frame(&SupervisorToWorker::Bootstrap(Box::new(BootstrapPayload {
        uri,
        mode: WorkerMode::ListExports,
        credentials: None,
        options: BTreeMap::new(),
        resolved_addrs: Vec::new(),
    })))
    .expect("encode bootstrap");
    supervisor.write_all(&frame).await.expect("write bootstrap");
    let outcome = run_worker_with_stream(worker, SandboxProfile::Network, DavFactory).await;
    assert!(matches!(
        outcome,
        Err(WorkerError::Backend(VfsError::Unsupported))
    ));
}

#[tokio::test]
async fn read_crossing_read_ahead_boundary_returns_full_slice() {
    let payload: Vec<u8> = (0..(300 * 1024))
        .map(|idx| u8::try_from(idx % 251).expect("fits in u8"))
        .collect();
    let store = MemoryDav::seeded();
    store
        .lock()
        .expect("store")
        .files
        .insert("/large.bin".to_owned(), payload.clone());
    let store_ref = Arc::clone(&store);
    let server = MockServer::start(move |req| store_ref.lock().expect("store").handle(req));
    let spool = TempDir::new().expect("spool dir");
    let backend = connect_anonymous(&server, "/", &spool).await;

    let attr = backend
        .lookup(&backend.root_id(), "large.bin")
        .await
        .expect("lookup large");
    let rh = backend.open_read(&attr.id).await.expect("open large");
    let head = backend.read(rh, 0, 4096).await.expect("read head");
    assert_eq!(head.as_ref(), &payload[..4096]);

    let boundary_offset = 256 * 1024 - 4096;
    let span = backend
        .read(rh, boundary_offset as u64, 8192)
        .await
        .expect("read across boundary");
    assert_eq!(span.len(), 8192);
    assert_eq!(
        span.as_ref(),
        &payload[boundary_offset..boundary_offset + 8192]
    );
    backend
        .release(OpenHandle::Read(rh))
        .await
        .expect("release");
}

#[tokio::test]
async fn partial_content_prefix_exceeding_skip_cap_is_rejected() {
    let oversized_offset: u64 = 65 * 1024 * 1024;
    let total = oversized_offset + 64;
    let server = MockServer::start(
        move |req| match (req.method.as_str(), req.target.as_str()) {
            ("PROPFIND", "/") => multistatus_dir("/", "", ""),
            ("PROPFIND", "/huge.bin") => {
                multistatus_file("/huge.bin", usize::try_from(total).expect("usize"))
            }
            ("GET", "/huge.bin") => MockResponse::with_body(
                206,
                "Partial Content",
                "application/octet-stream",
                b"short-body".to_vec(),
            )
            .header("Content-Range", format!("bytes 0-{}/{total}", total - 1)),
            _ => MockResponse::empty(404, "Not Found"),
        },
    );
    let spool = TempDir::new().expect("spool dir");
    let backend = connect_anonymous(&server, "/", &spool).await;
    let attr = backend
        .lookup(&backend.root_id(), "huge.bin")
        .await
        .expect("lookup huge");
    let rh = backend.open_read(&attr.id).await.expect("open huge");
    assert_eq!(
        backend.read(rh, oversized_offset, 16).await,
        Err(VfsError::Unsupported)
    );
}

#[tokio::test]
async fn create_enforces_unflushed_excl_and_preserves_existing_without_trunc() {
    let store = MemoryDav::seeded();
    {
        let mut guard = store.lock().expect("store");
        guard.dirs.push("/existing-dir".to_owned());
        guard
            .files
            .insert("/existing.txt".to_owned(), b"keep-me".to_vec());
    }
    let store_ref = Arc::clone(&store);
    let server = MockServer::start(move |req| store_ref.lock().expect("store").handle(req));
    let spool = TempDir::new().expect("spool dir");
    let backend = connect_anonymous(&server, "/", &spool).await;
    let root = backend.root_id();

    let excl_flags = (libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY).cast_unsigned();
    let (_, first_wh) = backend
        .create(&root, "staged.txt", 0o644, excl_flags)
        .await
        .expect("first excl create");
    assert_eq!(
        backend.create(&root, "staged.txt", 0o644, excl_flags).await,
        Err(VfsError::AlreadyExists)
    );
    backend
        .release(OpenHandle::Write(first_wh))
        .await
        .expect("release staged");

    let open_flags = (libc::O_CREAT | libc::O_RDWR).cast_unsigned();
    assert_eq!(
        backend
            .create(&root, "existing-dir", 0o644, open_flags)
            .await,
        Err(VfsError::IsDirectory)
    );
    let (attr, keep_wh) = backend
        .create(&root, "existing.txt", 0o644, open_flags)
        .await
        .expect("non-truncating create on existing file");
    assert_eq!(attr.size, 7);
    backend
        .flush(keep_wh)
        .await
        .expect("clean flush preserves content");
    assert!(!server.requests().iter().any(|req| req.method == "PUT"));
    backend
        .write(keep_wh, 5, Bytes::from_static(b"us"))
        .await
        .expect("overlay write");
    backend.flush(keep_wh).await.expect("flush overlay");
    backend
        .release(OpenHandle::Write(keep_wh))
        .await
        .expect("release keep");
    assert_eq!(
        store
            .lock()
            .expect("store")
            .files
            .get("/existing.txt")
            .map(Vec::as_slice),
        Some(b"keep-us".as_slice())
    );
}

#[tokio::test]
async fn read_ahead_cache_invalidates_after_flush_truncate_and_copy() {
    let store = MemoryDav::seeded();
    {
        let mut guard = store.lock().expect("store");
        guard
            .files
            .insert("/doc.txt".to_owned(), b"initial".to_vec());
        guard
            .files
            .insert("/replacement.txt".to_owned(), b"copied-payload".to_vec());
    }
    let store_ref = Arc::clone(&store);
    let server = MockServer::start(move |req| store_ref.lock().expect("store").handle(req));
    let spool = TempDir::new().expect("spool dir");
    let backend = connect_anonymous(&server, "/", &spool).await;
    let root = backend.root_id();

    let doc = backend.lookup(&root, "doc.txt").await.expect("lookup doc");
    let rh = backend.open_read(&doc.id).await.expect("open read");
    assert_eq!(
        backend.read(rh, 0, 16).await.expect("initial read"),
        Bytes::from_static(b"initial")
    );

    let wh = backend
        .open_write(&doc.id, (libc::O_WRONLY | libc::O_TRUNC).cast_unsigned())
        .await
        .expect("open write");
    backend
        .write(wh, 0, Bytes::from_static(b"longer-revision"))
        .await
        .expect("write revision");
    backend.flush(wh).await.expect("flush revision");
    backend
        .release(OpenHandle::Write(wh))
        .await
        .expect("release write");
    assert_eq!(
        backend.read(rh, 0, 32).await.expect("read after flush"),
        Bytes::from_static(b"longer-revision")
    );

    backend
        .setattr(
            &doc.id,
            SetAttr {
                size: Some(6),
                ..SetAttr::default()
            },
        )
        .await
        .expect("truncate closed file");
    assert_eq!(
        backend.read(rh, 0, 32).await.expect("read after truncate"),
        Bytes::from_static(b"longer")
    );

    let src = backend
        .lookup(&root, "replacement.txt")
        .await
        .expect("lookup replacement");
    let src_rh = backend.open_read(&src.id).await.expect("open replacement");
    let dst_wh = backend
        .open_write(&doc.id, (libc::O_WRONLY | libc::O_TRUNC).cast_unsigned())
        .await
        .expect("open doc for copy");
    assert_eq!(
        backend.copy_file_range(src_rh, 0, dst_wh, 0, 14).await,
        Ok(14)
    );
    backend
        .release(OpenHandle::Write(dst_wh))
        .await
        .expect("release dst");
    assert_eq!(
        backend.read(rh, 0, 32).await.expect("read after copy"),
        Bytes::from_static(b"copied-payload")
    );
}

#[tokio::test]
async fn cancelled_flush_aborts_in_flight_put_without_completing_upload() {
    use std::time::Duration;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
    let addr = listener.local_addr().expect("addr");
    let put_started = Arc::new(AtomicBool::new(false));
    let put_completed = Arc::new(AtomicBool::new(false));
    let put_started_srv = Arc::clone(&put_started);
    let put_completed_srv = Arc::clone(&put_completed);
    let server = thread::spawn(move || {
        // Handle OPTIONS / + PROPFIND / (connect), PROPFIND /big.bin (create), then PUT /big.bin.
        for _ in 0..8 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut req_line = String::new();
            if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                continue;
            }
            let mut content_len = 0_usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
                    break;
                }
                if let Some((k, v)) = line.split_once(':')
                    && k.eq_ignore_ascii_case("content-length")
                {
                    content_len = v.trim().parse().unwrap_or(0);
                }
            }
            if req_line.starts_with("OPTIONS ") {
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nDAV: 1, 2\r\nAllow: OPTIONS, PROPFIND, GET, PUT, DELETE\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            } else if req_line.starts_with("PROPFIND / ") {
                let xml = b"<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\"><d:response><d:href>/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>";
                let head = format!(
                    "HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    xml.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(xml);
            } else if req_line.starts_with("PROPFIND ") {
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            } else if req_line.starts_with("PUT ") {
                put_started_srv.store(true, Ordering::SeqCst);
                let mut buf = vec![0u8; 64 * 1024];
                let mut total = 0_usize;
                while total < content_len {
                    thread::sleep(Duration::from_millis(5));
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => total += n,
                    }
                }
                if total == content_len && content_len > 0 {
                    put_completed_srv.store(true, Ordering::SeqCst);
                    let _ = stream.write_all(
                        b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
                break;
            }
        }
    });

    let spool_dir = TempDir::new().expect("spool dir");
    let uri = RemoteUri::parse(&format!("dav://127.0.0.1:{}/", addr.port())).expect("uri");
    let backend =
        DavBackend::connect_with_prompt(connect_request(uri, &spool_dir, None), |_| async {
            panic!("unexpected prompt")
        })
        .await
        .expect("backend");
    let root = backend.root_id();
    let (_attr, wh) = backend
        .create(
            &root,
            "big.bin",
            0o644,
            (libc::O_WRONLY | libc::O_CREAT).cast_unsigned(),
        )
        .await
        .expect("create");
    // Write 12 MiB (larger than Linux loopback TCP buffers) so ureq streams chunks across
    // the cancellation boundary rather than finishing in kernel buffers before cancel fires.
    let payload = Bytes::from(vec![b'Z'; 12 * 1024 * 1024]);
    backend.write(wh, 0, payload).await.expect("write");

    let flush_fut = backend.flush(wh);
    let timed = tokio::time::timeout(Duration::from_millis(80), flush_fut).await;
    assert!(timed.is_err(), "flush should be cancelled mid-upload");

    // Give server thread time to observe EOF/abort rather than full 1 MiB completion.
    let _ = server.join();
    assert!(
        put_started.load(Ordering::SeqCst),
        "PUT should have started"
    );
    assert!(
        !put_completed.load(Ordering::SeqCst),
        "aborted flush must cancel the underlying PUT instead of completing it in the background"
    );
}

#[tokio::test]
async fn fallback_ip_connects_unresolvable_hostname_and_lists_root() {
    use std::net::{IpAddr, Ipv4Addr};

    let store = MemoryDav::seeded();
    store
        .lock()
        .expect("lock store")
        .files
        .insert("/hello.txt".to_owned(), b"hello fallback".to_vec());
    let server_store = Arc::clone(&store);
    let server = MockServer::start(move |req| server_store.lock().expect("lock").handle(req));
    let port = server.addr.port();
    let spool_dir = TempDir::new().expect("spool dir");
    let uri =
        RemoteUri::parse(&format!("dav://nas-fallback.invalid:{port}/")).expect("fallback dav uri");
    let mut request = connect_request(uri, &spool_dir, None);
    request.resolved_addrs = vec![IpAddr::V4(Ipv4Addr::LOCALHOST)];

    let backend =
        DavBackend::connect_with_prompt(request, |_| async { panic!("unexpected prompt") })
            .await
            .expect("connect dav via fallback ip");
    let entries = backend
        .readdir(&backend.root_id())
        .await
        .expect("readdir via fallback ip");
    assert!(
        entries.iter().any(|entry| entry.name == "hello.txt"),
        "expected seeded file in listing: {entries:?}"
    );
}
