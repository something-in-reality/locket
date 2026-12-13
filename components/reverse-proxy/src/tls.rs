//! The server's TLS: rustls on aws-lc-rs, the certificate of each name, and the TLS-ALPN-01
//! challenge certificate (RFC 8737) of each name being validated, for a ClientHello that offers
//! `acme-tls/1`. A ClientHello for any other name is rejected in the handshake. The key of each
//! certificate and of each challenge certificate is the component's key named by the hostname
//! ([`Named`]), which signs through `locket:identity`.

use std::collections::BTreeMap;
use std::sync::Arc;

use locket::schema::Hostname;
use parking_lot::Mutex;
use rustls::ServerConfig;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject as _;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;

use crate::key::Named;
use crate::{Error, order};

/// The ALPN protocol of TLS-ALPN-01.
pub(crate) const ACME_TLS: &[u8] = b"acme-tls/1";

/// The served certificate of each name, with the input it was created from.
type Served<T> = BTreeMap<String, (T, Arc<CertifiedKey>)>;

/// The certificate of each name, with its chain, and the challenge certificate of each name being
/// validated, with its digest.
#[derive(Debug, Default)]
struct Held {
    named: Served<String>,
    challenges: Served<[u8; 32]>,
}

/// The certificates served on port 443: a [`Held`], which the controller replaces as the topic
/// changes.
#[derive(Debug, Default)]
pub(crate) struct Certificates(Mutex<Held>);

impl Certificates {
    /// Serves each chain in `serve` for its name, and for each name in `answer` responds to the
    /// challenge with the given key authorization digest, each with the key named by the name.
    /// Serves nothing else. If a chain cannot be served, the chain previously served for that
    /// name is kept; each such name is returned with the error.
    pub(crate) fn hold(
        &self,
        serve: &BTreeMap<Hostname, String>,
        answer: &BTreeMap<Hostname, [u8; 32]>,
    ) -> Vec<(Hostname, Error)> {
        let mut held = self.0.lock();
        let (mut named, mut challenges, mut refused) = (Served::new(), Served::new(), Vec::new());
        for (name, chain) in serve {
            let made = made(&held.named, name, chain, || {
                certified(chain, Named::new(name)?)
            });
            match made {
                Ok(served) => {
                    named.insert(name.to_string(), served);
                }
                Err(error) => {
                    refused.push((name.clone(), error));
                    if let Some(before) = held.named.get(name.as_str()) {
                        named.insert(name.to_string(), before.clone());
                    }
                }
            }
        }
        for (name, digest) in answer {
            let answer = || challenge(name, digest, Named::new(name)?);
            match made(&held.challenges, name, digest, answer) {
                Ok(served) => {
                    challenges.insert(name.to_string(), served);
                }
                Err(error) => refused.push((name.clone(), error)),
            }
        }
        *held = Held { named, challenges };
        refused
    }
}

/// Returns the entry in `served` for `name` if it was created from `from`, otherwise the result
/// of `make`.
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
        let acme = hello
            .alpn()
            .is_some_and(|mut offered| offered.any(|alpn| alpn == ACME_TLS));
        let held = self.0.lock();
        if acme {
            held.challenges
                .get(&name)
                .map(|(_, certified)| Arc::clone(certified))
        } else {
            held.named
                .get(&name)
                .map(|(_, certified)| Arc::clone(certified))
        }
    }
}

/// Returns the crypto provider used for the TLS of every connection: rustls's aws-lc-rs
/// provider.
pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// Returns the server's configuration: TLS 1.3 and 1.2, ALPN `h2`, `http/1.1` and `acme-tls/1`,
/// certificates from `certificates`.
///
/// # Errors
///
/// Returns [`Error::Tls`] if the provider supports none of the protocol versions.
pub(crate) fn config(certificates: Arc<Certificates>) -> Result<Arc<ServerConfig>, Error> {
    let mut config = ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_cert_resolver(certificates);
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec(), ACME_TLS.to_vec()];
    Ok(Arc::new(config))
}

/// Returns the certificate `chain`, as PEM, with `key`.
///
/// # Errors
///
/// Returns [`Error::Tls`] if the chain is not PEM, and [`Error::Unsigned`] if `key` does not
/// match its certificate.
fn certified(chain: &str, key: Named) -> Result<Arc<CertifiedKey>, Error> {
    let chain = CertificateDer::pem_slice_iter(chain.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| rustls::Error::General(error.to_string()))?;
    let certified = CertifiedKey::new(chain, Arc::new(key));
    certified.keys_match().map_err(Error::Unsigned)?;
    Ok(Arc::new(certified))
}

/// Returns the TLS-ALPN-01 certificate for `name`, self-signed with `key`, with `digest`, the
/// SHA-256 digest of the key authorization, in its `acmeIdentifier` extension.
///
/// # Errors
///
/// Returns [`Error::Order`] if `name` is not a DNS name.
fn challenge(name: &str, digest: &[u8; 32], key: Named) -> Result<Arc<CertifiedKey>, Error> {
    let mut params = rcgen::CertificateParams::new(vec![name.to_owned()])
        .map_err(order("challenge certificate"))?;
    params.custom_extensions = vec![rcgen::CustomExtension::new_acme_identifier(digest)];
    let certificate = params
        .self_signed(&key)
        .map_err(order("challenge certificate"))?;
    // The certificate is self-signed with `key`, and webpki does not parse its critical
    // `acmeIdentifier` extension, so the pair is created without `CertifiedKey::keys_match`.
    Ok(Arc::new(CertifiedKey::new(
        vec![certificate.der().clone()],
        Arc::new(key),
    )))
}
