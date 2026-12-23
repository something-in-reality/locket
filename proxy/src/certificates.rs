//! The certificates of the locket's hostnames: the keys sealed to this host, the chains of
//! `locket.certificate.v1`, when the proxy orders each one, and the files a host's modules read.
//!
//! The command derives each hostname's key from the locket's key and seals it, as the item
//! [`item`] of the hostname, to the proxy and to the host whose modules serve it. A chain is
//! used only with the key it certifies. The proxy of the host whose modules serve a hostname
//! writes `certificates/<hostname>/key.pem`, then `chain.pem`, under its state directory, each
//! whole, whenever the chain changes; a unit of the module restarts on the change of `chain.pem`.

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

/// The directory of the component's state in which it writes the certificates of its host's
/// modules, one directory per hostname.
pub(crate) const DIRECTORY: &str = "certificates";

/// The wait before the topic of the certificates is read again after an error.
const REFUSED: Duration = Duration::from_secs(60);

/// The key of a certificate, as PKCS #8 in PEM.
pub(crate) struct Key {
    /// The key as the item holds it.
    pub(crate) pem: String,
    /// The key as rcgen signs with it: a request for a certificate, or a challenge's response.
    pub(crate) pair: rcgen::KeyPair,
    /// The key as rustls signs with it.
    pub(crate) signing: Arc<dyn SigningKey>,
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Key").finish_non_exhaustive()
    }
}

/// Why the key of a certificate is not used.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Unkeyed {
    /// The kernel did not open the item that holds the key.
    #[error("failed to open the item `{0}`")]
    Unopened(String, #[source] Error),
    /// The item holds no P-256 key in PKCS #8, as PEM.
    #[error("invalid key")]
    Invalid(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl Key {
    /// Returns the key in `pem`, PKCS #8.
    ///
    /// # Errors
    ///
    /// Returns [`Unkeyed::Invalid`] if `pem` is not a P-256 key in PKCS #8.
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

    /// Returns the key of `name` that the item [`item`] holds on this host, opened through
    /// `locket:key`, or `None` if this host holds no such item.
    ///
    /// # Errors
    ///
    /// Returns [`Unkeyed::Unopened`] with the kernel's error, and [`Unkeyed::Invalid`] for an item
    /// that is not UTF-8 or no key ([`Key::from_pem`]).
    pub(crate) async fn of(name: &Hostname) -> Result<Option<Key>, Unkeyed> {
        let item = proxy::certificate_key(name);
        let opened = locket::key::open::open(item.clone()).await;
        let Some(opened) = opened.map_err(|error| Unkeyed::Unopened(item, error))? else {
            return Ok(None);
        };
        let pem = String::from_utf8(opened).map_err(|error| Unkeyed::Invalid(error.into()))?;
        Key::from_pem(&pem).map(Some)
    }

    /// Returns the DER of the key's public half, as a certificate contains it.
    pub(crate) fn public(&self) -> Vec<u8> {
        rcgen::PublicKeyData::subject_public_key_info(&self.pair)
    }
}

/// A certificate's chain, as PEM, and what the proxy reads of its first certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Chain {
    /// The chain as PEM.
    pub(crate) pem: String,
    /// The certificates, the hostname's first.
    pub(crate) certificates: Vec<CertificateDer<'static>>,
    /// The DER of the public key the first certificate certifies.
    pub(crate) public: Vec<u8>,
    /// The start of its validity.
    pub(crate) not_before: SystemTime,
    /// The end of its validity.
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

    /// Returns whether the chain certifies `key`.
    pub(crate) fn certifies(&self, key: &Key) -> bool {
        self.public == key.public()
    }

    /// Returns when the chain is renewed: once a third of its validity is left.
    pub(crate) fn renewal(&self) -> SystemTime {
        let lifetime = (self.not_after.duration_since(self.not_before)).unwrap_or_default();
        self.not_after - lifetime / 3
    }
}

/// The certificates of the topic, followed for as long as the component runs.
#[derive(Default)]
pub(crate) struct Certificates {
    /// The topic, once it has been read.
    followed: Option<Followed<Certificate>>,
    /// The table until then: empty, and not complete.
    unread: Table<Certificate>,
}

impl Certificates {
    /// Returns the certificates known so far. They are all of the topic's if the table
    /// [is complete](Table::is_complete).
    pub(crate) fn table(&self) -> &Table<Certificate> {
        (self.followed.as_ref()).map_or(&self.unread, Followed::table)
    }

    /// Returns once the table has changed. An error of the topic is logged, and the topic read again
    /// after [`REFUSED`]. Cancel safe.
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

/// Returns when the certificate of a hostname whose key is `key` and whose chain is `chain` is
/// next ordered: at once if there is no chain or it certifies another key, and otherwise at the
/// chain's renewal ([`Chain::renewal`]).
pub(crate) fn renewal(chain: Option<&Chain>, key: &Key) -> SystemTime {
    match chain {
        Some(chain) if chain.certifies(key) => chain.renewal(),
        _ => UNIX_EPOCH,
    }
}

/// Returns the chains of `table`, by hostname, that parse.
pub(crate) fn chains(table: &Table<Certificate>) -> BTreeMap<Hostname, Chain> {
    let events = table.iter().filter_map(|(_, record)| record.value.as_ref());
    events
        .filter_map(|certificate| {
            Some((certificate.name.clone(), Chain::parse(&certificate.chain)?))
        })
        .collect()
}

/// Serves `chains` on this host, as `served` declares it: the proxy ends TLS for each
/// hostname whose chain certifies the key it holds, and the host whose modules serve a hostname
/// writes its key and chain to files.
pub(crate) async fn apply(served: &Served, chains: &BTreeMap<Hostname, Chain>) {
    let mut certified = BTreeMap::new();
    for (name, chain) in chains {
        let key = match Key::of(name).await {
            Ok(Some(key)) => key,
            Ok(None) => continue,
            Err(error) => {
                eprintln!("the key of `{name}` is not used: {}", Report::new(&error));
                continue;
            }
        };
        if !chain.certifies(&key) {
            continue;
        }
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

/// Writes `key` and `chain`, the certificate of `name`, to the files the host's modules read,
/// each unless it holds them already ([`locket::filesystem::write`]).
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

    /// Returns a chain of one certificate of `key` for `name`, valid for three months from `month` of
    /// 2026.
    pub(crate) fn chain(key: &Key, name: &str, month: u8) -> Chain {
        let mut params = rcgen::CertificateParams::new(vec![name.to_owned()]).expect("params");
        params.not_before = rcgen::date_time_ymd(2026, month, 1);
        params.not_after = rcgen::date_time_ymd(2026, month + 3, 1);
        let certificate = params.self_signed(&key.pair).expect("a certificate");
        Chain::parse(&certificate.pem()).expect("a chain")
    }

    #[test]
    fn a_chain_certifies_its_own_key_alone() {
        let (one, other) = (key(), key());
        let chain = chain(&one, "example.org", 1);
        assert!(chain.certifies(&one));
        assert!(!chain.certifies(&other));
    }

    #[test]
    fn a_name_is_ordered_at_once_without_a_chain_of_its_key_and_else_with_a_third_left() {
        let (one, other) = (key(), key());
        let chain = chain(&one, "example.org", 1);
        assert_eq!(renewal(None, &one), UNIX_EPOCH);
        assert_eq!(renewal(Some(&chain), &other), UNIX_EPOCH);
        let lifetime = chain
            .not_after
            .duration_since(chain.not_before)
            .expect("a lifetime");
        assert_eq!(renewal(Some(&chain), &one), chain.not_after - lifetime / 3);
    }

    #[test]
    fn a_key_holds_its_pem_and_refuses_what_is_no_key() {
        let key = key();
        assert_eq!(
            Key::from_pem(&key.pem).map(|parsed| parsed.public()).ok(),
            Some(key.public())
        );
        assert!(Key::from_pem("not a key").is_err());
    }
}
