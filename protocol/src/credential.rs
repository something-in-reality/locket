//! The credential: what a host knows about itself at boot — the wire form of
//! its [`Seed<Host>`] plus the log endpoints it bootstraps with. Image
//! assembly writes it; systemd hands it to the daemon every boot; nothing
//! minted from it is ever written to disk.
//!
//! A credential is decoded, used and discarded. It is never
//! decode–re-encoded: prost drops the unknown fields a newer writer put
//! there, so a rewrite would silently shed them. Any rewrite of a credential
//! is a fresh mint from the seed, which is what assembling an image does.

use std::ffi::OsString;
use std::fmt;
use std::path::Path;

use anyhow::{Context, Result, bail};
use identity::{EndpointId, Host, Name, Seed};
use prost::Message;
use zeroize::{Zeroize, Zeroizing};

use crate::message::endpoint_id;
use crate::wire;

/// The credential's name. Image assembly writes `belmont.cred` into the
/// ESP's `/loader/credentials/`; the daemon reads it under this name from
/// its credentials directory.
pub const CREDENTIAL: &str = "belmont";

/// What a host knows about itself at boot, parsed: the seed is 32 bytes, the
/// names are names, the endpoints are real endpoint ids. Everything but
/// `seed` is a value the host bootstraps with — enough to know itself and to
/// find the log the first time, superseded by whatever the latest closure
/// says.
///
/// The wire shape is `belmont.v1.Credential` (`proto/`), and [`VERSION`]
/// leads it: a reader that does not know the version it finds refuses naming
/// both rather than deriving keys from a shape it guessed at. The value in
/// hand is always this version, so the number lives beside the type and not
/// in it.
///
/// A credential is decoded, used and discarded. It is never
/// decode–re-encoded — a rewrite is a fresh mint from the seed.
///
/// [`VERSION`]: Credential::VERSION
pub struct Credential {
    /// The host's seed — every key it holds is minted here.
    pub seed: Seed<Host>,
    pub cluster: Name,
    pub host: Name,
    /// The log hosts' endpoints the host bootstraps with — at least one, or
    /// the host could never converge. A list from the start, so multi-host
    /// log costs no format change.
    pub log: Vec<EndpointId>,
}

/// Every field but the seed, whose own `Debug` prints its level alone.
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

    /// The boot read: `$CREDENTIALS_DIRECTORY/belmont`, where a unit's
    /// `LoadCredentialEncrypted=` lays the plaintext. Every program that acts
    /// as this host reads it here — the daemon and its secrets mode — so the
    /// agreement with systemd has one expression. systemd stays quiet about a
    /// credential that never arrived, so the named failure is this function's
    /// whole job.
    pub fn from_boot() -> Result<Self> {
        Self::at(std::env::var_os("CREDENTIALS_DIRECTORY"))
    }

    fn at(dir: Option<OsString>) -> Result<Self> {
        let dir = dir.context(
            "$CREDENTIALS_DIRECTORY is unset — systemd handed this program no credentials; \
             the unit imports the ESP credential via LoadCredentialEncrypted=",
        )?;
        Self::load(&Path::new(&dir).join(CREDENTIAL))
    }

    /// Read the credential file at `path` — the boot read. A missing or
    /// malformed credential fails here: systemd treats plaintext ESP
    /// credentials as untrusted and reports nothing on the daemon's behalf.
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = Zeroizing::new(std::fs::read(path).with_context(|| {
            format!(
                "no credential at {}; image assembly writes one into the ESP — \
                 re-assemble this host's image",
                path.display()
            )
        })?);
        Self::decode(&bytes).with_context(|| format!("the credential at {}", path.display()))
    }

    /// Parse the wire bytes image assembly wrote.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut wire = wire::Credential::decode(bytes).context(
            "decoding the credential; a credential written before this belmont carries no \
             version field — re-assemble this host's image, then re-flash it",
        )?;
        if wire.version != Self::VERSION {
            wire.seed.zeroize();
            bail!(
                "the credential declares version {}; this belmont reads version {} — \
                 re-assemble this host's image, then re-flash it",
                wire.version,
                Self::VERSION
            );
        }
        // Zeroizing from the moment the bytes are lifted: every refusal below
        // drops the seed rather than leaving it on the stack.
        let seed = Zeroizing::new(<[u8; 32]>::try_from(wire.seed.as_slice()).map_err(|_| {
            anyhow::anyhow!(
                "the credential's seed is {} bytes, not 32 — the credential is malformed; \
                 re-assemble this host's image",
                wire.seed.len()
            )
        })?);
        wire.seed.zeroize();
        let named = |field: &str, value: &str| -> Result<()> {
            if value.is_empty() {
                bail!(
                    "the credential names no {field}; image assembly writes both the cluster \
                     and the host — re-assemble this host's image"
                );
            }
            Ok(())
        };
        named("cluster", &wire.cluster)?;
        named("host", &wire.host)?;
        if wire.log.is_empty() {
            bail!(
                "the credential names no log hosts; a host needs at least one endpoint to \
                 find the log — declare the log service in cluster.toml, re-author the lock, \
                 then re-assemble this host's image"
            );
        }
        let log = wire
            .log
            .iter()
            .map(|bytes| endpoint_id(bytes).context("in the credential's log endpoints"))
            .collect::<Result<_>>()?;
        Ok(Credential {
            seed: Seed::<Host>::from_bytes(*seed),
            cluster: wire.cluster.parse().context("the credential's cluster")?,
            host: wire.host.parse().context("the credential's host")?,
            log,
        })
    }

    /// The wire bytes — what image assembly writes into the ESP.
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
    fn a_credential_survives_the_wire() {
        let bytes = credential().encode();
        let read = Credential::decode(&bytes).unwrap();
        assert_eq!(read.seed.as_bytes(), &[7; 32]);
        assert_eq!(read.cluster.as_str(), "dev");
        assert_eq!(read.host.as_str(), "dev-3");
        assert_eq!(read.log, vec![endpoint(1)]);
    }

    /// The boot read: the file image assembly left in the ESP, under the name
    /// systemd hands the daemon.
    #[test]
    fn a_credential_survives_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CREDENTIAL);
        std::fs::write(&path, credential().encode().as_slice()).unwrap();
        let read = Credential::load(&path).unwrap();
        assert_eq!(read.seed.as_bytes(), &[7; 32]);
        assert_eq!(read.host.as_str(), "dev-3");
        assert_eq!(read.log, vec![endpoint(1)]);
    }

    /// The numbering, spelled out: a credential sits in an ESP for the life of
    /// the machine, and the boot that reads it can be any number of releases
    /// later. Each tag byte below is `field << 3 | kind`, so moving a field to
    /// another number lands here before it lands on a host that will not boot.
    #[test]
    fn the_credential_encodes_under_the_numbers_an_esp_carries() {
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

    /// The version leads the message so a reader that does not know the shape
    /// below it refuses rather than deriving keys from a guess. The refusal
    /// names the version found and the one read.
    #[test]
    fn a_credential_of_another_version_is_refused() {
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

    /// Trailing fields this reader does not know are skipped, so a version 1
    /// credential carrying them reads as the version 1 credential it is. The
    /// foreign field here is tag 15, a length-delimited blob.
    #[test]
    fn a_credential_carrying_unknown_fields_still_reads() {
        let mut bytes = credential().encode().to_vec();
        bytes.extend_from_slice(&[0x7a, 0x03, b'c', b'a', b'p']);
        let read = Credential::decode(&bytes).unwrap();
        assert_eq!(read.host.as_str(), "dev-3");
        assert_eq!(read.seed.as_bytes(), &[7; 32]);
    }

    #[test]
    fn the_debug_of_a_credential_holds_no_seed() {
        let text = format!("{:?}", credential());
        assert!(text.contains("Host>(..)"), "{text}");
        assert!(!text.contains(&format!("{:?}", [7u8; 32])), "{text}");
        assert!(text.contains("dev-3"), "{text}");
    }

    #[test]
    fn a_truncated_seed_is_refused() {
        let wire = wire::Credential {
            version: Credential::VERSION,
            seed: vec![7; 16],
            cluster: "dev".into(),
            host: "dev-3".into(),
            log: vec![],
        };
        let err = Credential::decode(&wire.encode_to_vec()).unwrap_err();
        assert!(err.to_string().contains("16 bytes, not 32"), "{err}");
    }

    #[test]
    fn a_nameless_credential_is_refused() {
        let wire = wire::Credential {
            version: Credential::VERSION,
            seed: vec![7; 32],
            cluster: "dev".into(),
            host: String::new(),
            log: vec![],
        };
        let err = Credential::decode(&wire.encode_to_vec()).unwrap_err();
        assert!(err.to_string().contains("names no host"), "{err}");
    }

    /// The names are the ones a derivation path is built from, so a
    /// credential carrying anything else is refused at the parse rather than
    /// minting an identity nothing else agrees with.
    #[test]
    fn a_credential_naming_no_label_is_refused() {
        let wire = wire::Credential {
            version: Credential::VERSION,
            seed: vec![7; 32],
            cluster: "dev".into(),
            host: "DEV_3".into(),
            log: vec![endpoint(1).as_bytes().to_vec()],
        };
        let err = format!(
            "{:#}",
            Credential::decode(&wire.encode_to_vec()).unwrap_err()
        );
        assert!(err.contains("DEV_3"), "{err}");
    }

    /// The bootstrap values exist to find the log; a credential naming none
    /// parses cleanly and can never converge, so it is refused at the parse.
    #[test]
    fn a_logless_credential_is_refused() {
        let wire = wire::Credential {
            version: Credential::VERSION,
            seed: vec![7; 32],
            cluster: "dev".into(),
            host: "dev-3".into(),
            log: vec![],
        };
        let err = Credential::decode(&wire.encode_to_vec()).unwrap_err();
        assert!(err.to_string().contains("names no log hosts"), "{err}");
    }

    #[test]
    fn a_missing_file_names_its_path() {
        let err = Credential::load(Path::new("/nowhere/belmont")).unwrap_err();
        assert!(format!("{err:#}").contains("/nowhere/belmont"), "{err:#}");
    }

    /// The boot read, from systemd's side: the credential reads under the
    /// name the unit asked `LoadCredentialEncrypted=` for.
    #[test]
    fn the_credential_reads_under_systemds_name() {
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

    /// Outside systemd there are no credentials at all, and the journal line
    /// an operator debugs a dead boot from says which wiring is missing.
    #[test]
    fn a_program_outside_systemd_is_told_what_is_missing() {
        let err = format!("{:#}", Credential::at(None).unwrap_err());
        assert!(err.contains("CREDENTIALS_DIRECTORY"), "{err}");
        assert!(err.contains("LoadCredentialEncrypted"), "{err}");
    }

    /// Absence and garbage both name the path they failed on.
    #[test]
    fn a_missing_or_malformed_boot_credential_names_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let err = format!("{:#}", Credential::at(Some(dir.path().into())).unwrap_err());
        assert!(err.contains(CREDENTIAL), "{err}");

        std::fs::write(dir.path().join(CREDENTIAL), [0xff; 8]).unwrap();
        let err = format!("{:#}", Credential::at(Some(dir.path().into())).unwrap_err());
        assert!(err.contains(CREDENTIAL), "{err}");
    }
}
