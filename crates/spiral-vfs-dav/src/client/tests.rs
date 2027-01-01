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
        fallback_ips: Vec::new(),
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
