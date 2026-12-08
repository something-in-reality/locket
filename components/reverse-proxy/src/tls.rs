//! The server's TLS: rustls on ring, each name's certificate, and each name's TLS-ALPN-01
//! challenge certificate (RFC 8737) for a ClientHello that offers `acme-tls/1`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use rustls::ServerConfig;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;

/// The ALPN protocol of TLS-ALPN-01.
pub(crate) const ACME_TLS: &[u8] = b"acme-tls/1";

/// The certificate of each name, and the challenge certificate of each name being validated.
#[derive(Debug, Default)]
pub(crate) struct Certificates {
    named: Mutex<BTreeMap<String, Arc<CertifiedKey>>>,
    challenges: Mutex<BTreeMap<String, Arc<CertifiedKey>>>,
}

impl Certificates {
    /// Serves `certified` for `name`, or nothing where it is `None`.
    pub(crate) fn name(&self, name: &str, certified: Option<Arc<CertifiedKey>>) {
        set(&self.named, name, certified);
    }

    /// Answers the TLS-ALPN-01 challenge of `name` with `certified`, or nothing where it is
    /// `None`.
    pub(crate) fn challenge(&self, name: &str, certified: Option<Arc<CertifiedKey>>) {
        set(&self.challenges, name, certified);
    }
}

/// Sets `name`'s entry of `map` to `certified`, or removes it.
fn set(
    map: &Mutex<BTreeMap<String, Arc<CertifiedKey>>>,
    name: &str,
    certified: Option<Arc<CertifiedKey>>,
) {
    let mut map = map.lock().unwrap_or_else(PoisonError::into_inner);
    match certified {
        Some(certified) => map.insert(name.into(), certified),
        None => map.remove(name),
    };
}

impl ResolvesServerCert for Certificates {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let name = hello.server_name()?.to_ascii_lowercase();
        let acme = hello
            .alpn()
            .is_some_and(|mut offered| offered.any(|alpn| alpn == ACME_TLS));
        let map = if acme { &self.challenges } else { &self.named };
        map.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&name)
            .cloned()
    }
}

/// Returns the provider every connection's TLS takes: rustls's ring provider.
#[expect(
    deprecated,
    reason = "ring, which builds for wasm32-wasip3, has no post-quantum key exchange"
)]
pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Returns the server's configuration: TLS 1.3 and 1.2, ALPN `h2`, `http/1.1` and `acme-tls/1`,
/// certificates from `certificates`.
///
/// # Errors
///
/// Returns [`rustls::Error`] where the provider supports none of the protocol versions.
pub(crate) fn config(certificates: Arc<Certificates>) -> Result<Arc<ServerConfig>, rustls::Error> {
    let mut config = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_cert_resolver(certificates);
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec(), ACME_TLS.to_vec()];
    Ok(Arc::new(config))
}

/// Why a certificate is not served.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Unservable {
    /// The chain is not PEM.
    #[error("invalid PEM")]
    Pem(#[source] rustls::pki_types::pem::Error),
    /// The key does not sign for the certificate.
    #[error("certificate refused")]
    Refused(#[source] rustls::Error),
    /// The challenge certificate is not made.
    #[error("challenge certificate not made")]
    Challenge(#[source] rcgen::Error),
}

/// Returns the certificate `chain`, as PEM, with its private `key`.
///
/// # Errors
///
/// Returns [`Unservable`] where the chain is not PEM, or `key` is not its certificate's.
pub(crate) fn certified(
    chain: &str,
    key: PrivatePkcs8KeyDer<'static>,
) -> Result<Arc<CertifiedKey>, Unservable> {
    let chain = CertificateDer::pem_slice_iter(chain.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(Unservable::Pem)?;
    let certified = CertifiedKey::from_der(chain, key.into(), &provider());
    Ok(Arc::new(certified.map_err(Unservable::Refused)?))
}

/// Returns the TLS-ALPN-01 certificate of `name`: self-signed with `key`, carrying `digest`, the
/// SHA-256 digest of the key authorization, in its `acmeIdentifier` extension.
///
/// # Errors
///
/// Returns [`Unservable`] where `name` is not a DNS name.
pub(crate) fn challenge(
    name: &str,
    digest: &[u8; 32],
    key: PrivatePkcs8KeyDer<'static>,
) -> Result<Arc<CertifiedKey>, Unservable> {
    let pair = rcgen::KeyPair::try_from(&key).map_err(Unservable::Challenge)?;
    let mut params =
        rcgen::CertificateParams::new(vec![name.to_owned()]).map_err(Unservable::Challenge)?;
    params.custom_extensions = vec![rcgen::CustomExtension::new_acme_identifier(digest)];
    let certificate = params.self_signed(&pair).map_err(Unservable::Challenge)?;
    let certified =
        CertifiedKey::from_der(vec![certificate.der().clone()], key.into(), &provider());
    Ok(Arc::new(certified.map_err(Unservable::Refused)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::Key;

    fn key() -> Key {
        "07".repeat(32).parse().unwrap()
    }

    #[test]
    fn serves_a_chain_its_key_signs() {
        let key = key();
        let pair = rcgen::KeyPair::try_from(&key.certificate("example.org")).unwrap();
        let params = rcgen::CertificateParams::new(vec!["example.org".into()]).unwrap();
        let chain = params.self_signed(&pair).unwrap().pem();
        certified(&chain, key.certificate("example.org")).unwrap();
        let other = certified(&chain, key.certificate("other.org"));
        assert!(matches!(other, Err(Unservable::Refused(_))));
    }

    #[test]
    fn makes_a_challenge_certificate() {
        challenge("example.org", &[1; 32], key().certificate("example.org")).unwrap();
    }
}
