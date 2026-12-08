//! The server's TLS: rustls on ring, the certificate of each name, and the TLS-ALPN-01 challenge
//! certificate (RFC 8737) of each name being validated, for a ClientHello that offers
//! `acme-tls/1`. A ClientHello of any other name is refused in the handshake.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use locket::certificate::Certificate;
use rustls::ServerConfig;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;

use crate::Error;
use crate::key::Key;

/// The ALPN protocol of TLS-ALPN-01.
pub(crate) const ACME_TLS: &[u8] = b"acme-tls/1";

/// A certificate served, and what it was made from.
type Served<T> = BTreeMap<String, (T, Arc<CertifiedKey>)>;

/// The certificate of each name, by its chain, and the challenge certificate of each name being
/// validated, by its digest.
#[derive(Debug, Default)]
struct Held {
    named: Served<String>,
    challenges: Served<[u8; 32]>,
}

/// What port 443 serves: [`Held`], which the controller replaces as the topic changes.
#[derive(Debug, Default)]
pub(crate) struct Certificates(Mutex<Held>);

impl Certificates {
    /// Serves the chain of each of this edge's certificates `own` for its name, answers each
    /// challenge of `others` and then of `own`, so that a name's own challenge is the one
    /// answered, with the keys `key` derives, and serves nothing else. A chain that cannot be
    /// served leaves the name's chain served before; each is returned with why.
    pub(crate) fn hold(
        &self,
        own: &[Certificate],
        others: &[Certificate],
        key: &Key,
    ) -> Vec<(String, Error)> {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut named, mut challenges, mut refused) = (Served::new(), Served::new(), Vec::new());
        for Certificate { name, chain, .. } in own {
            let Some(chain) = chain else { continue };
            match made(&held.named, name, chain, || certified(chain, key.certificate(name))) {
                Ok(served) => {
                    named.insert(name.clone(), served);
                }
                Err(error) => {
                    refused.push((name.clone(), error));
                    if let Some(before) = held.named.get(name) {
                        named.insert(name.clone(), before.clone());
                    }
                }
            }
        }
        for Certificate { name, challenge, .. } in others.iter().chain(own) {
            let Some(digest) = challenge else { continue };
            let answer = || self::challenge(name, digest, key.certificate(name));
            match made(&held.challenges, name, digest, answer) {
                Ok(served) => {
                    challenges.insert(name.clone(), served);
                }
                Err(error) => refused.push((name.clone(), error)),
            }
        }
        *held = Held { named, challenges };
        refused
    }

    /// Answers the challenge of `name` whose key authorization's digest is `digest`, with a key
    /// `key` derives, until the next [`hold`](Certificates::hold) that lacks it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Challenge`] where `name` is not a DNS name.
    pub(crate) fn answer(&self, name: &str, digest: [u8; 32], key: &Key) -> Result<(), Error> {
        let answer = challenge(name, &digest, key.certificate(name))?;
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        held.challenges.insert(name.to_owned(), (digest, answer));
        Ok(())
    }
}

/// Returns what `served` holds for `name` where it was made from `from`, or else what `make`
/// makes.
fn made<T: PartialEq + Clone>(
    served: &Served<T>,
    name: &str,
    from: &T,
    make: impl FnOnce() -> Result<Arc<CertifiedKey>, Error>,
) -> Result<(T, Arc<CertifiedKey>), Error> {
    match served.get(name) {
        Some((made, certified)) if made == from => Ok((made.clone(), Arc::clone(certified))),
        _ => Ok((from.clone(), make()?)),
    }
}

impl ResolvesServerCert for Certificates {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let name = hello.server_name()?.to_ascii_lowercase();
        let acme = hello.alpn().is_some_and(|mut offered| offered.any(|alpn| alpn == ACME_TLS));
        let held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if acme {
            held.challenges.get(&name).map(|(_, certified)| Arc::clone(certified))
        } else {
            held.named.get(&name).map(|(_, certified)| Arc::clone(certified))
        }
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
/// Returns [`Error::Tls`] where the provider supports none of the protocol versions.
pub(crate) fn config(certificates: Arc<Certificates>) -> Result<Arc<ServerConfig>, Error> {
    let mut config = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_cert_resolver(certificates);
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec(), ACME_TLS.to_vec()];
    Ok(Arc::new(config))
}

/// Returns the certificate `chain`, as PEM, with its private `key`.
///
/// # Errors
///
/// Returns [`Error::Chain`] where the chain is not PEM, and [`Error::Unsigned`] where `key` is
/// not its certificate's.
fn certified(chain: &str, key: PrivatePkcs8KeyDer<'static>) -> Result<Arc<CertifiedKey>, Error> {
    let chain = CertificateDer::pem_slice_iter(chain.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(Error::Chain)?;
    let certified = CertifiedKey::from_der(chain, key.into(), &provider());
    Ok(Arc::new(certified.map_err(Error::Unsigned)?))
}

/// Returns the TLS-ALPN-01 certificate of `name`: self-signed with `key`, carrying `digest`, the
/// SHA-256 digest of the key authorization, in its `acmeIdentifier` extension.
///
/// # Errors
///
/// Returns [`Error::Challenge`] where `name` is not a DNS name.
fn challenge(
    name: &str,
    digest: &[u8; 32],
    key: PrivatePkcs8KeyDer<'static>,
) -> Result<Arc<CertifiedKey>, Error> {
    let pair = rcgen::KeyPair::try_from(&key).map_err(Error::Challenge)?;
    let mut params =
        rcgen::CertificateParams::new(vec![name.to_owned()]).map_err(Error::Challenge)?;
    params.custom_extensions = vec![rcgen::CustomExtension::new_acme_identifier(digest)];
    let certificate = params.self_signed(&pair).map_err(Error::Challenge)?;
    // The certificate is self-signed with `key`, and its critical `acmeIdentifier` is one webpki
    // does not parse, so the pair is made without `CertifiedKey::from_der`'s check of it.
    let signing = provider().key_provider.load_private_key(key.into()).map_err(Error::Unsigned)?;
    Ok(Arc::new(CertifiedKey::new(vec![certificate.der().clone()], signing)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> Key {
        "07".repeat(32).parse().expect("a key")
    }

    /// Returns a chain of `name` self-signed with the key `key` derives for it.
    fn chain(key: &Key, name: &str) -> String {
        let pair = rcgen::KeyPair::try_from(&key.certificate(name)).expect("a key pair");
        let params = rcgen::CertificateParams::new(vec![name.to_owned()]).expect("a name");
        params.self_signed(&pair).expect("a certificate").pem()
    }

    fn certificate(name: &str, chain: Option<String>, challenge: Option<[u8; 32]>) -> Certificate {
        Certificate { host: "edge".into(), name: name.into(), chain, challenge }
    }

    /// Returns the digest of the challenge answered for `name`.
    fn answered(certificates: &Certificates, name: &str) -> Option<[u8; 32]> {
        let held = certificates.0.lock().expect("whole");
        held.challenges.get(name).map(|(digest, _)| *digest)
    }

    #[test]
    fn a_chain_is_served_with_the_key_derived_for_its_name_alone() {
        let key = key();
        let chain = chain(&key, "example.org");
        assert!(certified(&chain, key.certificate("example.org")).is_ok());
        let other = certified(&chain, key.certificate("other.example.org"));
        assert!(matches!(other, Err(Error::Unsigned(_))));
    }

    #[test]
    fn a_challenge_certificate_is_made_for_a_dns_name() {
        assert!(challenge("example.org", &[1; 32], key().certificate("example.org")).is_ok());
    }

    #[test]
    fn a_chain_that_cannot_be_served_leaves_the_one_served_before() {
        let (key, certificates) = (key(), Certificates::default());
        let served = chain(&key, "example.org");
        let held = [certificate("example.org", Some(served.clone()), None)];
        assert!(certificates.hold(&held, &[], &key).is_empty());
        let unsigned = [certificate("example.org", Some(chain(&key, "other.example.org")), None)];
        let refused = certificates.hold(&unsigned, &[], &key);
        assert!(matches!(refused[..], [(_, Error::Unsigned(_))]));
        let held = certificates.0.lock().expect("whole");
        assert_eq!(held.named.get("example.org").map(|(chain, _)| chain), Some(&served));
    }

    #[test]
    fn a_name_the_topic_no_longer_holds_is_served_no_more() {
        let (key, certificates) = (key(), Certificates::default());
        let held = [certificate("example.org", Some(chain(&key, "example.org")), Some([1; 32]))];
        assert!(certificates.hold(&held, &[], &key).is_empty());
        assert!(certificates.hold(&[], &[], &key).is_empty());
        let held = certificates.0.lock().expect("whole");
        assert!(held.named.is_empty() && held.challenges.is_empty());
    }

    #[test]
    fn another_edge_s_challenge_is_answered_and_this_edge_s_own_first() {
        let (key, certificates) = (key(), Certificates::default());
        let other = [certificate("example.org", Some(chain(&key, "example.org")), Some([2; 32]))];
        assert!(certificates.hold(&[], &other, &key).is_empty());
        assert_eq!(answered(&certificates, "example.org"), Some([2; 32]));
        let own = [certificate("example.org", None, Some([1; 32]))];
        assert!(certificates.hold(&own, &other, &key).is_empty());
        assert_eq!(answered(&certificates, "example.org"), Some([1; 32]));
        let held = certificates.0.lock().expect("whole");
        assert!(held.named.is_empty(), "another edge's chain is not served");
    }
}
