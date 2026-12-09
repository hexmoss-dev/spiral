use std::fmt;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms, ring};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    ALL_VERSIONS, CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct,
    SignatureScheme, StreamOwned,
};
use sha2::{Digest, Sha256};
use spiral_vfs_fuse::{VfsError, VfsResult};
use ureq::Agent;
use ureq::config::Config;
use ureq::http::Uri;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{
    Buffers, ConnectProxyConnector, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout,
    RustlsConnector, SocksConnector, TcpConnector, Transport, TransportAdapter,
};
use url::Url;

use crate::path::bare_host;

pub(crate) const RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const SEND_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const RECV_RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
const IO_STEP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedCert {
    pub host: String,
    pub port: u16,
    pub sha256: [u8; 32],
}

impl PinnedCert {
    fn matches_uri(&self, uri: &Uri) -> bool {
        let Some(host) = uri.host() else {
            return false;
        };
        bare_host(host) == bare_host(&self.host) && uri.port_u16().unwrap_or(443) == self.port
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ProbedCert {
    pub(crate) sha256: [u8; 32],
    pub(crate) fingerprint: String,
}

#[expect(
    deprecated,
    reason = "workspace rustls configures the ring provider without aws-lc-rs"
)]
fn ring_provider() -> CryptoProvider {
    ring::default_provider()
}

/// Installs the `ring` cryptographic provider as the process default for `rustls`.
pub fn install_crypto_provider() {
    let _ = ring_provider().install_default();
}

/// Returns `true` when both URLs share identical scheme, normalized host, and effective port.
pub fn same_origin(left: &Url, right: &Url) -> bool {
    let (Some(left_host), Some(right_host)) = (left.host_str(), right.host_str()) else {
        return false;
    };
    left.scheme().eq_ignore_ascii_case(right.scheme())
        && bare_host(left_host) == bare_host(right_host)
        && left.port_or_known_default() == right.port_or_known_default()
}

/// Resolves an HTTP redirect target against `current` and rejects non-HTTP schemes or HTTPS downgrades.
pub fn resolve_redirect(current: &Url, location: &str, https_only: bool) -> VfsResult<Url> {
    let trimmed = location.trim();
    if trimmed.is_empty() {
        return Err(VfsError::Io(
            "HTTP redirect has empty Location header".to_owned(),
        ));
    }
    let resolved = current
        .join(trimmed)
        .map_err(|err| VfsError::Io(format!("invalid HTTP redirect target: {err}")))?;
    match resolved.scheme() {
        "http" if https_only => Err(VfsError::Io(
            "refused redirect downgrade from HTTPS to HTTP".to_owned(),
        )),
        "https" | "http" => Ok(resolved),
        scheme => Err(VfsError::Io(format!(
            "refused HTTP redirect to unsupported scheme: {scheme}"
        ))),
    }
}

pub(crate) fn base_agent_config(https_only: bool) -> Config {
    install_crypto_provider();
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    Config::builder()
        .tls_config(tls)
        .https_only(https_only)
        .max_redirects(0)
        .http_status_as_error(false)
        .allow_non_standard_methods(true)
        .timeout_resolve(Some(RESOLVE_TIMEOUT))
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_send_request(Some(SEND_REQUEST_TIMEOUT))
        .timeout_recv_response(Some(RECV_RESPONSE_TIMEOUT))
        .timeout_per_read(Some(IO_STEP_TIMEOUT))
        .timeout_per_write(Some(IO_STEP_TIMEOUT))
        .build()
}

pub(crate) fn build_agent(https_only: bool, pinned: Option<PinnedCert>) -> VfsResult<Agent> {
    let config = base_agent_config(https_only);
    match pinned {
        None => Ok(Agent::new_with_config(config)),
        Some(pin) => {
            let connector =
                ().chain(SocksConnector::default())
                    .chain(TcpConnector::default())
                    .chain(ConnectProxyConnector::default())
                    .chain(PinnedTlsConnector::build(pin)?)
                    .chain(RustlsConnector::default());
            Ok(Agent::with_parts(
                config,
                connector,
                DefaultResolver::default(),
            ))
        }
    }
}

/// Captures the peer leaf DER certificate while aborting the TLS handshake before sending application data.
pub(crate) fn probe_peer_certificate(
    host: &str,
    port: u16,
    timeout: Duration,
) -> Option<ProbedCert> {
    install_crypto_provider();
    let provider = Arc::new(ring_provider());
    let captured = Arc::new(Mutex::new(None));
    let deadline = Instant::now().checked_add(timeout)?;
    let verifier = Arc::new(CustomCertVerifier {
        mode: VerifyMode::Capture(Arc::clone(&captured)),
        algorithms: provider.signature_verification_algorithms,
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(ALL_VERSIONS)
        .ok()?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    let normalized = bare_host(host);
    let server_name = ServerName::try_from(normalized.clone()).ok()?;
    let mut stream = connect_with_deadline(&normalized, port, deadline)?;
    let remaining = remaining_until(deadline)?;
    stream.set_read_timeout(Some(remaining)).ok()?;
    stream.set_write_timeout(Some(remaining)).ok()?;
    let mut conn = ClientConnection::new(Arc::new(config), server_name).ok()?;
    let _ = conn.complete_io(&mut stream);
    let der = captured.lock().ok()?.take()?;
    let sha256: [u8; 32] = Sha256::digest(&der).into();
    let fingerprint = format_sha256_colon_hex(&sha256);
    Some(ProbedCert {
        sha256,
        fingerprint,
    })
}

fn remaining_until(deadline: Instant) -> Option<Duration> {
    let remaining = deadline.checked_duration_since(Instant::now())?;
    (!remaining.is_zero()).then_some(remaining)
}

fn connect_with_deadline(host: &str, port: u16, deadline: Instant) -> Option<TcpStream> {
    let addrs = (host, port).to_socket_addrs().ok()?;
    for addr in addrs {
        let remaining = remaining_until(deadline)?;
        if let Ok(stream) = TcpStream::connect_timeout(&addr, remaining) {
            return Some(stream);
        }
    }
    None
}

fn digests_equal(left: &[u8; 32], right: &[u8; 32]) -> bool {
    let mut diff = 0_u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn format_sha256_colon_hex(digest: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(digest.len() * 3 - 1);
    for (idx, &byte) in digest.iter().enumerate() {
        if idx > 0 {
            out.push(':');
        }
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn active_provider() -> Arc<CryptoProvider> {
    CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(ring_provider()))
}

#[derive(Debug)]
enum VerifyMode {
    Pin([u8; 32]),
    Capture(Arc<Mutex<Option<Vec<u8>>>>),
}

#[derive(Debug)]
struct CustomCertVerifier {
    mode: VerifyMode,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for CustomCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match &self.mode {
            VerifyMode::Pin(expected) => {
                let actual: [u8; 32] = Sha256::digest(end_entity.as_ref()).into();
                if digests_equal(&actual, expected) {
                    Ok(ServerCertVerified::assertion())
                } else {
                    Err(rustls::Error::InvalidCertificate(
                        CertificateError::BadSignature,
                    ))
                }
            }
            VerifyMode::Capture(captured) => {
                if let Ok(mut slot) = captured.lock() {
                    *slot = Some(end_entity.as_ref().to_vec());
                }
                Err(rustls::Error::General(
                    "aborted certificate probe handshake".to_owned(),
                ))
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

struct PinnedTlsConnector {
    pinned: PinnedCert,
    client_config: Arc<ClientConfig>,
}

impl PinnedTlsConnector {
    fn build(pinned: PinnedCert) -> VfsResult<Self> {
        let provider = active_provider();
        let verifier = Arc::new(CustomCertVerifier {
            mode: VerifyMode::Pin(pinned.sha256),
            algorithms: provider.signature_verification_algorithms,
        });
        let config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(ALL_VERSIONS)
            .map_err(|err| VfsError::Io(format!("TLS configuration failed: {err}")))?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        Ok(Self {
            pinned,
            client_config: Arc::new(config),
        })
    }
}

impl fmt::Debug for PinnedTlsConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinnedTlsConnector")
            .field("host", &self.pinned.host)
            .field("port", &self.pinned.port)
            .finish_non_exhaustive()
    }
}

impl<In: Transport> Connector<In> for PinnedTlsConnector {
    type Out = Either<In, PinnedRustlsTransport>;

    fn connect(
        &self,
        details: &ConnectionDetails<'_>,
        chained: Option<In>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        let Some(transport) = chained else {
            return Err(ureq::Error::ConnectionFailed);
        };
        let is_https = details
            .uri
            .scheme_str()
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https"));
        if !is_https || transport.is_tls() || !self.pinned.matches_uri(details.uri) {
            return Ok(Some(Either::A(transport)));
        }
        let raw_host = details
            .uri
            .host()
            .ok_or(ureq::Error::Tls("missing host for TLS connection"))?;
        let server_name = ServerName::try_from(bare_host(raw_host))
            .map_err(|_| ureq::Error::Tls("invalid TLS server name"))?;
        let mut conn = ClientConnection::new(Arc::clone(&self.client_config), server_name)?;
        let mut sock = TransportAdapter::new(transport.boxed(), details.current_time.clone());
        sock.set_timeout(details.timeout);
        conn.complete_io(&mut sock)?;
        let buffers = LazyBuffers::new(
            details.config.input_buffer_size(),
            details.config.output_buffer_size(),
        );
        Ok(Some(Either::B(PinnedRustlsTransport {
            buffers,
            stream: StreamOwned { conn, sock },
        })))
    }
}

struct PinnedRustlsTransport {
    buffers: LazyBuffers,
    stream: StreamOwned<ClientConnection, TransportAdapter>,
}

impl fmt::Debug for PinnedRustlsTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinnedRustlsTransport")
            .finish_non_exhaustive()
    }
}

impl Transport for PinnedRustlsTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        let output = &self.buffers.output()[..amount];
        self.stream.write_all(output)?;
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        let input = self.buffers.input_append_buf();
        let count = self.stream.read(input)?;
        self.buffers.input_appended(count);
        Ok(count > 0)
    }

    fn is_open(&mut self) -> bool {
        self.stream.get_mut().get_mut().is_open()
    }

    fn is_tls(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_same_origin_and_blocks_https_downgrade() {
        let https = Url::parse("https://dav.example/files/").expect("url");
        let https_default_port = Url::parse("https://DAV.EXAMPLE:443/other").expect("url");
        let https_alt_port = Url::parse("https://dav.example:8443/files/").expect("url");
        let http = Url::parse("http://dav.example/files/").expect("url");
        let other_host = Url::parse("https://cdn.example/files/").expect("url");

        assert!(same_origin(&https, &https_default_port));
        assert!(!same_origin(&https, &https_alt_port));
        assert!(!same_origin(&https, &http));
        assert!(!same_origin(&https, &other_host));

        let err = resolve_redirect(&https, "http://dav.example/files/", true)
            .expect_err("downgrade rejected");
        assert!(err.to_string().contains("downgrade"));
        assert!(resolve_redirect(&https, "ftp://dav.example/files/", false).is_err());
        assert_eq!(
            resolve_redirect(&https, "/next/", true)
                .expect("relative redirect")
                .as_str(),
            "https://dav.example/next/"
        );
    }

    #[test]
    fn pinned_verifier_accepts_only_matching_sha256_digest() {
        install_crypto_provider();
        let leaf = CertificateDer::from(vec![0x30, 0x82, 0x01, 0x0a]);
        let other = CertificateDer::from(vec![0x30, 0x82, 0x01, 0x0b]);
        let expected: [u8; 32] = Sha256::digest(leaf.as_ref()).into();
        let verifier = CustomCertVerifier {
            mode: VerifyMode::Pin(expected),
            algorithms: active_provider().signature_verification_algorithms,
        };
        let server_name = ServerName::try_from("dav.example").expect("server name");
        assert!(
            verifier
                .verify_server_cert(&leaf, &[], &server_name, &[], UnixTime::now())
                .is_ok()
        );
        assert!(
            verifier
                .verify_server_cert(&other, &[], &server_name, &[], UnixTime::now())
                .is_err()
        );
    }
}
