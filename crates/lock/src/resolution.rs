//! [`Lock`]: `clusters/<name>/cluster.lock`, what the declaration resolves to: a [`Pin`] for each
//! flake reference it names, by its [`PinName`], the ids of the cluster and its hosts, and the id
//! of the log's host.
//! TOML, with a `version` read first and any other than this crate's refused by number.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::Path;
use std::str::FromStr;

use identity::{Cluster, Host, Id, Name};
use nix::FlakeRef;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// The file a cluster's resolutions are written to.
pub(crate) const LOCK: &str = "cluster.lock";

/// The version of `cluster.lock` this crate writes and reads.
const VERSION: u32 = 3;

/// The line `cluster.lock` opens with.
const HEADER: &str = "# Written by `belmont`: the resolutions of cluster.toml.\n";

/// Each pin of a lock, by its reference's text.
pub(crate) type Pins = BTreeMap<String, Pin>;

/// A cluster's resolutions: `cluster.lock`.
///
/// `FromStr` and `Display` read and write the TOML document; [`Lock::read`] reads a cluster
/// directory's. [`Manifest::lock`](crate::Manifest::lock) resolves and writes one.
///
/// # Examples
///
/// ```no_run
/// use lock::Lock;
///
/// if let Some(lock) = Lock::read("infra/clusters/dev")? {
///     for pin in lock.pins() {
///         println!("{} at {}", pin.reference, pin.locked);
///     }
/// }
/// # Ok::<(), lock::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lock {
    pub(crate) cluster: Id<Cluster>,
    pub(crate) log: Id<Host>,
    pub(crate) pins: Pins,
    pub(crate) hosts: BTreeMap<Name, Id<Host>>,
}

/// A flake reference the declaration names, resolved once to the reference nix locks it to.
///
/// `From<&Pin> for FlakeRef` returns the locked reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    /// The reference as the declaration names it, without an attribute.
    pub reference: FlakeRef,
    /// The reference nix locked it to, as `nix flake metadata` writes it: a revision in place of
    /// a branch, and the NAR hash a fetch is held to.
    pub locked: FlakeRef,
}

/// `cluster.lock` as written; the `version` key is the version.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Persisted {
    version: u32,
    cluster: ClusterTable,
    #[serde(default)]
    pins: BTreeMap<String, Resolution>,
    #[serde(default)]
    hosts: BTreeMap<Name, Id<Host>>,
}

/// The cluster's table: its id, and the id of the log's host.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClusterTable {
    id: Id<Cluster>,
    log: Id<Host>,
}

/// A pin as written, under its reference.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Resolution {
    locked: FlakeRef,
}

/// The one key read before the rest of the document.
#[derive(Deserialize)]
struct Versioned {
    version: u32,
}

impl Lock {
    /// Reads the resolutions of the cluster at `dir`, its `cluster.lock`, or `None` when the
    /// cluster has none yet.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the file fails to read, and whatever [`Lock::from_str`] refuses.
    pub fn read(dir: impl AsRef<Path>) -> Result<Option<Self>> {
        let path = dir.as_ref().join(LOCK);
        let text = match fs_err::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        text.parse().map(Some).map_err(|error| {
            if let Error::Toml { source, .. } = error {
                Error::Toml { path, source }
            } else {
                error
            }
        })
    }

    /// Returns every pin, in the order of their references.
    pub fn pins(&self) -> impl Iterator<Item = &Pin> {
        self.pins.values()
    }
}

impl FromStr for Lock {
    type Err = Error;

    /// Parses `cluster.lock`: the version first, then the document of that version.
    ///
    /// # Errors
    ///
    /// [`Error::Version`] when the document declares a version other than this crate's, and
    /// [`Error::Toml`] when it breaks the grammar of its version.
    fn from_str(text: &str) -> Result<Self> {
        let refused = |source| Error::Toml {
            path: LOCK.into(),
            source,
        };
        let Versioned { version } = toml::from_str(text).map_err(refused)?;
        if version != VERSION {
            return Err(Error::Version {
                found: version,
                expected: VERSION,
            });
        }
        let Persisted {
            version: _,
            cluster,
            pins,
            hosts,
        } = toml::from_str(text).map_err(refused)?;
        let pins = pins
            .into_iter()
            .map(|(reference, Resolution { locked })| {
                let pin = Pin {
                    reference: FlakeRef::from(reference.clone()),
                    locked,
                };
                (reference, pin)
            })
            .collect();
        Ok(Lock {
            cluster: cluster.id,
            log: cluster.log,
            pins,
            hosts,
        })
    }
}

impl fmt::Display for Lock {
    /// Writes `cluster.lock`: a header line, then the document.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let persisted = Persisted {
            version: VERSION,
            cluster: ClusterTable {
                id: self.cluster,
                log: self.log,
            },
            pins: self
                .pins
                .iter()
                .map(|(reference, pin)| {
                    let resolution = Resolution {
                        locked: pin.locked.clone(),
                    };
                    (reference.clone(), resolution)
                })
                .collect(),
            hosts: self.hosts.clone(),
        };
        let document = toml::to_string(&persisted).map_err(|_| fmt::Error)?;
        f.write_str(HEADER)?;
        f.write_str(&document)
    }
}

/// A pin the declaration names, by its key in `[cluster]`: `nixpkgs` or `belmont`.
///
/// `FromStr` and `Display` read and write the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PinName {
    /// The nixpkgs the hosts build from.
    Nixpkgs,
    /// The belmont that evaluates the declaration.
    Belmont,
}

impl PinName {
    /// Every pin, in the order `[cluster]` states them.
    pub const ALL: [PinName; 2] = [PinName::Nixpkgs, PinName::Belmont];
}

impl FromStr for PinName {
    type Err = Error;

    /// Parses a pin's key.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] for a key other than `nixpkgs` and `belmont`.
    fn from_str(text: &str) -> Result<Self> {
        PinName::ALL
            .into_iter()
            .find(|name| name.to_string() == text)
            .ok_or_else(|| Error::value("a pin of [cluster]: `nixpkgs` or `belmont`", text))
    }
}

impl fmt::Display for PinName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            PinName::Nixpkgs => "nixpkgs",
            PinName::Belmont => "belmont",
        })
    }
}

impl Pin {
    /// Resolves `reference` to the reference nix locks it to, with one `nix flake metadata`.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`] when nix fails to resolve it.
    pub async fn resolve(reference: &FlakeRef) -> Result<Self> {
        Ok(Pin {
            reference: reference.clone(),
            locked: reference.metadata().await?.locked,
        })
    }
}

impl From<&Pin> for FlakeRef {
    /// Returns the reference locked to the pin.
    fn from(pin: &Pin) -> Self {
        pin.locked.clone()
    }
}

#[cfg(test)]
mod tests {
    use proptest::collection::btree_map;
    use proptest::prelude::*;

    use super::*;

    fn id<L: identity::Level>() -> impl Strategy<Value = Id<L>> {
        any::<[u8; 32]>().prop_map(|bytes| hex_id(bytes).parse().expect("an id"))
    }

    // The id of the ed25519 key whose seed is `bytes`, through iroh's own text form.
    fn hex_id(bytes: [u8; 32]) -> String {
        identity::SecretKey::from_bytes(&bytes).public().to_string()
    }

    fn name() -> impl Strategy<Value = Name> {
        "[a-z]([a-z0-9-]{0,14}[a-z0-9])?".prop_map(|text| text.parse().expect("a DNS label"))
    }

    fn pin() -> impl Strategy<Value = Pin> {
        ("github:[a-z]{1,8}/[a-z]{1,8}", "[0-9a-f]{40}").prop_map(|(reference, revision)| Pin {
            locked: FlakeRef::from(format!("{reference}/{revision}?narHash=sha256-AAAA%3D")),
            reference: FlakeRef::from(reference),
        })
    }

    fn lock() -> impl Strategy<Value = Lock> {
        (
            id::<Cluster>(),
            id::<Host>(),
            proptest::collection::vec(pin(), 0..4),
            btree_map(name(), id::<Host>(), 0..4),
        )
            .prop_map(|(cluster, log, pins, hosts)| Lock {
                cluster,
                log,
                pins: pins
                    .into_iter()
                    .map(|pin| (pin.reference.to_string(), pin))
                    .collect(),
                hosts,
            })
    }

    proptest! {
        #[test]
        fn lock_round_trips_through_its_document(lock in lock()) {
            let text = lock.to_string();
            prop_assert!(text.starts_with(HEADER));
            let read: Lock = text.parse().expect("the document reads back");
            prop_assert_eq!(read, lock);
        }
    }

    #[test]
    fn other_version_is_refused_by_number() {
        for found in [0, 1, 2, 4] {
            let refusal = format!("version = {found}\n[cluster]\n")
                .parse::<Lock>()
                .expect_err("another version");
            assert!(
                matches!(refusal, Error::Version { found: f, expected: 3 } if f == found),
                "{refusal}"
            );
        }
    }

    #[test]
    fn pin_name_is_a_key_of_cluster() {
        for name in PinName::ALL {
            assert_eq!(name.to_string().parse::<PinName>().expect("a key"), name);
        }
        for text in ["state-version", "Nixpkgs", ""] {
            let refusal = text.parse::<PinName>().expect_err(text);
            assert!(matches!(refusal, Error::Value { .. }), "{refusal}");
        }
    }

    #[test]
    fn document_refuses_what_its_grammar_does_not_name() {
        let lock = Lock {
            cluster: hex_id([1; 32]).parse().expect("an id"),
            log: hex_id([2; 32]).parse().expect("an id"),
            pins: Pins::new(),
            hosts: BTreeMap::new(),
        };
        let text = lock.to_string();
        for edited in [
            text.replacen("version = 3", "version = 3\ndigest = \"x\"", 1),
            text.replacen("[cluster]", "[cluster]\nname = \"dev\"", 1),
            format!("{text}[pins.\"github:a/b\"]\nrevision = \"x\"\n"),
            format!("{text}[pins.\"github:a/b\"]\nlocked = \"github:a/b/c\"\nhash = \"x\"\n"),
        ] {
            let refusal = edited.parse::<Lock>().expect_err(&edited);
            assert!(matches!(refusal, Error::Toml { .. }), "{refusal}");
        }
    }
}
