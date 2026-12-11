//! The ACME directory's stand-in ([`Directory`]), and TLS as a client and a CA speak it to an
//! edge.
//!
//! No established crate serves ACME in process: the stand-in is RFC 8555's resources for the
//! requests instant-acme sends, validates TLS-ALPN-01 against the edges' HTTPS ports as a CA does,
//! retrying for [`VALIDATING`], and issues from a CA of its own, which a client trusts at the test
//! locket's time ([`Trusted`]).

use std::io;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::EPOCH;
use aws_lc_rs::digest::{SHA256, digest};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use http::header::LOCATION;
use http::{HeaderMap, StatusCode};
use http_body_util::{BodyExt as _, Full};
use hyper_util::rt::TokioIo;
use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, CertifiedIssuer, DnType,
    IsCa, KeyPair, KeyUsagePurpose,
};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, CertificateSigningRequestDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

/// A response: its status, its headers and its body.
pub type Answer = (StatusCode, HeaderMap, Bytes);

/// The host of the ACME directory's stand-in.
pub const ACME: &str = "acme.example.org";

/// The object identifier of the `acmeIdentifier` extension (RFC 8737).
pub(crate) const ACME_IDENTIFIER: &str = "1.3.6.1.5.5.7.1.31";

/// Returns the first certificate of `chain`, as PEM.
pub fn leaf(chain: &str) -> CertificateDer<'static> {
    let first = CertificateDer::pem_slice_iter(chain.as_bytes()).next();
    first
        .expect("a chain holds a certificate")
        .expect("a chain is PEM")
}

/// Returns rustls's aws-lc-rs provider, which the edge's TLS takes.
pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// Returns a client's TLS, offering `alpn` and trusting what `verifier` verifies.
pub(crate) fn client(verifier: Arc<dyn ServerCertVerifier>, alpn: &[u8]) -> ClientConfig {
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
pub async fn tls(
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
pub(crate) fn presented(tls: &TlsStream<TcpStream>) -> CertificateDer<'static> {
    let presented = tls.get_ref().1.peer_certificates().and_then(<[_]>::first);
    presented
        .expect("the server presents a certificate")
        .clone()
        .into_owned()
}

/// Sends `request` over `io`, HTTP/1.1, and returns the response.
pub(crate) async fn exchange<T>(io: T, request: http::Request<Full<Bytes>>) -> io::Result<Answer>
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
pub fn client_hello(name: &str) -> Vec<u8> {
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
pub struct Trusted(Arc<WebPkiServerVerifier>);

impl Trusted {
    /// Returns the verifier that trusts `ca`.
    pub fn new(ca: &CertificateDer<'static>) -> Trusted {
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
pub(crate) struct Any(Arc<CryptoProvider>);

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

/// The validity of the first certificate the stand-in issues of each name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum First {
    /// From 2025-12-01 to 2026-03-01, as every later one: two thirds of it left at [`EPOCH`].
    Lasting,
    /// From 2025-11-01 to 2026-01-02: less than a third of it left at [`EPOCH`].
    Ending,
}

/// An order at the stand-in.
#[derive(Debug)]
pub(crate) struct Order {
    name: String,
    /// The thumbprint of the account's key (RFC 7638).
    thumbprint: String,
    token: String,
    status: &'static str,
    authorization: &'static str,
    challenge: &'static str,
    chain: Option<String>,
    /// The request of the certificate its finalization holds, while it is held.
    held: Option<Vec<u8>>,
}

/// What the stand-in holds: its accounts' thumbprints, its orders, the chains it issued, the
/// last nonce, and whether finalizations are held.
#[derive(Debug, Default)]
pub(crate) struct Held {
    nonce: u64,
    accounts: Vec<String>,
    orders: Vec<Order>,
    issued: Vec<String>,
    holding: bool,
}

/// The ACME directory's stand-in at [`ACME`].
#[derive(Debug)]
pub struct Directory {
    ca: CertifiedIssuer<'static, KeyPair>,
    first: First,
    /// The HTTPS ports of the edges a challenge is validated against.
    validating: Mutex<Vec<u16>>,
    held: Mutex<Held>,
}

/// How long the stand-in tries to validate a challenge, as a CA retries.
pub const VALIDATING: Duration = Duration::from_secs(10);

/// Returns the URL of `path` at the stand-in.
pub(crate) fn url(path: &str) -> String {
    format!("https://{ACME}/{path}")
}

/// Returns the JSON `field` of a JWS holds, base64url-encoded; `null` where it is empty.
pub(crate) fn decoded(field: &serde_json::Value) -> serde_json::Value {
    let bytes = URL_SAFE_NO_PAD
        .decode(field.as_str().unwrap_or_default())
        .expect("base64url");
    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
}

/// Returns the thumbprint of the P-256 key `jwk` (RFC 7638).
pub(crate) fn thumbprint(jwk: &serde_json::Value) -> String {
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
    pub fn new(first: First, ports: Vec<u16>) -> Directory {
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
    pub fn validate_at(&self, ports: Vec<u16>) {
        *self
            .validating
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = ports;
    }

    /// Returns the CA's certificate.
    pub fn ca(&self) -> CertificateDer<'static> {
        self.ca.der().clone()
    }

    /// Returns the chains issued, in order.
    pub fn issued(&self) -> Vec<String> {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .issued
            .clone()
    }

    /// Answers `request` as RFC 8555's resources do.
    pub(crate) fn answer(self: Arc<Self>, request: &http::Request<Bytes>) -> http::Response<Bytes> {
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
                    held: None,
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
                    if held.holding {
                        held.orders[index].status = "processing";
                        held.orders[index].held = Some(csr);
                    } else {
                        self.finalize(&mut held, index, csr);
                    }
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

    /// Holds each order's finalization from now until [`Directory::release`]: the order is
    /// processing, and issues no certificate.
    pub fn hold(&self) {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .holding = true;
    }

    /// Finalizes each order held; finalizations after are not held.
    pub fn release(&self) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        held.holding = false;
        for index in 0..held.orders.len() {
            if let Some(csr) = held.orders[index].held.take() {
                self.finalize(&mut held, index, csr);
            }
        }
    }

    /// Finalizes the order `index` of `held`: issues the certificate the request `csr` asks for,
    /// the first of its name near its end where the stand-in's first is [`First::Ending`].
    fn finalize(&self, held: &mut Held, index: usize, csr: Vec<u8>) {
        let name = &held.orders[index].name;
        let issued = (held.orders.iter()).any(|order| order.name == *name && order.chain.is_some());
        let ending = self.first == First::Ending && !issued;
        let chain = self.issue(csr, ending);
        held.issued.push(chain.clone());
        held.orders[index].chain = Some(chain);
        held.orders[index].status = "valid";
    }

    /// Returns the chain of the certificate the request `csr` asks for, signed by the CA and
    /// near its end where `ending`, and the CA's certificate.
    pub(crate) fn issue(&self, csr: Vec<u8>, ending: bool) -> String {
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
pub(crate) fn order_json(order: &Order, index: usize) -> serde_json::Value {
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
pub(crate) fn challenge_json(order: &Order, index: usize) -> serde_json::Value {
    serde_json::json!({
        "type": "tls-alpn-01",
        "url": url(&format!("challenge/{index}")),
        "token": order.token,
        "status": order.challenge,
    })
}

/// Returns the digest the certificate presented for `name` at `port`, offered `acme-tls/1`,
/// carries in its `acmeIdentifier`.
pub(crate) async fn answered(port: u16, name: &str) -> io::Result<Vec<u8>> {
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
