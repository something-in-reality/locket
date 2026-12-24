//! The certificates of the locket's hostnames: their keys, the chains of `locket.certificate.v1`, and the
//! files that a host's modules read. The proxy derives each key, and seals it to the host whose modules
//! serve the hostname.
//!
//! The proxy of the host whose modules serve a hostname writes `certificates/<hostname>/key.pem` and then
//! `chain.pem`, each whole: a unit of the module restarts on the change of `chain.pem`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use locket::key;
use locket::key::derive::Kind;
use locket::schema::certificate::Certificate;
use locket::schema::database::Table;
use locket::schema::{Error, Hostname, Path, Report};
use locket::{Followed, Topic};
use p256::pkcs8::{EncodePrivateKey as _, LineEnding};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::sign::{CertifiedKey, SigningKey};
use seal::{Recipients, Sealed};

use crate::state::{self, Served};

/// Below the component's state directory.
pub(crate) const DIRECTORY: &str = "certificates";

/// The wait before the topic is read again after an error.
const REFUSED: Duration = Duration::from_secs(60);

/// The key of a certificate or of the ACME account, a P-256 key as PKCS #8 in PEM.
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
    #[error("the kernel gives no key")]
    Kernel(#[source] Error),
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

    /// Returns the key that this component derives by `name`.
    pub(crate) async fn derive(name: &str) -> Result<Key, Unkeyed> {
        let scalar = key::derive::derive(name.to_owned(), Kind::P256).await;
        let scalar = scalar.map_err(Unkeyed::Kernel)?;
        let secret = p256::SecretKey::from_slice(&scalar);
        let secret = secret.map_err(|error| Unkeyed::Invalid(error.into()))?;
        let pem = secret.to_pkcs8_pem(LineEnding::LF);
        Key::from_pem(&pem.map_err(|error| Unkeyed::Invalid(error.into()))?)
    }

    /// Returns the key of the certificate of `name`, as the proxy derives it.
    pub(crate) async fn of(name: &Hostname) -> Result<Key, Unkeyed> {
        Key::derive(&format!("certificate {name}")).await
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

/// The certificate of a hostname as the log has it: its chain, and its key as the proxy sealed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Issued {
    pub(crate) chain: Chain,
    /// `None` where only the proxy uses the key.
    key: Option<Sealed>,
}

impl Issued {
    /// Returns `chain` with its key `key` sealed to `readers`, by the recipients of the hosts.
    pub(crate) fn seal(
        chain: Chain,
        key: &Key,
        readers: &BTreeSet<Path>,
        recipients: &Recipients,
    ) -> Result<Issued, seal::Error> {
        let sealed = (!readers.is_empty()).then(|| recipients.seal(key.pem.as_bytes(), readers));
        Ok(Issued {
            chain,
            key: sealed.transpose()?,
        })
    }

    /// Returns the certificate of `event`, or `None` if its chain does not parse.
    pub(crate) fn parse(event: &Certificate) -> Option<Issued> {
        let key = event.key.clone().map(Sealed::try_from);
        Some(Issued {
            chain: Chain::parse(&event.chain)?,
            key: key.and_then(Result::ok),
        })
    }

    pub(crate) fn event(&self, name: &Hostname) -> Certificate {
        Certificate {
            name: name.clone(),
            chain: self.chain.pem.clone(),
            key: self.key.as_ref().map(|key| key.as_bytes().to_vec()),
        }
    }

    /// Returns whether its key is sealed to `readers`.
    pub(crate) fn is_for(&self, readers: &BTreeSet<Path>) -> bool {
        self.key
            .as_ref()
            .map_or(readers.is_empty(), |key| key.readers() == readers)
    }

    /// Returns the key that is sealed to this host.
    async fn open(&self) -> Result<Option<Key>, Unkeyed> {
        let Some(sealed) = &self.key else {
            return Ok(None);
        };
        let opened = key::open::open(sealed.as_bytes().to_vec()).await;
        let pem = String::from_utf8(opened.map_err(Unkeyed::Kernel)?);
        Key::from_pem(&pem.map_err(|error| Unkeyed::Invalid(error.into()))?).map(Some)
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

/// Returns the certificates of `table` whose chains parse.
pub(crate) fn issued(table: &Table<Certificate>) -> BTreeMap<Hostname, Issued> {
    let events = table.iter().filter_map(|(_, record)| record.value.as_ref());
    events
        .filter_map(|event| Some((event.name.clone(), Issued::parse(event)?)))
        .collect()
}

/// Uses `issued` on this host, each with the key it certifies: the proxy ends TLS with it, and the host
/// whose modules serve the hostname writes it to files.
pub(crate) async fn apply(served: &Served, issued: &BTreeMap<Hostname, Issued>) {
    let mut certified = BTreeMap::new();
    for (name, issued) in issued {
        let key = match (served.proxy(), served.serves(name)) {
            (true, _) => Key::of(name).await.map(Some),
            (false, true) => issued.open().await,
            (false, false) => continue,
        };
        let key = key.unwrap_or_else(|error| {
            eprintln!("the key of `{name}` is not used: {}", Report::new(&error));
            None
        });
        let chain = &issued.chain;
        let Some(key) = key.filter(|key| chain.certifies(key)) else {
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

    #[test]
    fn a_key_is_sealed_again_once_another_host_serves_its_name() {
        let recipient = |name: &str| {
            let root = locket::schema::test::root(0);
            seal::recipient(&root.child(&name.parse().expect("a name")))
        };
        let recipients = Recipients {
            locket: recipient("home"),
            hosts: ["vm", "cloud"]
                .map(|host| (host.parse().expect("a name"), recipient(host)))
                .into(),
        };
        let name: Hostname = "example.org".parse().expect("a hostname");
        let key = key();
        let readers = |of: &[&str]| -> BTreeSet<Path> {
            let paths = of.iter().map(|path| path.parse().expect("a path"));
            paths.collect()
        };
        for of in [&[][..], &["vm/proxy"]] {
            let chain = chain(&key, "example.org", 1);
            let sealed = Issued::seal(chain, &key, &readers(of), &recipients);
            let sealed = sealed.expect("each reader has a recipient");
            assert_eq!(Issued::parse(&sealed.event(&name)), Some(sealed.clone()));
            for other in [&[][..], &["vm/proxy"], &["cloud/proxy"]] {
                assert_eq!(sealed.is_for(&readers(other)), of == other);
            }
        }
    }
}
