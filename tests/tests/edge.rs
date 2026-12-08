//! `reverse-proxy` on the test locket, each test named as the rule it states.
//!
//! `edge` runs `reverse-proxy`, and the example `site` at [`APP`], open to anyone, with `prover`,
//! which it imports. `west` runs [`SECOND`], a second edge, where a test places it: the same
//! component under another name, since two edges in one process cannot listen on the same ports.
//! `store` is the store host; `log`, `blob` and the test's own component run on all three. Each
//! edge listens on free ports of loopback, as its settings `https` and `http` state, and passes
//! [`PASSED`] through to a listener of the test.
//!
//! The ACME directory is a stand-in the test locket's vendor answers ([`Directory`]): no
//! established crate serves ACME in process, and the stand-in is RFC 8555's resources for the
//! requests instant-acme sends, validates TLS-ALPN-01 against the edges' HTTPS ports as a CA
//! does, retrying for [`VALIDATING`], and issues from a CA of its own, which the test's clients
//! trust at the test locket's time. Each component is declared with the memory and grants its `component.toml` states; the
//! components are built first, by `nix/gate`, and read from `target/wasm32-wasip3/release`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use futures::future::BoxFuture;
use http::header::{COOKIE, HOST, LOCATION};
use http::{HeaderMap, Method, StatusCode};
use http_body_util::{BodyExt as _, Full};
use hyper_util::rt::TokioIo;
use identity::SecretKey;
use identity::paseto::{self, Claims};
use kernel::Native;
use kernel::test::{Builder, EPOCH, Locket};
use locket::Topic;
use locket::blob::Object;
use locket::certificate::{self, Certificate};
use locket::declaration::{Access, Declaration, Issuer, Setting, Signed, Sockets, Use, World};
use locket::{Error, Event as _, Hash, Principal, native};
use log::Put;
use manifest::Requirements;
use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, CertifiedIssuer, DnType,
    IsCa, KeyPair, KeyUsagePurpose,
};
use ring::digest::{SHA256, digest};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, CertificateSigningRequestDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use verify::{Proof, TRANSCRIPTS};
use wit_parser::{Resolve, WorldItem, WorldKey};

/// The host at the edge.
const EDGE: &str = "edge";

/// The host a second edge is declared on.
const WEST: &str = "west";

/// The store host.
const STORE: &str = "store";

/// The hosts.
const HOSTS: [&str; 3] = [EDGE, WEST, STORE];

/// The test's own component, on every host.
const TEST: &str = "test";

/// The component under test, on [`EDGE`].
const PROXY: &str = "reverse-proxy";

/// The second edge: `reverse-proxy` under another name, on no host unless a test places it on
/// [`WEST`].
const SECOND: &str = "reverse-proxy-west";

/// The name `site` serves.
const APP: &str = "app.example.org";

/// The name passed through to a listener of the test.
const PASSED: &str = "git.example.org";

/// A name the declaration does not state.
const UNKNOWN: &str = "unknown.example.org";

/// The host of the ACME directory's stand-in.
const ACME: &str = "acme.example.org";

/// The person whose token the tests send.
const ALICE: &str = "alice@example.org";

/// The key the declaration's issuer signs tokens with.
const ISSUER: [u8; 32] = [9; 32];

/// The length of the large response, in bytes: 50 MiB.
const LARGE: usize = 50 << 20;

/// The object identifier of the `acmeIdentifier` extension (RFC 8737).
const ACME_IDENTIFIER: &str = "1.3.6.1.5.5.7.1.31";

/// A response: its status, its headers and its body.
type Answer = (StatusCode, HeaderMap, Bytes);

/// The test's own component: it reads the certificates and publishes the declaration, a proof
/// and a transcript.
struct Probe;

impl Native for Probe {
    fn name(&self) -> &str {
        TEST
    }

    fn handle(
        &self,
        _: Principal,
        _: kernel::Message,
    ) -> BoxFuture<'static, locket::Result<kernel::Message>> {
        Box::pin(async { Err(Error::Reject("the test exports nothing".into())) })
    }

    fn apply(&self, _: Arc<Declaration>) {}
}

/// Returns the topics the test's own component uses, and how.
fn granted() -> BTreeMap<Topic, BTreeSet<Use>> {
    [
        (Signed::TOPIC, Use::Produce),
        (Certificate::TOPIC, Use::Read),
        (Proof::TOPIC, Use::Produce),
        (TRANSCRIPTS, Use::Produce),
    ]
    .into_iter()
    .map(|(topic, how)| (topic.to_owned(), BTreeSet::from([how])))
    .collect()
}

/// Returns the file of the built component `name`.
fn wasm(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../target/wasm32-wasip3/release")
        .join(format!("{}.wasm", name.replace('-', "_")))
}

/// Returns the directory `directory` of the tree.
fn source(directory: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(directory)
}

/// Returns what the `component.toml` in `directory`, of the tree, states.
fn requirements(directory: &str) -> Requirements {
    let path = source(directory).join(Requirements::FILE);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("`{}` does not read: {error}", path.display()));
    text.parse::<Requirements>()
        .unwrap_or_else(|error| panic!("`{directory}`: {error}"))
}

/// Returns a port of loopback no socket holds now.
fn free() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a free port");
    listener.local_addr().expect("a bound address").port()
}

/// Returns the milliseconds since the Unix epoch.
fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

/// Returns `name` as a topic.
fn named(name: &str) -> Topic {
    name.parse().expect("the contract's topics are topics")
}

/// Awaits `future`, failing past `seconds`.
async fn within<T>(seconds: u64, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(seconds), future)
        .await
        .expect("in time")
}

/// Returns what `attempt` returns once it is `Ok`, trying again for a minute.
async fn until<T, E: Debug, F: Future<Output = Result<T, E>>>(mut attempt: impl FnMut() -> F) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        match attempt().await {
            Ok(value) => return value,
            Err(error) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "still failing: {error:?}"
                );
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Returns what `read` returns once `holds` is true of it, reading again for a minute.
async fn once<T: Debug, F: Future<Output = T>>(
    mut read: impl FnMut() -> F,
    holds: impl Fn(&T) -> bool,
) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let read = read().await;
        if holds(&read) {
            return read;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "never held: {read:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Returns a token of `address`, signed by [`ISSUER`], valid for a year of the test's time.
fn token(address: &str) -> String {
    let issued = EPOCH.as_secs();
    let expires = issued + 365 * 24 * 60 * 60;
    let claims = Claims {
        subject: address.into(),
        issued,
        expires,
    };
    paseto::sign(&SecretKey::from_bytes(&ISSUER), &claims)
}

/// Returns a `GET` of `path` at `name`, which carries its name in `Host`.
fn get(name: &str, path: &str) -> http::request::Builder {
    http::Request::builder()
        .method(Method::GET)
        .uri(path)
        .header(HOST, name)
}

/// Returns the first certificate of `chain`, as PEM.
fn leaf(chain: &str) -> CertificateDer<'static> {
    let first = CertificateDer::pem_slice_iter(chain.as_bytes()).next();
    first
        .expect("a chain holds a certificate")
        .expect("a chain is PEM")
}

/// Returns rustls's ring provider, which the edge's TLS takes.
#[expect(
    deprecated,
    reason = "the edge's TLS is ring's, which has no post-quantum key exchange"
)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Returns a client's TLS, offering `alpn` and trusting what `verifier` verifies.
fn client(verifier: Arc<dyn ServerCertVerifier>, alpn: &[u8]) -> ClientConfig {
    let mut config = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .expect("ring supports TLS 1.3 and 1.2")
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    config.alpn_protocols = vec![alpn.to_vec()];
    config
}

/// Opens TLS to `port` of loopback for `name`, offering `alpn` and trusting what `verifier`
/// verifies.
async fn tls(
    port: u16,
    name: &str,
    alpn: &[u8],
    verifier: Arc<dyn ServerCertVerifier>,
) -> io::Result<TlsStream<TcpStream>> {
    let connector = TlsConnector::from(Arc::new(client(verifier, alpn)));
    let name = ServerName::try_from(name.to_owned()).expect("a DNS name");
    connector
        .connect(name, TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?)
        .await
}

/// Returns the first certificate `tls`'s server presented.
fn presented(tls: &TlsStream<TcpStream>) -> CertificateDer<'static> {
    let presented = tls.get_ref().1.peer_certificates().and_then(<[_]>::first);
    presented
        .expect("the server presents a certificate")
        .clone()
        .into_owned()
}

/// Sends `request` over `io`, HTTP/1.1, and returns the response.
async fn exchange<T>(io: T, request: http::Request<Full<Bytes>>) -> io::Result<Answer>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let handshake = hyper::client::conn::http1::handshake(TokioIo::new(io)).await;
    let (mut sender, connection) = handshake.map_err(io::Error::other)?;
    tokio::spawn(connection);
    let response = sender
        .send_request(request)
        .await
        .map_err(io::Error::other)?;
    let (parts, body) = response.into_parts();
    let body = body.collect().await.map_err(io::Error::other)?.to_bytes();
    Ok((parts.status, parts.headers, body))
}

/// Returns the ClientHello a client sends for `name`.
fn client_hello(name: &str) -> Vec<u8> {
    let config = Arc::new(client(Arc::new(Any(provider())), b"http/1.1"));
    let name = ServerName::try_from(name.to_owned()).expect("a DNS name");
    let mut connection = rustls::ClientConnection::new(config, name).expect("a connection");
    let mut hello = Vec::new();
    connection
        .write_tls(&mut hello)
        .expect("the ClientHello is written");
    hello
}

/// A verifier that trusts the stand-in's CA at the test locket's time, [`EPOCH`].
#[derive(Debug)]
struct Trusted(Arc<WebPkiServerVerifier>);

impl Trusted {
    /// Returns the verifier that trusts `ca`.
    fn new(ca: &CertificateDer<'static>) -> Trusted {
        let mut roots = RootCertStore::empty();
        roots.add(ca.clone()).expect("the CA is a root");
        let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider());
        Trusted(verifier.build().expect("a verifier"))
    }
}

impl ServerCertVerifier for Trusted {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let at = UnixTime::since_unix_epoch(EPOCH);
        self.0
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, at)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

/// A verifier that takes any certificate and handshake signature, as a CA does of a TLS-ALPN-01
/// challenge's: webpki, which rustls's signature checks parse the certificate with, refuses the
/// challenge certificate's critical `acmeIdentifier`.
#[derive(Debug)]
struct Any(Arc<CryptoProvider>);

impl ServerCertVerifier for Any {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// The validity of the first certificate the stand-in issues.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum First {
    /// From 2025-12-01 to 2026-03-01, as every later one: two thirds of it left at [`EPOCH`].
    Lasting,
    /// From 2025-11-01 to 2026-01-02: less than a third of it left at [`EPOCH`].
    Ending,
}

/// An order at the stand-in.
#[derive(Debug)]
struct Order {
    name: String,
    /// The thumbprint of the account's key (RFC 7638).
    thumbprint: String,
    token: String,
    status: &'static str,
    authorization: &'static str,
    challenge: &'static str,
    chain: Option<String>,
}

/// What the stand-in holds: its accounts' thumbprints, its orders, the chains it issued, and the
/// last nonce.
#[derive(Debug, Default)]
struct Held {
    nonce: u64,
    accounts: Vec<String>,
    orders: Vec<Order>,
    issued: Vec<String>,
}

/// The ACME directory's stand-in at [`ACME`].
#[derive(Debug)]
struct Directory {
    ca: CertifiedIssuer<'static, KeyPair>,
    first: First,
    /// The HTTPS ports of the edges a challenge is validated against.
    validating: Mutex<Vec<u16>>,
    held: Mutex<Held>,
}

/// How long the stand-in tries to validate a challenge, as a CA retries.
const VALIDATING: Duration = Duration::from_secs(10);

/// Returns the URL of `path` at the stand-in.
fn url(path: &str) -> String {
    format!("https://{ACME}/{path}")
}

/// Returns the JSON `field` of a JWS holds, base64url-encoded; `null` where it is empty.
fn decoded(field: &serde_json::Value) -> serde_json::Value {
    let bytes = URL_SAFE_NO_PAD
        .decode(field.as_str().unwrap_or_default())
        .expect("base64url");
    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
}

/// Returns the thumbprint of the P-256 key `jwk` (RFC 7638).
fn thumbprint(jwk: &serde_json::Value) -> String {
    let member = |name: &str| jwk[name].as_str().unwrap_or_default().to_owned();
    let canonical = format!(
        r#"{{"crv":"{}","kty":"{}","x":"{}","y":"{}"}}"#,
        member("crv"),
        member("kty"),
        member("x"),
        member("y"),
    );
    URL_SAFE_NO_PAD.encode(digest(&SHA256, canonical.as_bytes()))
}

impl Directory {
    /// Returns the stand-in, its CA new, which validates challenges against `ports`.
    fn new(first: First, ports: Vec<u16>) -> Directory {
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("no names");
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(DnType::CommonName, "ACME stand-in");
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        params.not_before = rcgen::date_time_ymd(2025, 1, 1);
        params.not_after = rcgen::date_time_ymd(2027, 1, 1);
        let key = KeyPair::generate().expect("a key");
        let ca = CertifiedIssuer::self_signed(params, key).expect("a CA");
        Directory {
            ca,
            first,
            validating: Mutex::new(ports),
            held: Mutex::new(Held::default()),
        }
    }

    /// Validates each challenge from now against `ports` alone.
    fn validate_at(&self, ports: Vec<u16>) {
        *self
            .validating
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = ports;
    }

    /// Returns the CA's certificate.
    fn ca(&self) -> CertificateDer<'static> {
        self.ca.der().clone()
    }

    /// Returns the chains issued, in order.
    fn issued(&self) -> Vec<String> {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .issued
            .clone()
    }

    /// Answers `request` as RFC 8555's resources do.
    fn answer(self: Arc<Self>, request: &http::Request<Bytes>) -> http::Response<Bytes> {
        let path = request.uri().path().trim_start_matches('/').to_owned();
        let segments: Vec<&str> = path.split('/').collect();
        let jws: serde_json::Value = serde_json::from_slice(request.body()).unwrap_or_default();
        let (protected, payload) = (decoded(&jws["protected"]), decoded(&jws["payload"]));
        let index = segments
            .get(1)
            .and_then(|index| index.parse::<usize>().ok());
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        held.nonce += 1;
        let nonce = held.nonce;
        let json = |value: serde_json::Value| (StatusCode::OK, None, value.to_string());
        let (status, location, body) = match (request.method().as_str(), &segments[..], index) {
            ("GET", ["directory"], _) => json(serde_json::json!({
                "newNonce": url("nonce"),
                "newAccount": url("account"),
                "newOrder": url("order"),
            })),
            ("HEAD" | "GET", ["nonce"], _) => (StatusCode::OK, None, String::new()),
            ("POST", ["account"], _) => {
                let thumbprint = thumbprint(&protected["jwk"]);
                let position = held.accounts.iter().position(|held| *held == thumbprint);
                let account = position.unwrap_or_else(|| {
                    held.accounts.push(thumbprint);
                    held.accounts.len() - 1
                });
                let body = serde_json::json!({ "status": "valid" }).to_string();
                (
                    StatusCode::CREATED,
                    Some(url(&format!("account/{account}"))),
                    body,
                )
            }
            ("POST", ["order"], _) => {
                let kid = protected["kid"].as_str().unwrap_or_default();
                let account = kid
                    .rsplit('/')
                    .next()
                    .and_then(|account| account.parse().ok());
                let thumbprint = account.and_then(|account: usize| held.accounts.get(account));
                let order = Order {
                    name: payload["identifiers"][0]["value"]
                        .as_str()
                        .unwrap_or_default()
                        .into(),
                    thumbprint: thumbprint.cloned().unwrap_or_default(),
                    token: format!("token-{}", held.orders.len()),
                    status: "pending",
                    authorization: "pending",
                    challenge: "pending",
                    chain: None,
                };
                held.orders.push(order);
                let index = held.orders.len() - 1;
                let body = order_json(&held.orders[index], index).to_string();
                (
                    StatusCode::CREATED,
                    Some(url(&format!("order/{index}"))),
                    body,
                )
            }
            ("POST", ["order", _], Some(index)) if index < held.orders.len() => {
                json(order_json(&held.orders[index], index))
            }
            ("POST", ["authz", _], Some(index)) if index < held.orders.len() => {
                let order = &held.orders[index];
                json(serde_json::json!({
                    "identifier": { "type": "dns", "value": order.name },
                    "status": order.authorization,
                    "challenges": [challenge_json(order, index)],
                }))
            }
            ("POST", ["challenge", _], Some(index)) if index < held.orders.len() => {
                if held.orders[index].challenge == "pending" {
                    held.orders[index].challenge = "processing";
                    tokio::spawn(Arc::clone(&self).validate(index));
                }
                json(challenge_json(&held.orders[index], index))
            }
            ("POST", ["finalize", _], Some(index)) if index < held.orders.len() => {
                if held.orders[index].status != "ready" {
                    let problem = serde_json::json!({
                        "type": "urn:ietf:params:acme:error:orderNotReady",
                        "detail": "the order is not ready",
                    });
                    (StatusCode::FORBIDDEN, None, problem.to_string())
                } else {
                    let csr = payload["csr"].as_str().unwrap_or_default();
                    let csr = URL_SAFE_NO_PAD.decode(csr).expect("a CSR in base64url");
                    let ending = self.first == First::Ending && held.issued.is_empty();
                    let chain = self.issue(csr, ending);
                    held.issued.push(chain.clone());
                    held.orders[index].chain = Some(chain);
                    held.orders[index].status = "valid";
                    json(order_json(&held.orders[index], index))
                }
            }
            ("POST", ["certificate", _], Some(index)) => {
                let chain = held.orders.get(index).and_then(|order| order.chain.clone());
                (StatusCode::OK, None, chain.unwrap_or_default())
            }
            _ => (StatusCode::NOT_FOUND, None, String::new()),
        };
        drop(held);
        let mut response = http::Response::builder()
            .status(status)
            .header("replay-nonce", format!("nonce-{nonce}"))
            .header(http::header::CONTENT_TYPE, "application/json");
        if let Some(location) = location {
            response = response.header(LOCATION, location);
        }
        response.body(Bytes::from(body)).expect("a response")
    }

    /// Returns the chain of the certificate the request `csr` asks for, signed by the CA and
    /// near its end where `ending`, and the CA's certificate.
    fn issue(&self, csr: Vec<u8>, ending: bool) -> String {
        let csr = CertificateSigningRequestDer::from(csr);
        let mut request = CertificateSigningRequestParams::from_der(&csr).expect("a request");
        let (from, to) = if ending {
            (
                rcgen::date_time_ymd(2025, 11, 1),
                rcgen::date_time_ymd(2026, 1, 2),
            )
        } else {
            (
                rcgen::date_time_ymd(2025, 12, 1),
                rcgen::date_time_ymd(2026, 3, 1),
            )
        };
        request.params.not_before = from;
        request.params.not_after = to;
        let certificate = request.signed_by(&*self.ca).expect("the CA signs");
        format!("{}{}", certificate.pem(), self.ca.pem())
    }

    /// Validates the TLS-ALPN-01 challenge of the order `index` against the ports it validates
    /// at, for [`VALIDATING`]: valid once one presents the digest of the key authorization in its
    /// certificate's `acmeIdentifier`.
    async fn validate(self: Arc<Self>, index: usize) {
        let (name, authorization) = {
            let held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
            let order = &held.orders[index];
            (
                order.name.clone(),
                format!("{}.{}", order.token, order.thumbprint),
            )
        };
        let expected = digest(&SHA256, authorization.as_bytes());
        let ports = self
            .validating
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let deadline = tokio::time::Instant::now() + VALIDATING;
        let mut valid = false;
        while !valid && tokio::time::Instant::now() < deadline {
            for &port in &ports {
                if let Ok(answered) = answered(port, &name).await
                    && answered == expected.as_ref()
                {
                    valid = true;
                    break;
                }
            }
            if !valid {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let order = &mut held.orders[index];
        (order.authorization, order.challenge, order.status) = if valid {
            ("valid", "valid", "ready")
        } else {
            ("invalid", "invalid", "invalid")
        };
    }
}

/// Returns the JSON of `order`, at `index`.
fn order_json(order: &Order, index: usize) -> serde_json::Value {
    let mut json = serde_json::json!({
        "status": order.status,
        "identifiers": [{ "type": "dns", "value": order.name }],
        "authorizations": [url(&format!("authz/{index}"))],
        "finalize": url(&format!("finalize/{index}")),
    });
    if order.chain.is_some() {
        json["certificate"] = url(&format!("certificate/{index}")).into();
    }
    json
}

/// Returns the JSON of `order`'s challenge, at `index`.
fn challenge_json(order: &Order, index: usize) -> serde_json::Value {
    serde_json::json!({
        "type": "tls-alpn-01",
        "url": url(&format!("challenge/{index}")),
        "token": order.token,
        "status": order.challenge,
    })
}

/// Returns the digest the certificate presented for `name` at `port`, offered `acme-tls/1`,
/// carries in its `acmeIdentifier`.
async fn answered(port: u16, name: &str) -> io::Result<Vec<u8>> {
    let tls = tls(port, name, b"acme-tls/1", Arc::new(Any(provider()))).await?;
    let presented = presented(&tls);
    let (_, certificate) = x509_parser::parse_x509_certificate(&presented)
        .map_err(|error| io::Error::other(error.to_string()))?;
    let extensions = certificate.extensions().iter();
    let mut identifier =
        extensions.filter(|extension| extension.oid.to_id_string() == ACME_IDENTIFIER);
    let extension = identifier
        .next()
        .ok_or_else(|| io::Error::other("no acmeIdentifier"))?;
    let digest = extension.value.strip_prefix(&[0x04, 0x20]);
    digest
        .map(<[u8]>::to_vec)
        .ok_or_else(|| io::Error::other("acmeIdentifier is no digest"))
}

/// The ports an edge listens on.
#[derive(Debug, Clone, Copy)]
struct Ports {
    https: u16,
    http: u16,
}

impl Ports {
    /// Returns two ports of loopback no socket holds now.
    fn free() -> Ports {
        Ports {
            https: free(),
            http: free(),
        }
    }

    /// Returns the settings of an edge on these ports that orders from the stand-in and passes
    /// [`PASSED`] through to `upstream`.
    fn settings(self, upstream: u16) -> BTreeMap<String, Setting> {
        let value = |value: String| Setting::Value(value);
        BTreeMap::from([
            (reverse_proxy::DIRECTORY.to_owned(), value(url("directory"))),
            (
                reverse_proxy::HTTPS.to_owned(),
                value(self.https.to_string()),
            ),
            (reverse_proxy::HTTP.to_owned(), value(self.http.to_string())),
            (
                reverse_proxy::PASS_THROUGH.to_owned(),
                value(format!("{PASSED} = 127.0.0.1:{upstream}")),
            ),
        ])
    }
}

/// A test locket running the edge, `site` and each host's `log`, and the stand-in.
struct Test {
    locket: Locket,
    logs: BTreeMap<String, log::native::Component>,
    /// The declaration the hosts were last handed.
    declaration: Declaration,
    acme: Arc<Directory>,
    edge: Ports,
    west: Ports,
    /// The listener [`PASSED`] is passed through to.
    upstream: TcpListener,
    _directory: tempfile::TempDir,
}

/// Returns the running locket, the first certificate the stand-in issues `first`, and `build`
/// applied to its builder.
async fn built(first: First, build: impl FnOnce(Builder) -> Builder) -> Test {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let logs: BTreeMap<String, log::native::Component> = HOSTS
        .iter()
        .map(|&host| {
            let log = log::native::Component::new(host, directory.path().join(host), now);
            (host.to_owned(), log)
        })
        .collect();
    let (edge, west) = (Ports::free(), Ports::free());
    let upstream = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a listener");
    let port = upstream.local_addr().expect("a bound address").port();
    let acme = Arc::new(Directory::new(first, vec![edge.https, west.https]));
    let (made, held, answering) = (logs.clone(), logs.clone(), Arc::clone(&acme));
    let mut builder = Locket::builder()
        .seed(14)
        .host(EDGE)
        .host(WEST)
        .host(STORE)
        .stores(&[STORE])
        .native(&HOSTS, native::log(), move |host: &str| made[host].clone())
        .native(&HOSTS, native::blob(), move |host: &str| {
            blob::Component::new(host, held[host].log())
        })
        .native(&HOSTS, World::default(), |_: &str| Probe)
        .edit(TEST, |test| test.grants.topics = granted())
        .vendor(ACME, move |request| {
            std::future::ready(Arc::clone(&answering).answer(&request))
        });
    for (component, directory) in [("site", "examples/site"), ("prover", "examples/prover")] {
        let requirements = requirements(directory);
        for (topic, &keep) in &requirements.topics {
            builder = builder.topic(topic, keep);
        }
        builder = builder.component(component, wasm(component), &[EDGE]).edit(
            component,
            move |component| {
                component.memory = requirements.memory;
                component.grants = requirements.grants;
            },
        );
    }
    builder = builder.edit("site", |site| {
        site.names = vec![APP.into()];
        site.access = vec![Access::Public];
    });
    for (name, hosts, ports) in [(PROXY, &[EDGE][..], edge), (SECOND, &[][..], west)] {
        let requirements = requirements("components/reverse-proxy");
        builder = builder
            .component(name, wasm(PROXY), hosts)
            .edit(name, move |proxy| {
                proxy.memory = requirements.memory;
                proxy.grants = requirements.grants;
                proxy.grants.sockets = Sockets {
                    listen: vec![ports.https, ports.http],
                    loopback: Vec::new(),
                    connect: vec![format!("127.0.0.1:{port}")],
                };
                proxy.grants.http = vec![ACME.into()];
                proxy.settings = ports.settings(port);
            });
    }
    let locket = build(builder).build().await;
    let mut test = Test {
        declaration: locket.declaration().clone(),
        locket,
        logs,
        acme,
        edge,
        west,
        upstream,
        _directory: directory,
    };
    let keys = vec![*SecretKey::from_bytes(&ISSUER).public().as_bytes()];
    test.declare(|declaration| {
        declaration.issuer = Some(Issuer {
            component: locket::Name::from_static(TEST),
            keys,
        });
    })
    .await;
    within(60, test.locket.running()).await;
    test
}

impl Test {
    /// Appends `value` at `key` of `topic`, as the test's own component.
    async fn put(&self, topic: &str, key: &str, value: Vec<u8>) {
        let log = self.logs[EDGE].log();
        let put = || Put {
            topic: named(topic),
            key: key.to_owned(),
            value: Some(value.clone()),
            when: None,
        };
        until(|| log.append(TEST, vec![put()])).await;
    }

    /// Hands every host the declaration `edit` makes of the last one, its serial one above, and
    /// publishes it on `locket:declaration@1`.
    async fn declare(&mut self, edit: impl FnOnce(&mut Declaration)) {
        edit(&mut self.declaration);
        self.declaration.serial += 1;
        self.locket.declare(&self.declaration);
        let signed = locket::encode(&self.locket.sign(&self.declaration));
        self.put(&Signed::TOPIC, "", signed).await;
    }

    /// Returns the newest event of the edge on `host`'s certificate of `name`.
    async fn certificate(&self, host: &str, name: &str) -> Option<Certificate> {
        let (log, topic) = (self.logs[EDGE].log(), Certificate::TOPIC);
        let key = certificate::Key {
            host: host.into(),
            name: name.into(),
        }
        .to_string();
        let event = until(|| log.get(TEST, &topic, &key)).await;
        let value = event.and_then(|event| event.value)?;
        Some(locket::decode(&value).expect("a certificate"))
    }

    /// Returns the chain of the edge on `host`'s certificate of `name`, once one is issued and
    /// no order of it is in flight.
    async fn issued(&self, host: &str, name: &str) -> String {
        let issued = |certificate: &Option<Certificate>| {
            certificate
                .as_ref()
                .is_some_and(|held| held.chain.is_some() && held.challenge.is_none())
        };
        let certificate = once(|| self.certificate(host, name), issued).await;
        certificate
            .and_then(|held| held.chain)
            .expect("a chain is issued")
    }

    /// Waits until `component` runs on `host`, or no longer does, as `running` says.
    async fn runs(&self, component: &str, host: &str, running: bool) {
        let runs = || {
            let status = self.locket.host(host).status();
            let state = status.components.get(component);
            std::future::ready(state == Some(&locket::kernel::State::Running))
        };
        once(runs, |runs| *runs == running).await;
    }

    /// Hands every host a declaration that places `component` on `hosts`.
    async fn place(&mut self, component: &str, hosts: &[&str]) {
        let hosts: Vec<locket::Name> = hosts
            .iter()
            .map(|&host| host.parse().expect("a name"))
            .collect();
        self.declare(|declaration| {
            let placed = declaration
                .components
                .get_mut(component)
                .expect("a declared component");
            placed.hosts = hosts;
        })
        .await;
    }

    /// Sends `request` over TLS to the HTTPS port of `port`, for the name its `Host` states,
    /// trusting the stand-in's CA; returns the response and the certificate presented.
    async fn send(
        &self,
        port: u16,
        request: http::request::Builder,
    ) -> io::Result<(Answer, CertificateDer<'static>)> {
        let request = request.body(Full::new(Bytes::new())).expect("a request");
        let name = request.headers()[HOST].to_str().expect("a name").to_owned();
        let trusted = Arc::new(Trusted::new(&self.acme.ca()));
        let tls = tls(port, &name, b"http/1.1", trusted).await?;
        let presented = presented(&tls);
        Ok((exchange(tls, request).await?, presented))
    }

    /// Sends what `request` builds to the edge on [`EDGE`], again until a connection is served:
    /// until the edge listens and holds a certificate.
    async fn served(
        &self,
        request: impl Fn() -> http::request::Builder,
    ) -> (Answer, CertificateDer<'static>) {
        self.served_at(self.edge.https, request).await
    }

    /// Sends what `request` builds to the HTTPS port `port`, again until a connection is
    /// served.
    async fn served_at(
        &self,
        port: u16,
        request: impl Fn() -> http::request::Builder,
    ) -> (Answer, CertificateDer<'static>) {
        until(|| self.send(port, request())).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_for_a_name_over_tls_reaches_the_component_the_name_belongs_to_and_its_answer_returns()
 {
    let test = built(First::Lasting, |builder| builder).await;
    let ((status, _, page), _) = test.served(|| get(APP, "/")).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&page);
    assert!(page.contains("<h1>Proofs</h1>"), "{page}");
}

#[tokio::test(flavor = "multi_thread")]
async fn each_of_two_edges_obtains_and_serves_its_own_certificate_for_one_name_and_an_edge_restarted_does_not_order_again()
 {
    let mut test = built(First::Lasting, |builder| {
        builder.edit(SECOND, |second| {
            second.hosts = vec![locket::Name::from_static(WEST)]
        })
    })
    .await;
    let (_, at_edge) = test.served(|| get(APP, "/")).await;
    let (_, at_west) = test.served_at(test.west.https, || get(APP, "/")).await;
    let (edge, west) = (test.issued(EDGE, APP).await, test.issued(WEST, APP).await);
    assert_eq!((at_edge, at_west), (leaf(&edge), leaf(&west)));
    assert_ne!(edge, west, "each edge's certificate is its own");
    assert_eq!(test.acme.issued().len(), 2);
    test.place(PROXY, &[]).await;
    test.runs(PROXY, EDGE, false).await;
    test.place(PROXY, &[EDGE]).await;
    test.runs(PROXY, EDGE, true).await;
    let (_, restarted) = test.served(|| get(APP, "/")).await;
    assert_eq!(restarted, leaf(&edge));
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        test.acme.issued().len(),
        2,
        "the restarted edge orders nothing"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edge_answers_the_challenge_of_another_edge_s_order() {
    let mut test = built(First::Lasting, |builder| {
        builder
            .edit(PROXY, |proxy| proxy.hosts = Vec::new())
            .edit(SECOND, |second| {
                second.hosts = vec![locket::Name::from_static(WEST)]
            })
    })
    .await;
    test.issued(WEST, APP).await;
    test.acme.validate_at(vec![test.west.https]);
    test.place(PROXY, &[EDGE]).await;
    let chain = test.issued(EDGE, APP).await;
    let (_, presented) = test.served(|| get(APP, "/")).await;
    assert_eq!(presented, leaf(&chain));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_s_token_in_a_cookie_reaches_the_handler_as_locket_principal_a_request_with_none_is_anonymous_and_a_client_s_own_locket_principal_is_not_believed()
 {
    let test = built(First::Lasting, |builder| builder).await;
    let cookie = format!("theme=dark; {}={}", locket::SESSION, token(ALICE));
    let page = |answer: &Answer| String::from_utf8_lossy(&answer.2).into_owned();
    let (person, _) = test
        .served(|| get(APP, "/").header(COOKIE, cookie.as_str()))
        .await;
    assert_eq!(person.0, StatusCode::OK);
    assert!(
        page(&person).contains("<code>person:alice@example.org</code>"),
        "{}",
        page(&person)
    );
    let (anonymous, _) = test.served(|| get(APP, "/")).await;
    assert!(
        page(&anonymous).contains("<code>anonymous</code>"),
        "{}",
        page(&anonymous)
    );
    let forged = || get(APP, "/").header(locket::PRINCIPAL, "person:alice@example.org");
    let (forged, _) = test.served(forged).await;
    assert!(
        page(&forged).contains("<code>anonymous</code>"),
        "{}",
        page(&forged)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_ordinary_software_serves_is_passed_through_to_its_port_bytes_untouched() {
    let test = built(First::Lasting, |builder| builder).await;
    test.upstream
        .set_nonblocking(true)
        .expect("a non-blocking listener");
    let upstream = test.upstream.try_clone().expect("the listener is shared");
    let upstream = tokio::net::TcpListener::from_std(upstream).expect("a listener of tokio");
    let sent = [client_hello(PASSED), b"and the bytes after it".to_vec()].concat();
    let mut client = until(|| TcpStream::connect((Ipv4Addr::LOCALHOST, test.edge.https))).await;
    client.write_all(&sent).await.expect("the client writes");
    let (mut software, _) = within(60, upstream.accept())
        .await
        .expect("the software accepts");
    let mut received = vec![0; sent.len()];
    within(60, software.read_exact(&mut received))
        .await
        .expect("the software reads");
    assert_eq!(received, sent);
    software
        .write_all(b"from the software")
        .await
        .expect("the software writes");
    software.shutdown().await.expect("the software closes");
    let mut returned = Vec::new();
    within(60, client.read_to_end(&mut returned))
        .await
        .expect("the client reads");
    assert_eq!(returned, b"from the software");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_the_declaration_does_not_state_is_refused_in_the_handshake() {
    let test = built(First::Lasting, |builder| builder).await;
    test.served(|| get(APP, "/")).await;
    let trusted = Arc::new(Trusted::new(&test.acme.ca()));
    let refused = tls(test.edge.https, UNKNOWN, b"http/1.1", trusted).await;
    let error = refused.expect_err("the handshake is refused");
    let tls = error
        .get_ref()
        .and_then(|error| error.downcast_ref::<rustls::Error>());
    assert!(
        matches!(tls, Some(rustls::Error::AlertReceived(_))),
        "{error:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn port_80_redirects_to_https() {
    let test = built(First::Lasting, |builder| builder).await;
    let plain = || async {
        let tcp = TcpStream::connect((Ipv4Addr::LOCALHOST, test.edge.http)).await?;
        let request = get(APP, "/a?b=c")
            .body(Full::new(Bytes::new()))
            .expect("a request");
        exchange(tcp, request).await
    };
    let (status, headers, _) = until(plain).await;
    assert_eq!(status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(headers[LOCATION], "https://app.example.org/a?b=c");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_response_s_stream_of_50_mib_passes_through_the_proxy_bounded_to_its_memory() {
    const MEMORY: u64 = 32 << 20;
    let test = built(First::Lasting, |builder| {
        builder.edit(PROXY, |proxy| proxy.memory = MEMORY)
    })
    .await;
    let bytes: Vec<u8> = (0..LARGE).map(|index| (index % 251) as u8).collect();
    let store = test.locket.host(EDGE).store().expect("the kernel runs");
    let added = store
        .blobs()
        .add_bytes(bytes.clone())
        .with_tag()
        .await
        .expect("the store adds");
    let object = Object {
        hash: Hash(*added.hash.as_bytes()),
        size: LARGE as u64,
    };
    test.put(&TRANSCRIPTS, "large.bin", locket::encode(&object))
        .await;
    let proof = Proof {
        workload: "large".into(),
        steps: 1,
        transcript: "large.bin".into(),
        requester: Principal::Anonymous.to_string(),
    };
    test.put(&Proof::TOPIC, "large", locket::encode(&proof))
        .await;
    let ((status, _, body), _) = test.served(|| get(APP, "/transcript/large")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(LARGE as u64 > MEMORY);
    assert_eq!(body.len(), LARGE);
    assert!(body == bytes, "the body is the object's bytes");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_close_to_its_end_is_replaced_and_connections_are_served_throughout() {
    let test = built(First::Ending, |builder| builder).await;
    let ((status, ..), mut presented) = test.served(|| get(APP, "/")).await;
    assert_eq!(status, StatusCode::OK);
    let mut seen = vec![presented.clone()];
    let replaced = |issued: &Vec<String>| issued.len() == 2;
    let issued = once(|| std::future::ready(test.acme.issued()), replaced).await;
    let (ending, lasting) = (leaf(&issued[0]), leaf(&issued[1]));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while presented != lasting {
        assert!(
            tokio::time::Instant::now() < deadline,
            "never served: {seen:?}"
        );
        let ((status, ..), next) = test
            .send(test.edge.https, get(APP, "/"))
            .await
            .expect("served");
        assert_eq!(status, StatusCode::OK);
        presented = next;
        seen.push(presented.clone());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        seen.iter().all(|seen| *seen == ending || *seen == lasting),
        "{seen:?}"
    );
    assert_eq!(test.issued(EDGE, APP).await, issued[1]);
}

/// Returns whether `interface` is of `wasi:cli`, `wasi:clocks` or `wasi:random`, at any version:
/// the kernel serves them to every component with no grant, and Rust's std imports them.
fn served(interface: &str) -> bool {
    ["wasi:cli/", "wasi:clocks/", "wasi:random/"]
        .iter()
        .any(|package| interface.starts_with(package))
}

/// Returns the interfaces `world.wit` in `directory` imports and exports, but those [`served`]
/// names.
fn stated(directory: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut resolve = Resolve::default();
    let (package, _) = resolve
        .push_dir(source(directory))
        .expect("the world resolves");
    let world = resolve
        .select_world(&[package], None)
        .expect("the package states one world");
    let world = &resolve.worlds[world];
    let interface = |(key, item): (&WorldKey, &WorldItem)| {
        matches!(item, WorldItem::Interface { .. }).then(|| resolve.name_world_key(key))
    };
    let unserved = |interface: &String| !served(interface);
    let imports = world
        .imports
        .iter()
        .filter_map(interface)
        .filter(unserved)
        .collect();
    let exports = world
        .exports
        .iter()
        .filter_map(interface)
        .filter(unserved)
        .collect();
    (imports, exports)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_built_component_imports_and_exports_exactly_what_its_world_wit_states() {
    let locket = Locket::builder()
        .host(STORE)
        .component(PROXY, wasm(PROXY), &[])
        .build()
        .await;
    let unserved = |interfaces: &[String]| -> BTreeSet<String> {
        interfaces
            .iter()
            .filter(|interface| !served(interface))
            .cloned()
            .collect()
    };
    let built = &locket.declaration().components[PROXY].world;
    let built = (unserved(&built.imports), unserved(&built.exports));
    assert_eq!(
        built,
        stated("components/reverse-proxy"),
        "the built component, then its world.wit"
    );
}
