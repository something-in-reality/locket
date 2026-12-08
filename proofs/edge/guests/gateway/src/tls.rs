//! The server's TLS: rustls on ring, a certificate by name, and the TLS-ALPN-01 challenge
//! certificate (RFC 8737) for a ClientHello that offers only `acme-tls/1`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use rustls::ServerConfig;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;

/// The ALPN of TLS-ALPN-01.
pub const ACME_TLS: &[u8] = b"acme-tls/1";

/// The certificates by name, and the challenge certificates by name, that the resolver serves.
#[derive(Debug, Default)]
pub struct Certificates {
    pub named: Mutex<BTreeMap<String, Arc<CertifiedKey>>>,
    pub challenges: Mutex<BTreeMap<String, Arc<CertifiedKey>>>,
    pub default: Mutex<Option<Arc<CertifiedKey>>>,
}

impl ResolvesServerCert for Certificates {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let name = hello.server_name().map(str::to_owned);
        let acme = hello
            .alpn()
            .is_some_and(|mut offered| offered.any(|alpn| alpn == ACME_TLS));
        if acme {
            let challenges = self.challenges.lock().unwrap();
            return challenges.get(name.as_deref()?).cloned();
        }
        let named = name.and_then(|name| self.named.lock().unwrap().get(&name).cloned());
        named.or_else(|| self.default.lock().unwrap().clone())
    }
}

/// Returns the provider every connection's TLS takes: rustls's ring provider.
pub fn provider() -> Arc<CryptoProvider> {
    // ring has no post-quantum key exchange, which rustls deprecates it for.
    #[allow(deprecated)]
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Returns the certificate and key of PEM `certificate` and `key`.
pub fn certified(certificate: &str, key: &str) -> Result<Arc<CertifiedKey>, String> {
    let chain = CertificateDer::pem_slice_iter(certificate.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("certificate: {error}"))?;
    let key =
        PrivateKeyDer::from_pem_slice(key.as_bytes()).map_err(|error| format!("key: {error}"))?;
    let signing = provider()
        .key_provider
        .load_private_key(key)
        .map_err(|error| format!("key: {error}"))?;
    Ok(Arc::new(CertifiedKey::new(chain, signing)))
}

/// Returns the TLS-ALPN-01 certificate of `domain`: self-signed, carrying the SHA-256 `digest` of
/// the key authorization in the `acmeIdentifier` extension.
pub fn challenge(domain: &str, digest: &[u8]) -> Result<Arc<CertifiedKey>, String> {
    let error = |error: rcgen::Error| error.to_string();
    let key = rcgen::KeyPair::generate().map_err(error)?;
    let mut params = rcgen::CertificateParams::new(vec![domain.to_owned()]).map_err(error)?;
    params.custom_extensions = vec![rcgen::CustomExtension::new_acme_identifier(digest)];
    let certificate = params.self_signed(&key).map_err(error)?;
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
    let signing = provider()
        .key_provider
        .load_private_key(key)
        .map_err(|error| error.to_string())?;
    Ok(Arc::new(CertifiedKey::new(
        vec![certificate.der().clone()],
        signing,
    )))
}

/// Returns the server's configuration: TLS 1.3 and 1.2, ALPN `h2`, `http/1.1` and `acme-tls/1`,
/// certificates from `certificates`.
pub fn config(certificates: Arc<Certificates>) -> Result<Arc<ServerConfig>, String> {
    let mut config = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|error| error.to_string())?
        .with_no_client_auth()
        .with_cert_resolver(certificates);
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec(), ACME_TLS.to_vec()];
    Ok(Arc::new(config))
}
