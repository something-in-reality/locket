//! The stand-in for the ACME directory ([`Directory`]), and the TLS that a client and a CA use to
//! connect to an edge.
//!
//! No established crate serves ACME in process, so the stand-in implements the RFC 8555
//! resources for the requests that instant-acme sends. It accepts a POST only if its JWS is
//! signed with ES256 by the key it names (a new account's `jwk` or an account's `kid`), for the
//! URL it is sent to, with a nonce the stand-in issued and no request has used. It accepts a
//! request for an order only from the account that placed it, and a finalization only if the CSR
//! requests the order's name and nothing else. It validates TLS-ALPN-01 against the edges'
//! addresses on port 443 as a CA does, connecting from the internet over the simulation's network,
//! and retrying for [`VALIDATING`]. It issues certificates from a CA whose Ed25519 key is derived
//! from the simulation's seed, so a chain depends only on the seed and the request, and a client
//! trusts it at the test locket's time ([`Trusted`]). The same CA issues the certificate of the
//! internet's services (`Directory::server`), which the edge trusts through its setting `roots`.

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use crate::EPOCH;
use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED, Ed25519KeyPair, UnparsedPublicKey};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use http::header::LOCATION;
use http::{HeaderMap, Method, StatusCode};
use http_body_util::{BodyExt as _, Full};
use hyper_util::rt::TokioIo;
use parking_lot::Mutex;
use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, CertifiedIssuer, DnType,
    IsCa, KeyPair, KeyUsagePurpose, SanType,
};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{
    CertificateDer, CertificateSigningRequestDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName,
    UnixTime,
};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, ServerConfig, SignatureScheme};
use serde_json::{Value, json};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::internet::{INTERNET, Net};

/// A response's status, headers and body.
pub type Answer = (StatusCode, HeaderMap, Bytes);

/// The host of the ACME directory stand-in.
pub const ACME: &str = "acme.example.org";

/// The object identifier of the `acmeIdentifier` extension (RFC 8737).
pub(crate) const ACME_IDENTIFIER: &str = "1.3.6.1.5.5.7.1.31";

/// Returns the first certificate of the PEM `chain`.
///
/// # Panics
///
/// Panics if `chain` does not begin with a PEM certificate.
pub fn leaf(chain: &str) -> CertificateDer<'static> {
    let first = CertificateDer::pem_slice_iter(chain.as_bytes()).next();
    first
        .expect("a chain holds a certificate")
        .expect("a chain is PEM")
}

/// Returns rustls's aws-lc-rs provider, which the edge's TLS uses.
pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// Returns a client TLS configuration that offers `alpn` and trusts the certificates `verifier`
/// accepts.
pub(crate) fn client(verifier: Arc<dyn ServerCertVerifier>, alpn: &[u8]) -> ClientConfig {
    let mut config = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs supports TLS 1.3 and 1.2")
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    config.alpn_protocols = vec![alpn.to_vec()];
    config
}

/// Opens a TLS connection from the internet to `address` on `net` for `name`, offering `alpn` and
/// trusting the certificates `verifier` accepts.
async fn tls(
    net: &Net,
    address: SocketAddr,
    name: &str,
    alpn: &[u8],
    verifier: Arc<dyn ServerCertVerifier>,
) -> io::Result<TlsStream<Box<dyn crate::internet::Io>>> {
    let connector = TlsConnector::from(Arc::new(client(verifier, alpn)));
    let name = ServerName::try_from(name.to_owned()).expect("a DNS name");
    let connection = net.connect(INTERNET, address)?;
    connector.connect(name, connection.io).await
}

/// Returns the first certificate presented by the server of `tls`.
fn presented<T>(tls: &TlsStream<T>) -> CertificateDer<'static> {
    let presented = tls.get_ref().1.peer_certificates().and_then(<[_]>::first);
    presented
        .expect("the server presents a certificate")
        .clone()
        .into_owned()
}

/// Sends `request` over `io` using HTTP/1.1 and returns the response.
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
///
/// # Panics
///
/// Panics if `name` is not a DNS name.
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
    /// Creates a verifier that trusts `ca`.
    ///
    /// # Panics
    ///
    /// Panics if rustls does not accept `ca` as a root.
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

/// A verifier that accepts any certificate and handshake signature, as a CA does when validating
/// a TLS-ALPN-01 challenge. rustls's signature checks parse the certificate with webpki, which
/// rejects the critical `acmeIdentifier` extension of a challenge certificate.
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

/// The validity period of the first certificate the stand-in issues for each name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum First {
    /// From 2025-12-01 to 2026-03-01, the same as every later certificate. Two thirds of the
    /// period remain at [`EPOCH`].
    Lasting,
    /// From 2025-11-01 to 2026-01-02. Less than a third of the period remains at [`EPOCH`].
    Ending,
}

/// An order placed with the stand-in.
#[derive(Debug)]
pub(crate) struct Order {
    /// The index of the account that placed the order.
    account: usize,
    name: String,
    token: String,
    status: &'static str,
    authorization: &'static str,
    challenge: &'static str,
    chain: Option<String>,
    /// The certificate request of the order's finalization, while the finalization is paused.
    pending: Option<Vec<u8>>,
}

/// The stand-in's state: the accounts' keys as JWKs, the orders, the issued chains, the number of
/// nonces issued and the ones not yet used, and whether finalizations are paused.
#[derive(Debug, Default)]
pub(crate) struct Inner {
    nonces: u64,
    unused: BTreeSet<String>,
    accounts: Vec<Value>,
    orders: Vec<Order>,
    issued: Vec<String>,
    holding: bool,
}

impl Inner {
    /// Returns a new nonce, which a single request may use.
    fn nonce(&mut self) -> String {
        self.nonces += 1;
        let nonce = format!("nonce-{}", self.nonces);
        self.unused.insert(nonce.clone());
        nonce
    }
}

/// A response from the stand-in: its status, its location if it created a resource, and its body.
type Answered = (StatusCode, Option<String>, String);

/// Returns the problem document (RFC 8555 section 6.7) for the error `kind` with `status`.
fn problem(status: StatusCode, kind: &str, detail: &str) -> Answered {
    let problem = json!({
        "type": format!("urn:ietf:params:acme:error:{kind}"),
        "detail": detail,
        "status": status.as_u16(),
    });
    (status, None, problem.to_string())
}

/// Returns the problem for a malformed request, with `detail`.
fn malformed(detail: &str) -> Answered {
    problem(StatusCode::BAD_REQUEST, "malformed", detail)
}

/// The signer of a request: the key of the account the request creates, or the index of an
/// existing account.
enum Signer {
    Key(Value),
    Account(usize),
}

/// The addresses a challenge is validated against: the edges' addresses on port 443.
type Validating = Arc<dyn Fn() -> Vec<SocketAddr> + Send + Sync>;

/// The stand-in for the ACME directory at [`ACME`].
pub struct Directory {
    ca: CertifiedIssuer<'static, KeyPair>,
    /// The key of the internet's services, whose certificate the CA issues.
    served: KeyPair,
    first: First,
    validating: Mutex<Validating>,
    inner: Mutex<Inner>,
}

impl fmt::Debug for Directory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Directory")
            .field("first", &self.first)
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}

/// How long the stand-in retries validating a challenge, as a CA does.
pub const VALIDATING: Duration = Duration::from_secs(10);

/// Returns the URL of `path` at the stand-in.
pub(crate) fn url(path: &str) -> String {
    format!("https://{ACME}/{path}")
}

/// Decodes the base64url-encoded JSON in the JWS part `field`. Returns `null` if `field` is
/// empty, and `None` if it is not base64url-encoded JSON.
fn decoded(field: &str) -> Option<Value> {
    if field.is_empty() {
        return Some(Value::Null);
    }
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(field).ok()?).ok()
}

/// Returns the uncompressed point of the key `jwk`, or `None` if it is not a P-256 key.
fn point(jwk: &Value) -> Option<Vec<u8>> {
    if jwk["kty"] != "EC" || jwk["crv"] != "P-256" {
        return None;
    }
    let coordinate = |name: &str| URL_SAFE_NO_PAD.decode(jwk[name].as_str()?).ok();
    Some([&[4][..], &coordinate("x")?, &coordinate("y")?].concat())
}

/// Returns the signer and the payload of the JWS `body` sent to `to`.
///
/// # Errors
///
/// Returns a problem unless the JWS is signed with ES256 by the key it names, for the URL `to`,
/// with an unused nonce issued by `inner`. A verified request uses up its nonce.
fn verified(inner: &mut Inner, body: &[u8], to: &str) -> Result<(Signer, Value), Answered> {
    let jws: Value = serde_json::from_slice(body).map_err(|_| malformed("the body is no JWS"))?;
    let part = |name: &str| {
        jws[name]
            .as_str()
            .ok_or_else(|| malformed("the JWS lacks a part"))
    };
    let (encoded, payload, signature) = (part("protected")?, part("payload")?, part("signature")?);
    let protected = decoded(encoded).ok_or_else(|| malformed("the protected header is no JSON"))?;
    let nonce = protected["nonce"].as_str().unwrap_or_default();
    if !inner.unused.remove(nonce) {
        let detail = "the nonce is not one the server issued, or a request used it";
        return Err(problem(StatusCode::BAD_REQUEST, "badNonce", detail));
    }
    if protected["alg"] != "ES256" {
        let detail = "the JWS is not signed ES256";
        return Err(problem(
            StatusCode::BAD_REQUEST,
            "badSignatureAlgorithm",
            detail,
        ));
    }
    if protected["url"] != to {
        let detail = "the JWS is signed for another URL";
        return Err(problem(StatusCode::UNAUTHORIZED, "unauthorized", detail));
    }
    let account = url("account/");
    let (signer, key) = match (&protected["jwk"], protected["kid"].as_str()) {
        (jwk @ Value::Object(_), None) => (Signer::Key(jwk.clone()), jwk.clone()),
        (Value::Null, Some(kid)) => {
            let index = (kid.strip_prefix(&account))
                .and_then(|index| index.parse::<usize>().ok())
                .filter(|index| *index < inner.accounts.len());
            let Some(index) = index else {
                let detail = "the JWS names no account the server holds";
                return Err(problem(
                    StatusCode::BAD_REQUEST,
                    "accountDoesNotExist",
                    detail,
                ));
            };
            (Signer::Account(index), inner.accounts[index].clone())
        }
        _ => return Err(malformed("the JWS names neither one key nor one account")),
    };
    let point = point(&key).ok_or_else(|| malformed("the key is no P-256 JWK"))?;
    let signature = URL_SAFE_NO_PAD
        .decode(signature)
        .map_err(|_| malformed("the signature is no base64url"))?;
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, point)
        .verify(format!("{encoded}.{payload}").as_bytes(), &signature)
        .map_err(|_| malformed("JWS verification error"))?;
    let payload = decoded(payload).ok_or_else(|| malformed("the payload is no JSON"))?;
    Ok((signer, payload))
}

/// Returns the DNS name that `payload` orders, or `None` unless it orders exactly one DNS
/// identifier.
fn ordered(payload: &Value) -> Option<String> {
    let [identifier] = payload["identifiers"].as_array()?.as_slice() else {
        return None;
    };
    (identifier["type"] == "dns").then(|| identifier["value"].as_str().map(str::to_owned))?
}

/// Returns the DNS names requested by the certificate request `csr`, or `None` if its signature
/// does not verify.
fn requested(csr: &[u8]) -> Option<BTreeSet<String>> {
    let csr = CertificateSigningRequestDer::from(csr);
    let request = CertificateSigningRequestParams::from_der(&csr).ok()?;
    let names = request
        .params
        .subject_alt_names
        .iter()
        .map(|name| match name {
            SanType::DnsName(name) => Some(name.as_str().to_owned()),
            _ => None,
        });
    names.collect()
}

/// Returns the Ed25519 key named `name`, so its signature of a certificate depends only on the key
/// and the certificate. Its seed is the secret of the P-256 key that the root key of `seed`
/// derives under the name: `acme` for the CA.
fn ed25519_key(seed: u64, name: &str) -> KeyPair {
    let secret = schema::test::root(seed).named_p256_key(name).to_bytes();
    let pair = Ed25519KeyPair::from_seed_unchecked(&secret[..]).expect("an Ed25519 seed");
    let pkcs8 = pair.to_pkcs8().expect("an Ed25519 key is PKCS #8");
    let pkcs8 = PrivatePkcs8KeyDer::from(pkcs8.as_ref());
    KeyPair::from_pkcs8_der_and_sign_algo(&pkcs8, &rcgen::PKCS_ED25519).expect("the CA's key")
}

/// Returns the thumbprint of the P-256 key `jwk` (RFC 7638).
fn thumbprint(jwk: &Value) -> String {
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
    /// Creates the stand-in with a CA key derived from `seed`. It validates challenges against
    /// no address until it is told the edges' (`Directory::validate_with`).
    ///
    /// # Panics
    ///
    /// Never panics: the CA's parameters are fixed.
    pub fn new(first: First, seed: u64) -> Directory {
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
        let ca = CertifiedIssuer::self_signed(params, ed25519_key(seed, "acme")).expect("a CA");
        Directory {
            ca,
            served: ed25519_key(seed, "internet"),
            first,
            validating: Mutex::new(Arc::new(Vec::new)),
            inner: Mutex::new(Inner::default()),
        }
    }

    /// Validates each challenge from now on against the addresses `addresses` returns at the
    /// time.
    pub(crate) fn validate_with(&self, addresses: Validating) {
        *self.validating.lock() = addresses;
    }

    /// Validates each challenge from now on against `addresses` only.
    pub fn validate_at(&self, addresses: Vec<SocketAddr>) {
        self.validate_with(Arc::new(move || addresses.clone()));
    }

    /// Returns the CA's certificate.
    pub fn ca(&self) -> CertificateDer<'static> {
        self.ca.der().clone()
    }

    /// Returns the CA's certificate as PEM.
    pub fn ca_pem(&self) -> String {
        self.ca.pem()
    }

    /// Returns the TLS configuration of a server of the DNS names `names`, whose certificate the
    /// CA issues, offering HTTP/1.1.
    ///
    /// # Panics
    ///
    /// Panics if a name is not a DNS name.
    pub(crate) fn server(&self, names: &[&str]) -> ServerConfig {
        let names = names
            .iter()
            .map(|&name| name.to_owned())
            .collect::<Vec<_>>();
        let mut params = CertificateParams::new(names).expect("DNS names");
        params.not_before = rcgen::date_time_ymd(2025, 1, 1);
        params.not_after = rcgen::date_time_ymd(2027, 1, 1);
        let certificate = params
            .signed_by(&self.served, &*self.ca)
            .expect("the CA signs");
        let chain = vec![certificate.der().clone(), self.ca.der().clone()];
        let key = PrivateKeyDer::Pkcs8(self.served.serialize_der().into());
        let mut config = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .expect("aws-lc-rs supports TLS 1.3 and 1.2")
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .expect("the key is the certificate's");
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        config
    }

    /// Returns the chains issued, in order.
    pub fn issued(&self) -> Vec<String> {
        self.inner.lock().issued.clone()
    }

    /// Returns the number of orders placed for `name`.
    pub fn ordered(&self, name: &str) -> usize {
        let inner = self.inner.lock();
        inner
            .orders
            .iter()
            .filter(|order| order.name == name)
            .count()
    }

    /// Responds to `request` as the RFC 8555 resources do, validating a challenge over `net`.
    /// Each response carries a new nonce.
    pub(crate) fn answer(
        self: Arc<Self>,
        request: &http::Request<Bytes>,
        net: &Arc<Net>,
    ) -> http::Response<Bytes> {
        let path = request.uri().path().trim_start_matches('/').to_owned();
        let segments: Vec<&str> = path.split('/').collect();
        let mut inner = self.inner.lock();
        let (status, location, body) = match (request.method(), segments.as_slice()) {
            (&Method::GET, ["directory"]) => {
                let directory = json!({
                    "newNonce": url("nonce"),
                    "newAccount": url("account"),
                    "newOrder": url("order"),
                });
                (StatusCode::OK, None, directory.to_string())
            }
            (&Method::HEAD | &Method::GET, ["nonce"]) => (StatusCode::OK, None, String::new()),
            (&Method::POST, _) => match verified(&mut inner, request.body(), &url(&path)) {
                Ok((signer, payload)) => self.post(&mut inner, &segments, signer, &payload, net),
                Err(refused) => refused,
            },
            _ => (StatusCode::NOT_FOUND, None, String::new()),
        };
        let nonce = inner.nonce();
        drop(inner);
        let mut response = http::Response::builder()
            .status(status)
            .header("replay-nonce", nonce)
            .header(http::header::CONTENT_TYPE, "application/json");
        if let Some(location) = location {
            response = response.header(LOCATION, location);
        }
        response.body(Bytes::from(body)).expect("a response")
    }

    /// Responds to a verified POST by `signer` to the resource `segments` with `payload`. A key
    /// may create a new account. An account may create a new order for one DNS name, and request
    /// that order's order, authorization, challenge, finalization and certificate resources.
    fn post(
        self: &Arc<Self>,
        inner: &mut Inner,
        segments: &[&str],
        signer: Signer,
        payload: &Value,
        net: &Arc<Net>,
    ) -> Answered {
        let json = |value: Value| (StatusCode::OK, None, value.to_string());
        let account = match (segments, signer) {
            (["account"], Signer::Key(jwk)) => {
                let position = inner.accounts.iter().position(|inner| *inner == jwk);
                let account = position.unwrap_or_else(|| {
                    inner.accounts.push(jwk);
                    inner.accounts.len() - 1
                });
                let location = url(&format!("account/{account}"));
                let body = json!({ "status": "valid" }).to_string();
                return (StatusCode::CREATED, Some(location), body);
            }
            (_, Signer::Key(_)) => return malformed("a request of an account names it by `kid`"),
            (["account"], Signer::Account(_)) => {
                return malformed("a new account names its key by `jwk`");
            }
            (_, Signer::Account(account)) => account,
        };
        if let ["order"] = segments {
            let Some(name) = ordered(payload) else {
                let detail = "an order of one DNS name alone is served";
                return problem(StatusCode::BAD_REQUEST, "rejectedIdentifier", detail);
            };
            let index = inner.orders.len();
            inner.orders.push(Order {
                account,
                name,
                token: format!("token-{index}"),
                status: "pending",
                authorization: "pending",
                challenge: "pending",
                chain: None,
                pending: None,
            });
            let body = order_json(&inner.orders[index], index).to_string();
            return (
                StatusCode::CREATED,
                Some(url(&format!("order/{index}"))),
                body,
            );
        }
        let [resource, index] = segments else {
            return (StatusCode::NOT_FOUND, None, String::new());
        };
        let index = index.parse::<usize>().ok();
        let Some(index) = index.filter(|index| *index < inner.orders.len()) else {
            return (StatusCode::NOT_FOUND, None, String::new());
        };
        if inner.orders[index].account != account {
            let detail = "the order is another account's";
            return problem(StatusCode::FORBIDDEN, "unauthorized", detail);
        }
        match *resource {
            "order" => json(order_json(&inner.orders[index], index)),
            "authz" => {
                let order = &inner.orders[index];
                json(json!({
                    "identifier": { "type": "dns", "value": order.name },
                    "status": order.authorization,
                    "challenges": [challenge_json(order, index)],
                }))
            }
            "challenge" => {
                if inner.orders[index].challenge == "pending" {
                    inner.orders[index].challenge = "processing";
                    tokio::spawn(Arc::clone(self).validate(index, Arc::clone(net)));
                }
                json(challenge_json(&inner.orders[index], index))
            }
            "finalize" if inner.orders[index].status != "ready" => {
                let detail = "the order is not ready";
                problem(StatusCode::FORBIDDEN, "orderNotReady", detail)
            }
            "finalize" => {
                let csr = payload["csr"].as_str().unwrap_or_default();
                let csr = URL_SAFE_NO_PAD.decode(csr).unwrap_or_default();
                let name = BTreeSet::from([inner.orders[index].name.clone()]);
                if requested(&csr) != Some(name) {
                    let detail = "the CSR does not ask for the order's name alone";
                    return problem(StatusCode::BAD_REQUEST, "badCSR", detail);
                }
                if inner.holding {
                    inner.orders[index].status = "processing";
                    inner.orders[index].pending = Some(csr);
                } else {
                    self.finalize(inner, index, csr);
                }
                json(order_json(&inner.orders[index], index))
            }
            "certificate" => {
                let chain = inner.orders[index].chain.clone();
                (StatusCode::OK, None, chain.unwrap_or_default())
            }
            _ => (StatusCode::NOT_FOUND, None, String::new()),
        }
    }

    /// Pauses the finalization of each order from now on until [`Directory::release`] is called.
    /// A paused order stays `processing`, and no certificate is issued for it.
    pub fn hold(&self) {
        self.inner.lock().holding = true;
    }

    /// Finalizes each paused order, and stops pausing later finalizations.
    pub fn release(&self) {
        let mut inner = self.inner.lock();
        inner.holding = false;
        for index in 0..inner.orders.len() {
            if let Some(csr) = inner.orders[index].pending.take() {
                self.finalize(&mut inner, index, csr);
            }
        }
    }

    /// Finalizes the order `index` of `inner` by issuing the certificate requested by `csr`. If
    /// the stand-in's `first` is [`First::Ending`], the first certificate for a name is issued
    /// close to its expiry.
    fn finalize(&self, inner: &mut Inner, index: usize, csr: Vec<u8>) {
        let name = &inner.orders[index].name;
        let issued =
            (inner.orders.iter()).any(|order| order.name == *name && order.chain.is_some());
        let ending = self.first == First::Ending && !issued;
        let chain = self.issue(csr, ending);
        inner.issued.push(chain.clone());
        inner.orders[index].chain = Some(chain);
        inner.orders[index].status = "valid";
    }

    /// Returns the chain of the certificate requested by the verified request `csr`, followed by
    /// the CA's certificate. The certificate is signed by the CA, and is close to its expiry if
    /// `ending` is true.
    fn issue(&self, csr: Vec<u8>, ending: bool) -> String {
        let csr = CertificateSigningRequestDer::from(csr);
        let mut request =
            CertificateSigningRequestParams::from_der(&csr).expect("a request verified");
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

    /// Validates the TLS-ALPN-01 challenge of the order `index` against the validation addresses
    /// on `net`, retrying for [`VALIDATING`]. The challenge is valid once an address presents a
    /// certificate whose `acmeIdentifier` contains the digest of the key authorization.
    async fn validate(self: Arc<Self>, index: usize, net: Arc<Net>) {
        let (name, authorization) = {
            let inner = self.inner.lock();
            let order = &inner.orders[index];
            let thumbprint = thumbprint(&inner.accounts[order.account]);
            (order.name.clone(), format!("{}.{thumbprint}", order.token))
        };
        let expected = digest(&SHA256, authorization.as_bytes());
        let addresses = (self.validating.lock())();
        let deadline = tokio::time::Instant::now() + VALIDATING;
        let mut valid = false;
        while !valid && tokio::time::Instant::now() < deadline {
            for &address in &addresses {
                if let Ok(answered) = answered(&net, address, &name).await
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
        let mut inner = self.inner.lock();
        let order = &mut inner.orders[index];
        (order.authorization, order.challenge, order.status) = if valid {
            ("valid", "valid", "ready")
        } else {
            ("invalid", "invalid", "invalid")
        };
    }
}

/// Returns the JSON of `order`, whose index is `index`.
fn order_json(order: &Order, index: usize) -> Value {
    let mut json = json!({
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

/// Returns the JSON of the challenge of `order`, whose index is `index`.
fn challenge_json(order: &Order, index: usize) -> Value {
    json!({
        "type": "tls-alpn-01",
        "url": url(&format!("challenge/{index}")),
        "token": order.token,
        "status": order.challenge,
    })
}

/// Returns the digest in the `acmeIdentifier` of the certificate that `address` presents for
/// `name` when offered `acme-tls/1`.
async fn answered(net: &Net, address: SocketAddr, name: &str) -> io::Result<Vec<u8>> {
    let tls = tls(net, address, name, b"acme-tls/1", Arc::new(Any(provider()))).await?;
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
