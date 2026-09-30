//! The credential: what a host knows about itself at boot, which is the wire
//! form of its [`Seed<Host>`] plus the log endpoints it bootstraps with. Image
//! assembly writes it; systemd hands it to the daemon every boot; nothing
//! minted from it is ever written to disk.
//!
//! A credential is decoded, used and discarded. It is never
//! decode-re-encoded: prost drops the unknown fields a newer writer put
//! there, so a rewrite would silently shed them. Any rewrite of a credential
//! is a fresh mint from the seed, which is what assembling an image does.

use std::ffi::OsString;
use std::fmt;
use std::path::Path;

use crate::error::{Error, Result};

use identity::{EndpointId, Host, Name, Seed};
use prost::Message;
use zeroize::{Zeroize, Zeroizing};

use crate::message::endpoint_id;
use crate::wire;

/// The credential's name.
///
/// Image assembly writes `belmont.cred` into the ESP's `/loader/credentials/`;
/// the daemon reads it under this name from its credentials directory.
pub const CREDENTIAL: &str = "belmont";

/// What a host knows about itself at boot, parsed: the seed is 32 bytes, the
/// names are names, the endpoints are real endpoint ids.
///
/// Everything but `seed` is a value the host bootstraps with, enough to know
/// itself and to find the log the first time, superseded by whatever the latest
/// closure says.
///
/// The wire shape is `belmont.v1.Credential` (`proto/`), and [`VERSION`]
/// leads it: a reader that does not know the version it finds refuses naming
/// both rather than deriving keys from a shape it guessed at. The value in
/// hand is always this version, so the number lives beside the type and not
/// in it.
///
/// A credential is decoded, used and discarded. It is never
/// decode-re-encoded: a rewrite is a fresh mint from the seed.
///
/// `Clone` is withheld: the seed inside is secret material, and duplicating it
/// is a compile error rather than a review note, as [`Seed`] itself is. `Debug`
/// is hand-written and prints no seed bytes.
///
/// [`VERSION`]: Credential::VERSION
pub struct Credential {
    /// The host's seed. Every key it holds is minted here.
    pub seed: Seed<Host>,
    /// The cluster this host belongs to, as the derivation path spells it.
    pub cluster: Name,
    /// This host's own name, as the derivation path spells it.
    pub host: Name,
    /// The log hosts' endpoints the host bootstraps with: at least one, or the
    /// host could never converge.
    ///
    /// A list from the start, so multi-host log costs no format change.
    pub log: Vec<EndpointId>,
}

/// Prints every field but the seed, whose own `Debug` prints its level alone.
impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Credential {
            seed,
            cluster,
            host,
            log,
        } = self;
        f.debug_struct("Credential")
            .field("seed", seed)
            .field("cluster", &cluster.as_str())
            .field("host", &host.as_str())
            .field("log", log)
            .finish()
    }
}

impl Credential {
    /// The format this belmont writes and the one it accepts. A credential
    /// declaring another is refused, naming both.
    pub const VERSION: u32 = 1;

    /// Reads the credential systemd handed this program, at
    /// `$CREDENTIALS_DIRECTORY/belmont`.
    ///
    /// A unit's `LoadCredentialEncrypted=` lays the plaintext there. Every
    /// program that acts as this host reads it here, the daemon and its
    /// secrets mode alike, so the agreement with systemd has one expression.
    ///
    /// # Errors
    ///
    /// [`Error::Boot`] when systemd handed this program no credentials
    /// directory, and whatever [`Credential::load`] refuses with.
    pub fn from_boot() -> Result<Self> {
        Self::at(std::env::var_os("CREDENTIALS_DIRECTORY"))
    }

    fn at(dir: Option<OsString>) -> Result<Self> {
        let dir = dir.ok_or(Error::Boot)?;
        Self::load(&Path::new(&dir).join(CREDENTIAL))
    }

    /// Reads the credential file at `path`.
    ///
    /// A missing or malformed credential fails here: systemd treats plaintext
    /// ESP credentials as untrusted and reports nothing on the daemon's behalf.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the file does not read, and whatever
    /// [`Credential::decode`] refuses with.
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = Zeroizing::new(fs_err::read(path)?);
        Self::decode(&bytes)
    }

    /// Parses the wire bytes image assembly wrote.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Host, Seed};
    /// use protocol::Credential;
    ///
    /// let minted = Credential {
    ///     seed: Seed::<Host>::from_bytes([7; 32]),
    ///     cluster: "dev".parse()?,
    ///     host: "dev-3".parse()?,
    ///     log: vec![identity::SecretKey::from_bytes(&[1; 32]).public()],
    /// };
    /// let read = Credential::decode(&minted.encode())?;
    /// assert_eq!(read.host.as_str(), "dev-3");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::Decode`] when the bytes are not the message, [`Error::Value`]
    /// when it carries another version, a seed of another length or a field
    /// left empty, [`Error::Endpoint`] when a log host is no public key, and
    /// [`Error::Identity`] when a name is no label.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut wire = wire::Credential::decode(bytes)?;
        if wire.version != Self::VERSION {
            wire.seed.zeroize();
            return Err(Error::Value {
                expected: "credential version 1",
                found: format!("version {}", wire.version),
            });
        }
        // Zeroizing from the moment the bytes are lifted: every refusal below
        // drops the seed rather than leaving it on the stack.
        let seed = Zeroizing::new(<[u8; 32]>::try_from(wire.seed.as_slice()).map_err(|_| {
            Error::Value {
                expected: "a 32-byte credential seed",
                found: format!("{} bytes", wire.seed.len()),
            }
        })?);
        wire.seed.zeroize();
        let named = |field: &'static str, value: &str| -> Result<()> {
            if value.is_empty() {
                return Err(Error::Value {
                    expected: field,
                    found: "an empty field".to_owned(),
                });
            }
            Ok(())
        };
        named("the credential's cluster", &wire.cluster)?;
        named("the credential's host", &wire.host)?;
        if wire.log.is_empty() {
            return Err(Error::Value {
                expected: "the credential's log hosts",
                found: "an empty field".to_owned(),
            });
        }
        let log = wire
            .log
            .iter()
            .map(|bytes| endpoint_id("log", bytes))
            .collect::<Result<_>>()?;
        Ok(Credential {
            seed: Seed::<Host>::from_bytes(*seed),
            cluster: wire.cluster.parse()?,
            host: wire.host.parse()?,
            log,
        })
    }

    /// Returns the wire bytes image assembly writes into the ESP.
    #[must_use]
    pub fn encode(&self) -> Zeroizing<Vec<u8>> {
        let mut wire = wire::Credential {
            version: Self::VERSION,
            seed: self.seed.as_bytes().to_vec(),
            cluster: self.cluster.to_string(),
            host: self.host.to_string(),
            log: self.log.iter().map(|id| id.as_bytes().to_vec()).collect(),
        };
        let bytes = Zeroizing::new(wire.encode_to_vec());
        wire.seed.zeroize();
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(n: u8) -> EndpointId {
        identity::SecretKey::from_bytes(&[n; 32]).public()
    }

    fn credential() -> Credential {
        Credential {
            seed: Seed::<Host>::from_bytes([7; 32]),
            cluster: "dev".parse().unwrap(),
            host: "dev-3".parse().unwrap(),
            log: vec![endpoint(1)],
        }
    }

    #[test]
    fn credential_survives_the_wire() {
        let bytes = credential().encode();
        let read = Credential::decode(&bytes).unwrap();
        assert_eq!(read.seed.as_bytes(), &[7; 32]);
        assert_eq!(read.cluster.as_str(), "dev");
        assert_eq!(read.host.as_str(), "dev-3");
        assert_eq!(read.log, vec![endpoint(1)]);
    }

    #[test]
    fn credential_survives_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CREDENTIAL);
        std::fs::write(&path, credential().encode().as_slice()).unwrap();
        let read = Credential::load(&path).unwrap();
        assert_eq!(read.seed.as_bytes(), &[7; 32]);
        assert_eq!(read.host.as_str(), "dev-3");
        assert_eq!(read.log, vec![endpoint(1)]);
    }

    // Each tag byte below is `field << 3 | kind`, so moving a field to another
    // number lands here before it lands on a host that will not boot. A
    // credential sits in an ESP for the life of the machine, and the boot that
    // reads it can be any number of releases later.
    #[test]
    fn credential_encodes_under_the_numbers_an_esp_carries() {
        let mut expected = Vec::new();
        expected.extend_from_slice(&[0x08, 1]); // 1: version, a varint
        expected.extend_from_slice(&[0x12, 32]); // 2: seed
        expected.extend_from_slice(&[7; 32]);
        expected.extend_from_slice(&[0x1a, 3]); // 3: cluster
        expected.extend_from_slice(b"dev");
        expected.extend_from_slice(&[0x22, 5]); // 4: host
        expected.extend_from_slice(b"dev-3");
        expected.extend_from_slice(&[0x2a, 32]); // 5: log
        expected.extend_from_slice(endpoint(1).as_bytes());
        assert_eq!(credential().encode().as_slice(), expected);
    }

    // The version leads the message so a reader that does not know the shape
    // below it refuses rather than deriving keys from a guess.
    #[test]
    fn credential_of_another_version_is_refused() {
        let wire = wire::Credential {
            version: Credential::VERSION + 1,
            seed: vec![7; 32],
            cluster: "dev".into(),
            host: "dev-3".into(),
            log: vec![endpoint(1).as_bytes().to_vec()],
        };
        let err = Credential::decode(&wire.encode_to_vec())
            .unwrap_err()
            .to_string();
        assert!(err.contains("version 2"), "{err}");
        assert!(err.contains("version 1"), "{err}");

        // A credential written before the version led the message decodes to
        // version 0, which is no version this belmont reads.
        let err = Credential::decode(&wire::Credential::default().encode_to_vec())
            .unwrap_err()
            .to_string();
        assert!(err.contains("version 0"), "{err}");
    }

    // Trailing fields this reader does not know are skipped. The foreign field
    // here is tag 15, a length-delimited blob.
    #[test]
    fn credential_carrying_unknown_fields_still_reads() {
        let mut bytes = credential().encode().to_vec();
        bytes.extend_from_slice(&[0x7a, 0x03, b'c', b'a', b'p']);
        let read = Credential::decode(&bytes).unwrap();
        assert_eq!(read.host.as_str(), "dev-3");
        assert_eq!(read.seed.as_bytes(), &[7; 32]);
    }

    #[test]
    fn debug_of_a_credential_holds_no_seed() {
        let text = format!("{:?}", credential());
        assert!(text.contains("Host>(..)"), "{text}");
        assert!(!text.contains(&format!("{:?}", [7u8; 32])), "{text}");
        assert!(text.contains("dev-3"), "{text}");
    }

    #[test]
    fn truncated_seed_is_refused() {
        let wire = wire::Credential {
            version: Credential::VERSION,
            seed: vec![7; 16],
            cluster: "dev".into(),
            host: "dev-3".into(),
            log: vec![],
        };
        let err = Credential::decode(&wire.encode_to_vec()).unwrap_err();
        assert!(err.to_string().contains("found `16 bytes`"), "{err}");
    }

    #[test]
    fn nameless_credential_is_refused() {
        let wire = wire::Credential {
            version: Credential::VERSION,
            seed: vec![7; 32],
            cluster: "dev".into(),
            host: String::new(),
            log: vec![],
        };
        let err = Credential::decode(&wire.encode_to_vec()).unwrap_err();
        assert!(
            err.to_string().contains("expected the credential's host"),
            "{err}"
        );
    }

    // The names are the ones a derivation path is built from, so a credential
    // carrying anything else is refused at the parse rather than minting an
    // identity nothing else agrees with.
    #[test]
    fn credential_naming_no_label_is_refused() {
        let wire = wire::Credential {
            version: Credential::VERSION,
            seed: vec![7; 32],
            cluster: "dev".into(),
            host: "DEV_3".into(),
            log: vec![endpoint(1).as_bytes().to_vec()],
        };
        let err = crate::Report::from(&Credential::decode(&wire.encode_to_vec()).unwrap_err())
            .to_string();
        assert!(err.contains("DEV_3"), "{err}");
    }

    // The bootstrap values exist to find the log. A credential naming none
    // parses cleanly and can never converge, so it is refused at the parse.
    #[test]
    fn logless_credential_is_refused() {
        let wire = wire::Credential {
            version: Credential::VERSION,
            seed: vec![7; 32],
            cluster: "dev".into(),
            host: "dev-3".into(),
            log: vec![],
        };
        let err = Credential::decode(&wire.encode_to_vec()).unwrap_err();
        assert!(
            err.to_string()
                .contains("expected the credential's log hosts"),
            "{err}"
        );
    }

    #[test]
    fn missing_file_names_its_path() {
        let err = Credential::load(Path::new("/nowhere/belmont")).unwrap_err();
        assert!(err.to_string().contains("/nowhere/belmont"), "{err}");
    }

    // The credential reads under the name the unit asked
    // `LoadCredentialEncrypted=` for.
    #[test]
    fn credential_reads_under_systemds_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(CREDENTIAL),
            credential().encode().as_slice(),
        )
        .unwrap();
        let read = Credential::at(Some(dir.path().into())).unwrap();
        assert_eq!(read.host.as_str(), "dev-3");
        assert_eq!(read.log, vec![endpoint(1)]);
    }

    // Outside systemd there are no credentials at all, and the journal line an
    // operator debugs a dead boot from names the variable that is unset.
    #[test]
    fn program_outside_systemd_is_told_what_is_missing() {
        let err = Credential::at(None).unwrap_err().to_string();
        assert!(err.contains("CREDENTIALS_DIRECTORY"), "{err}");
    }

    #[test]
    fn missing_or_malformed_boot_credential_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let err = Credential::at(Some(dir.path().into())).unwrap_err();
        assert!(matches!(err, Error::Io(_)), "{err}");
        assert!(err.to_string().contains(CREDENTIAL), "{err}");

        std::fs::write(dir.path().join(CREDENTIAL), [0xff; 8]).unwrap();
        let err = Credential::at(Some(dir.path().into())).unwrap_err();
        assert!(matches!(err, Error::Decode(_)), "{err}");
    }
}
