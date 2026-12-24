//! The certificates of the locket's hostnames: the keys sealed to this host, the chains of
//! `locket.certificate.v1`, and the files that a host's modules read.
//!
//! The proxy of the host whose modules serve a hostname writes `certificates/<hostname>/key.pem` and then
//! `chain.pem`, each whole: a unit of the module restarts on the change of `chain.pem`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use locket::schema::certificate::Certificate;
use locket::schema::database::Table;
use locket::schema::proxy;
use locket::schema::{Error, Hostname, Report};
use locket::{Followed, Topic};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::sign::{CertifiedKey, SigningKey};

use crate::state::{self, Served};

/// Below the component's state directory.
pub(crate) const DIRECTORY: &str = "certificates";

/// The wait before the topic is read again after an error.
const REFUSED: Duration = Duration::from_secs(60);

/// The key of a certificate, a P-256 key as PKCS #8 in PEM.
pub(crate) struct Key {
    pub(crate) pem: String,
    /// The key as rcgen signs with it: a request for a certificate, or a challenge's response.
    pub(crate) pair: rcgen::KeyPair,
    pub(crate) signing: Arc<dyn SigningKey>,
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Key").finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Unkeyed {
    /// The kernel did not open the item that holds the key.
    #[error("failed to open the item `{0}`")]
    Unopened(String, #[source] Error),
    #[error("invalid key")]
    Invalid(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl Key {
    pub(crate) fn from_pem(pem: &str) -> Result<Key, Unkeyed> {
        let pair = rcgen::KeyPair::from_pem(pem).map_err(|error| Unkeyed::Invalid(error.into()))?;
        let der = PrivateKeyDer::from_pem_slice(pem.as_bytes());
        let der = der.map_err(|error| Unkeyed::Invalid(error.into()))?;
        let signing = rustls::crypto::aws_lc_rs::sign::any_ecdsa_type(&der)
            .map_err(|error| Unkeyed::Invalid(error.into()))?;
        Ok(Key {
            pem: pem.to_owned(),
            pair,
            signing,
        })
    }

    /// Returns the key of `name`, or `None` if none is sealed to this host, or it is reported as one that
    /// is not used.
    pub(crate) async fn of(name: &Hostname) -> Option<Key> {
        Key::open(name).await.unwrap_or_else(|error| {
            eprintln!("the key of `{name}` is not used: {}", Report::new(&error));
            None
        })
    }

    async fn open(name: &Hostname) -> Result<Option<Key>, Unkeyed> {
        let item = proxy::certificate_key(name);
        let opened = locket::key::open::open(item.clone()).await;
        let Some(opened) = opened.map_err(|error| Unkeyed::Unopened(item, error))? else {
            return Ok(None);
        };
        let pem = String::from_utf8(opened).map_err(|error| Unkeyed::Invalid(error.into()))?;
        Key::from_pem(&pem).map(Some)
    }

    /// Returns the DER of the key's public half, as a certificate has it.
    pub(crate) fn public(&self) -> Vec<u8> {
        rcgen::PublicKeyData::subject_public_key_info(&self.pair)
    }
}

/// A certificate's chain, and what the proxy reads of its first certificate, the hostname's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Chain {
    pub(crate) pem: String,
    pub(crate) certificates: Vec<CertificateDer<'static>>,
    /// The DER of the public key that it certifies.
    pub(crate) public: Vec<u8>,
    pub(crate) not_before: SystemTime,
    pub(crate) not_after: SystemTime,
}

impl Chain {
    /// Returns the chain in `pem`, or `None` if its first certificate does not parse.
    pub(crate) fn parse(pem: &str) -> Option<Chain> {
        let certificates: Vec<CertificateDer<'static>> =
            CertificateDer::pem_slice_iter(pem.as_bytes())
                .collect::<Result<_, _>>()
                .ok()?;
        let (_, first) = x509_parser::parse_x509_certificate(certificates.first()?).ok()?;
        let time =
            |seconds: i64| Some(UNIX_EPOCH + Duration::from_secs(u64::try_from(seconds).ok()?));
        let validity = first.validity();
        Some(Chain {
            pem: pem.to_owned(),
            public: first.public_key().raw.to_vec(),
            not_before: time(validity.not_before.timestamp())?,
            not_after: time(validity.not_after.timestamp())?,
            certificates,
        })
    }

    pub(crate) fn certifies(&self, key: &Key) -> bool {
        self.public == key.public()
    }

    /// Returns when the chain is renewed: once a third of its validity is left.
    pub(crate) fn renewal(&self) -> SystemTime {
        let lifetime = (self.not_after.duration_since(self.not_before)).unwrap_or_default();
        self.not_after - lifetime / 3
    }
}

#[derive(Default)]
pub(crate) struct Certificates {
    /// The topic, once it has been read.
    followed: Option<Followed<Certificate>>,
    /// The table until then: empty, and not complete.
    unread: Table<Certificate>,
}

impl Certificates {
    pub(crate) fn table(&self) -> &Table<Certificate> {
        (self.followed.as_ref()).map_or(&self.unread, Followed::table)
    }

    /// Returns once the table has changed. Cancel safe.
    pub(crate) async fn changed(&mut self) {
        loop {
            let read = match &mut self.followed {
                Some(followed) => followed.changed().await,
                None => {
                    let followed = Topic::<Certificate>::new().follow().await;
                    followed.map(|followed| self.followed = Some(followed))
                }
            };
            let Err(error) = read else {
                return;
            };
            let error = Report::new(&error);
            eprintln!("failed to read the certificates: {error}; again in {REFUSED:?}");
            locket::sleep(REFUSED).await;
        }
    }
}

/// Returns when the certificate of a hostname whose key is `key` is next ordered: at once if `chain` does
/// not certify the key.
pub(crate) fn renewal(chain: Option<&Chain>, key: &Key) -> SystemTime {
    match chain {
        Some(chain) if chain.certifies(key) => chain.renewal(),
        _ => UNIX_EPOCH,
    }
}

/// Returns the chains of `table` that parse.
pub(crate) fn chains(table: &Table<Certificate>) -> BTreeMap<Hostname, Chain> {
    let events = table.iter().filter_map(|(_, record)| record.value.as_ref());
    events
        .filter_map(|certificate| {
            Some((certificate.name.clone(), Chain::parse(&certificate.chain)?))
        })
        .collect()
}

/// Uses `chains` on this host, each with the key it certifies: the proxy ends TLS with it, and the host
/// whose modules serve the hostname writes it to files.
pub(crate) async fn apply(served: &Served, chains: &BTreeMap<Hostname, Chain>) {
    let mut certified = BTreeMap::new();
    for (name, chain) in chains {
        let key = Key::of(name).await.filter(|key| chain.certifies(key));
        let Some(key) = key else {
            continue;
        };
        if served.proxy() {
            let ended = CertifiedKey::new(chain.certificates.clone(), Arc::clone(&key.signing));
            certified.insert(name.clone(), Arc::new(ended));
        }
        if served.serves(name)
            && let Err(error) = deliver(name, &key, chain).await
        {
            let error = Report::new(&error);
            eprintln!("failed to write the certificate of `{name}`: {error}");
        }
    }
    state::certify(certified);
}

/// Writes the files that the host's modules read, each unless it holds that already.
async fn deliver(name: &Hostname, key: &Key, chain: &Chain) -> locket::Result<()> {
    let path = |file| format!("{DIRECTORY}/{name}/{file}");
    locket::filesystem::write("/state", &path("key.pem"), key.pem.as_bytes()).await?;
    locket::filesystem::write("/state", &path("chain.pem"), chain.pem.as_bytes()).await
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Returns a key, as the command derives one.
    pub(crate) fn key() -> Key {
        let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).expect("a key");
        Key::from_pem(&pair.serialize_pem()).expect("a key in PKCS #8")
    }

    /// Returns a chain of one certificate of `key` for `name`, valid for three months from `month` of 2026.
    pub(crate) fn chain(key: &Key, name: &str, month: u8) -> Chain {
        let mut params = rcgen::CertificateParams::new(vec![name.to_owned()]).expect("params");
        params.not_before = rcgen::date_time_ymd(2026, month, 1);
        params.not_after = rcgen::date_time_ymd(2026, month + 3, 1);
        let certificate = params.self_signed(&key.pair).expect("a certificate");
        Chain::parse(&certificate.pem()).expect("a chain")
    }

    #[test]
    fn a_name_is_ordered_at_once_without_a_chain_of_its_key_and_else_with_a_third_left() {
        let (one, other) = (key(), key());
        // Valid for 90 days.
        let chain = chain(&one, "example.org", 1);
        assert_eq!(renewal(None, &one), UNIX_EPOCH);
        assert_eq!(renewal(Some(&chain), &other), UNIX_EPOCH);
        let month = Duration::from_secs(30 * 24 * 60 * 60);
        assert_eq!(renewal(Some(&chain), &one), chain.not_after - month);
    }
}
