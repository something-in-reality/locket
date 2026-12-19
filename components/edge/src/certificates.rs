//! The certificates of the locket's hostnames: the keys sealed to this host, the chains of
//! `locket.certificate.v4`, when the orderer orders each one, and the files a host's modules read.
//!
//! The command derives each hostname's key from the locket's key and seals it, as the item
//! [`item`] of the hostname, to every edge and to the host whose modules serve it. A chain is
//! used only with the key it certifies. The edge of the host whose modules serve a hostname
//! writes `certificates/<hostname>/key.pem`, then `chain.pem`, under its state directory, each
//! whole, whenever the chain changes; a unit of the module restarts on the change of `chain.pem`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use locket::schema::certificate::Certificate;
use locket::schema::database::Table;
use locket::schema::{Error, Hostname, Report, Result};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::sign::{CertifiedKey, SigningKey};

use crate::state::{self, Served};

/// The directory of the component's state in which it writes the certificates of its host's
/// modules, one directory per hostname.
pub(crate) const DIRECTORY: &str = "certificates";

/// Returns the item that holds the key of `name`'s certificate: `key:<name>`.
pub(crate) fn item(name: &Hostname) -> String {
    format!("key:{name}")
}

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
    pub(crate) fn from_pem(pem: &str) -> std::result::Result<Key, Unkeyed> {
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
    /// `locket:kernel/identity`, or `None` if this host holds no such item.
    ///
    /// # Errors
    ///
    /// Returns [`Unkeyed::Unopened`] with the kernel's error, and [`Unkeyed::Invalid`] for an item
    /// that is not UTF-8 or no key ([`Key::from_pem`]).
    pub(crate) async fn of(name: &Hostname) -> std::result::Result<Option<Key>, Unkeyed> {
        let item = item(name);
        let opened = locket::identity::open(item.clone()).await;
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

/// A certificate's chain, as PEM, and what the edge reads of its first certificate.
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
                .collect::<std::result::Result<_, _>>()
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
}

/// Returns when the certificate of a hostname whose key is `key` and whose chain is `chain` is
/// next ordered: at once if there is no chain or it certifies another key, and otherwise once a
/// third of its validity is left.
pub(crate) fn renewal(chain: Option<&Chain>, key: &Key) -> SystemTime {
    match chain {
        Some(chain) if chain.certifies(key) => {
            let lifetime = (chain.not_after.duration_since(chain.not_before)).unwrap_or_default();
            chain.not_after - lifetime / 3
        }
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

/// Serves the chains of `table` on this host, as `served` declares it: an edge ends TLS for each
/// hostname whose chain certifies the key it holds, and the host whose modules serve a hostname
/// writes its key and chain to files.
pub(crate) async fn apply(served: &Served, table: &Table<Certificate>) {
    let chains = chains(table);
    let mut certified = BTreeMap::new();
    for (name, chain) in &chains {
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
        if served.edge() {
            let ended = CertifiedKey::new(chain.certificates.clone(), Arc::clone(&key.signing));
            certified.insert(name.clone(), Arc::new(ended));
        }
        if served.serves(name)
            && let Err(error) = deliver(name, &key, chain).await
        {
            eprintln!("failed to write the certificate of `{name}`: {error}");
        }
    }
    state::certify(certified);
}

/// Writes `key` and `chain`, the certificate of `name`, to the files the host's modules read,
/// each unless it holds them already ([`locket::filesystem::write`]).
async fn deliver(name: &Hostname, key: &Key, chain: &Chain) -> Result<()> {
    let path = |file| format!("{DIRECTORY}/{name}/{file}");
    locket::filesystem::write("/state", &path("key.pem"), key.pem.as_bytes()).await?;
    locket::filesystem::write("/state", &path("chain.pem"), chain.pem.as_bytes()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns a key, as the command derives one.
    fn key() -> Key {
        let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).expect("a key");
        Key::from_pem(&pair.serialize_pem()).expect("a key in PKCS #8")
    }

    /// Returns a chain of one certificate of `key` for `name`, valid for ninety days.
    fn chain(key: &Key, name: &str) -> Chain {
        let mut params = rcgen::CertificateParams::new(vec![name.to_owned()]).expect("params");
        params.not_before = rcgen::date_time_ymd(2026, 1, 1);
        params.not_after = rcgen::date_time_ymd(2026, 4, 1);
        let certificate = params.self_signed(&key.pair).expect("a certificate");
        Chain::parse(&certificate.pem()).expect("a chain")
    }

    #[test]
    fn a_chain_certifies_its_own_key_alone() {
        let (one, other) = (key(), key());
        let chain = chain(&one, "example.org");
        assert!(chain.certifies(&one));
        assert!(!chain.certifies(&other));
    }

    #[test]
    fn a_name_is_ordered_at_once_without_a_chain_of_its_key_and_else_with_a_third_left() {
        let (one, other) = (key(), key());
        let chain = chain(&one, "example.org");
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
