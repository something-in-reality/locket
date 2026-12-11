//! The server's TLS: rustls on aws-lc-rs, the certificate of each name, and the TLS-ALPN-01
//! challenge certificate (RFC 8737) of each name being validated, for a ClientHello that offers
//! `acme-tls/1`. A ClientHello of any other name is refused in the handshake.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use locket::schema::certificate::Certificate;
use locket::schema::identity::{Component, Seed};
use rustls::ServerConfig;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;

use crate::{Error, order};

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
    /// Serves the chain of each of this edge's certificates `own` for its name, answers for each
    /// name of `answering` the challenge whose key authorization's digest it names, with the keys
    /// `key` derives, and serves nothing else. A chain that cannot be served leaves the name's
    /// chain served before; each is returned with why.
    pub(crate) fn hold(
        &self,
        own: &[Certificate],
        answering: &BTreeMap<String, [u8; 32]>,
        key: &Seed<Component>,
    ) -> Vec<(String, Error)> {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut named, mut challenges, mut refused) = (Served::new(), Served::new(), Vec::new());
        for Certificate { name, chain, .. } in own {
            let Some(chain) = chain else { continue };
            match made(&held.named, name, chain, || {
                certified(chain, crate::key::certificate(key, name))
            }) {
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
        for (name, digest) in answering {
            let answer = || challenge(name, digest, crate::key::certificate(key, name));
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
        let acme = hello
            .alpn()
            .is_some_and(|mut offered| offered.any(|alpn| alpn == ACME_TLS));
        let held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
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

/// Returns the provider every connection's TLS takes: rustls's aws-lc-rs provider.
pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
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
/// Returns [`Error::Tls`] where the chain is not PEM, and [`Error::Unsigned`] where `key` is
/// not its certificate's.
fn certified(chain: &str, key: PrivatePkcs8KeyDer<'static>) -> Result<Arc<CertifiedKey>, Error> {
    let chain = CertificateDer::pem_slice_iter(chain.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| rustls::Error::General(error.to_string()))?;
    let chain = Ok::<_, Error>(chain)?;
    let certified = CertifiedKey::from_der(chain, key.into(), &provider());
    Ok(Arc::new(certified.map_err(Error::Unsigned)?))
}

/// Returns the TLS-ALPN-01 certificate of `name`: self-signed with `key`, carrying `digest`, the
/// SHA-256 digest of the key authorization, in its `acmeIdentifier` extension.
///
/// # Errors
///
/// Returns [`Error::Order`] where `name` is not a DNS name.
fn challenge(
    name: &str,
    digest: &[u8; 32],
    key: PrivatePkcs8KeyDer<'static>,
) -> Result<Arc<CertifiedKey>, Error> {
    let pair = rcgen::KeyPair::try_from(&key).map_err(order("challenge certificate"))?;
    let mut params = rcgen::CertificateParams::new(vec![name.to_owned()])
        .map_err(order("challenge certificate"))?;
    params.custom_extensions = vec![rcgen::CustomExtension::new_acme_identifier(digest)];
    let certificate = params
        .self_signed(&pair)
        .map_err(order("challenge certificate"))?;
    // The certificate is self-signed with `key`, and its critical `acmeIdentifier` is one webpki
    // does not parse, so the pair is made without `CertifiedKey::from_der`'s check of it.
    let signing = provider()
        .key_provider
        .load_private_key(key.into())
        .map_err(Error::Unsigned)?;
    Ok(Arc::new(CertifiedKey::new(
        vec![certificate.der().clone()],
        signing,
    )))
}
