//! The credential: what a host knows about itself at boot. Image assembly
//! writes it; systemd hands it to the daemon every boot; nothing derived
//! from it is ever written to disk.

use std::ffi::OsString;
use std::fmt;
use std::path::Path;

use anyhow::{Context, Result, bail};
use iroh_base::EndpointId;
use prost::Message;
use zeroize::{Zeroize, Zeroizing};

use crate::message::endpoint_id;
use crate::wire;

/// The credential's name. Image assembly writes `belmont.cred` into the
/// ESP's `/loader/credentials/`; the daemon reads it under this name from
/// its credentials directory.
pub const CREDENTIAL: &str = "belmont";

/// The host's identity root: the single node all of its protocol keys derive
/// from — `host_root(cluster, host)` under the seed. Zeroed on drop, and its
/// `Debug` shows nothing: one leak compromises the host for good, since
/// nothing here rotates without the seed.
pub struct HostRoot(Zeroizing<[u8; 32]>);

impl HostRoot {
    pub fn new(bytes: [u8; 32]) -> Self {
        HostRoot(Zeroizing::new(bytes))
    }

    /// The raw root — the input to every key derivation the host performs.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for HostRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HostRoot(..)")
    }
}

/// What a host knows about itself at boot, parsed: the root is 32 bytes, the
/// names are non-empty, the endpoints are real endpoint ids. Everything but
/// `host_root` is a value the host bootstraps with — enough to find the log
/// the first time, superseded by whatever the latest closure says.
///
/// The wire shape is `belmont.v1.Credential` (`proto/`): skippable tagged
/// fields let the credential grow, so a future capability layer is a new
/// field an old reader skips rather than a new format.
pub struct Credential {
    pub host_root: HostRoot,
    pub cluster: String,
    pub host: String,
    /// The log hosts' endpoints the host bootstraps with — at least one, or
    /// the host could never converge. A list from the start, so multi-host
    /// log costs no format change.
    pub log: Vec<EndpointId>,
}

/// Every field but the root: the root stays out of `assert_eq!` output and
/// log lines.
impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Credential {
            host_root,
            cluster,
            host,
            log,
        } = self;
        f.debug_struct("Credential")
            .field("host_root", host_root)
            .field("cluster", cluster)
            .field("host", host)
            .field("log", log)
            .finish()
    }
}

impl Credential {
    /// The boot read: `$CREDENTIALS_DIRECTORY/belmont`, where a unit's
    /// `LoadCredentialEncrypted=` lays the plaintext. Every program that acts
    /// as this host reads it here — the daemon, its secrets mode, the log
    /// broker's credential renderer — so the agreement with systemd has one
    /// expression. systemd stays quiet about a credential that never arrived,
    /// so the named failure is this function's whole job.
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
                 re-assemble this host's image with palm build",
                path.display()
            )
        })?);
        Self::decode(&bytes).with_context(|| format!("the credential at {}", path.display()))
    }

    /// Parse the wire bytes image assembly wrote.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut wire = wire::Credential::decode(bytes).context("decoding the credential")?;
        let root: [u8; 32] = wire.host_root.as_slice().try_into().map_err(|_| {
            anyhow::anyhow!(
                "the credential's host_root is {} bytes, not 32 — the credential is \
                 malformed; re-assemble this host's image with palm build",
                wire.host_root.len()
            )
        })?;
        wire.host_root.zeroize();
        for (field, value) in [("cluster", &wire.cluster), ("host", &wire.host)] {
            if value.is_empty() {
                bail!(
                    "the credential names no {field}; image assembly writes both the \
                     cluster and the host — re-assemble this host's image with palm build"
                );
            }
        }
        if wire.log.is_empty() {
            bail!(
                "the credential names no log hosts; a host needs at least one endpoint to \
                 find the log — declare the log service and re-run palm apply, then palm build"
            );
        }
        let log = wire
            .log
            .iter()
            .map(|bytes| endpoint_id(bytes).context("in the credential's log endpoints"))
            .collect::<Result<_>>()?;
        Ok(Credential {
            host_root: HostRoot::new(root),
            cluster: wire.cluster,
            host: wire.host,
            log,
        })
    }

    /// The wire bytes — what image assembly writes into the ESP.
    pub fn encode(&self) -> Zeroizing<Vec<u8>> {
        let mut wire = wire::Credential {
            host_root: self.host_root.as_bytes().to_vec(),
            cluster: self.cluster.clone(),
            host: self.host.clone(),
            log: self.log.iter().map(|id| id.as_bytes().to_vec()).collect(),
        };
        let bytes = Zeroizing::new(wire.encode_to_vec());
        wire.host_root.zeroize();
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(n: u8) -> EndpointId {
        iroh_base::SecretKey::from_bytes(&[n; 32]).public()
    }

    fn credential() -> Credential {
        Credential {
            host_root: HostRoot::new([7; 32]),
            cluster: "dev".into(),
            host: "dev-3".into(),
            log: vec![endpoint(1)],
        }
    }

    #[test]
    fn a_credential_survives_the_wire() {
        let bytes = credential().encode();
        let read = Credential::decode(&bytes).unwrap();
        assert_eq!(read.host_root.as_bytes(), &[7; 32]);
        assert_eq!(read.cluster, "dev");
        assert_eq!(read.host, "dev-3");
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
        assert_eq!(read.host_root.as_bytes(), &[7; 32]);
        assert_eq!(read.host, "dev-3");
        assert_eq!(read.log, vec![endpoint(1)]);
    }

    /// The numbering, spelled out: a credential sits in an ESP for the life of
    /// the machine, and the boot that reads it can be any number of releases
    /// later. Each tag byte below is `field << 3 | 2`, so moving a field to
    /// another number lands here before it lands on a host that will not boot.
    #[test]
    fn the_credential_encodes_under_the_numbers_an_esp_carries() {
        let mut expected = Vec::new();
        expected.extend_from_slice(&[0x0a, 32]); // 1: host_root
        expected.extend_from_slice(&[7; 32]);
        expected.extend_from_slice(&[0x12, 3]); // 2: cluster
        expected.extend_from_slice(b"dev");
        expected.extend_from_slice(&[0x1a, 5]); // 3: host
        expected.extend_from_slice(b"dev-3"); // 4 is retired with the relay
        expected.extend_from_slice(&[0x2a, 32]); // 5: log
        expected.extend_from_slice(endpoint(1).as_bytes());
        assert_eq!(credential().encode().as_slice(), expected);
    }

    /// The expansion the format promises: a reader skips fields it predates,
    /// so a future capability layer extends the credential in place. The
    /// foreign field here is tag 15, a length-delimited blob this version
    /// has never heard of.
    #[test]
    fn a_credential_from_the_future_still_reads() {
        let mut bytes = credential().encode().to_vec();
        bytes.extend_from_slice(&[0x7a, 0x03, b'c', b'a', b'p']);
        let read = Credential::decode(&bytes).unwrap();
        assert_eq!(read.host, "dev-3");
        assert_eq!(read.host_root.as_bytes(), &[7; 32]);
    }

    #[test]
    fn the_debug_of_a_credential_holds_no_root() {
        let text = format!("{:?}", credential());
        assert!(text.contains("HostRoot(..)"), "{text}");
        assert!(!text.contains(&format!("{:?}", [7u8; 32])), "{text}");
        assert!(text.contains("dev-3"), "{text}");
    }

    #[test]
    fn a_truncated_root_is_refused() {
        let wire = wire::Credential {
            host_root: vec![7; 16],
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
            host_root: vec![7; 32],
            cluster: "dev".into(),
            host: String::new(),
            log: vec![],
        };
        let err = Credential::decode(&wire.encode_to_vec()).unwrap_err();
        assert!(err.to_string().contains("names no host"), "{err}");
    }

    /// The bootstrap values exist to find the log; a credential naming none
    /// parses cleanly and can never converge, so it is refused at the parse.
    #[test]
    fn a_logless_credential_is_refused() {
        let wire = wire::Credential {
            host_root: vec![7; 32],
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
        assert_eq!(read.host, "dev-3");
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
