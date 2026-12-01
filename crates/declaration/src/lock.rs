//! [`Lock`]: `clusters/<name>/cluster.lock`, what guards the seed, the log and the relay, and
//! what each host was first installed with: the cluster's [`Pinned`] identity, its id, the id of
//! the log's host and its relay, and each host's [`StateVersion`]. TOML, with a `version` read
//! first and any other than this crate's refused by number.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::Path;
use std::str::FromStr;

use identity::{Cluster, Host, Id, Name, RelayUrl, Seed};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// The file a cluster's pinned identity is written to, beside its `cluster.toml`.
pub const LOCK: &str = "cluster.lock";

/// The version of `cluster.lock` this crate writes and reads.
const VERSION: u32 = 1;

/// The line `cluster.lock` opens with.
const HEADER: &str = "# Written by `belmont`: the identity cluster.toml is pinned to.\n";

/// A host's `system.stateVersion`: the release of its class's module system it was first
/// installed with, as that module system types it. A NixOS host's is nixpkgs' release, `"26.11"`;
/// a darwin host's is nix-darwin's state version, `6`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StateVersion {
    /// A release, as NixOS states it.
    Release(String),
    /// A number, as nix-darwin states it.
    Number(u32),
}

/// A cluster's pinned identity and its hosts' state versions: `cluster.lock`. The cluster's id
/// holds the file to its root seed, and the log's host and the relay, which the first lock pins,
/// are refused once they move, since each imaged host's credential holds them. Each host's state
/// version is recorded once, by [`Declaration::record`](crate::Declaration::record), and kept
/// while the declaration declares the host.
///
/// `FromStr` and `Display` read and write the TOML document; [`Lock::read`] reads a cluster
/// directory's. [`Declaration::open`](crate::Declaration::open) writes one. A verb that reaches a
/// host by its name reads [`Lock::cluster`] alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lock {
    pub(crate) cluster: Pinned,
    pub(crate) hosts: BTreeMap<Name, StateVersion>,
}

/// A cluster's pinned identity: its id, the id of the log's host, and its relay when it declares
/// one. The `[cluster]` table of `cluster.lock` and of a host's
/// [`Membership`](crate::Membership). A verb reaches a host by its name with it alone: the host's
/// id derives from the cluster's seed, which [`Pinned::verify`] holds to the id, and its endpoint
/// binds on [`Pinned::relay`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pinned {
    pub(crate) id: Id<Cluster>,
    pub(crate) log: Id<Host>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) relay: Option<RelayUrl>,
}

/// `cluster.lock` as written; the `version` key is the version.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Persisted {
    version: u32,
    cluster: Pinned,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    hosts: BTreeMap<Name, HostTable>,
}

/// A host's table: the state version it was first installed with.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct HostTable {
    state_version: StateVersion,
}

/// The one key read before the rest of the document.
#[derive(Deserialize)]
struct Versioned {
    version: u32,
}

impl Lock {
    /// Reads the pinned identity of the cluster at `dir`, its `cluster.lock`, or `None` when the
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

    /// Returns the cluster's pinned identity.
    #[must_use]
    pub fn cluster(&self) -> &Pinned {
        &self.cluster
    }
}

impl Pinned {
    /// Holds the identity to `cluster`, the seed of the cluster it pins.
    ///
    /// # Errors
    ///
    /// [`Error::Root`] when `cluster` derives another id than the identity pins: the root seed is
    /// other than the one the identity was pinned under.
    pub fn verify(&self, cluster: &Seed<Cluster>) -> Result<()> {
        let derived = cluster.id();
        if derived == self.id {
            Ok(())
        } else {
            Err(Error::Root {
                locked: self.id,
                derived,
            })
        }
    }

    /// Returns the id of the log's host.
    #[must_use]
    pub fn log(&self) -> Id<Host> {
        self.log
    }

    /// Returns the relay the cluster's endpoints use, or `None` for n0's.
    #[must_use]
    pub fn relay(&self) -> Option<&RelayUrl> {
        self.relay.as_ref()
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
            hosts,
        } = toml::from_str(text).map_err(refused)?;
        Ok(Lock {
            cluster,
            hosts: hosts
                .into_iter()
                .map(|(name, host)| (name, host.state_version))
                .collect(),
        })
    }
}

impl fmt::Display for Lock {
    /// Writes `cluster.lock`: a header line, then the document.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let persisted = Persisted {
            version: VERSION,
            cluster: self.cluster.clone(),
            hosts: self
                .hosts
                .iter()
                .map(|(name, version)| {
                    let state_version = version.clone();
                    (name.clone(), HostTable { state_version })
                })
                .collect(),
        };
        let document = toml::to_string(&persisted).map_err(|_| fmt::Error)?;
        f.write_str(HEADER)?;
        f.write_str(&document)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn id<L: identity::Level>() -> impl Strategy<Value = Id<L>> {
        any::<[u8; 32]>().prop_map(|bytes| hex_id(bytes).parse().expect("an id"))
    }

    // The id of the ed25519 key whose seed is `bytes`, through iroh's own text form.
    fn hex_id(bytes: [u8; 32]) -> String {
        identity::SecretKey::from_bytes(&bytes).public().to_string()
    }

    fn state_version() -> impl Strategy<Value = StateVersion> {
        prop_oneof![
            "[0-9]{2}\\.[0-9]{2}".prop_map(StateVersion::Release),
            (1..10u32).prop_map(StateVersion::Number),
        ]
    }

    fn lock() -> impl Strategy<Value = Lock> {
        (
            id::<Cluster>(),
            id::<Host>(),
            proptest::option::of("https://[a-z]{1,12}\\.example\\.org"),
            proptest::collection::btree_map("[a-z][a-z0-9]{0,8}", state_version(), 0..4),
        )
            .prop_map(|(id, log, relay, hosts)| Lock {
                cluster: Pinned {
                    id,
                    log,
                    relay: relay.map(|relay| relay.parse().expect("a relay's URL")),
                },
                hosts: hosts
                    .into_iter()
                    .map(|(name, version)| (name.parse().expect("a host's name"), version))
                    .collect(),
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
        for found in [0, 2] {
            let refusal = format!("version = {found}\n[cluster]\n")
                .parse::<Lock>()
                .expect_err("another version");
            assert!(
                matches!(refusal, Error::Version { found: f, expected: 1 } if f == found),
                "{refusal}"
            );
        }
    }

    #[test]
    fn document_refuses_what_its_grammar_does_not_name() {
        let lock = Lock {
            cluster: Pinned {
                id: hex_id([1; 32]).parse().expect("an id"),
                log: hex_id([2; 32]).parse().expect("an id"),
                relay: None,
            },
            hosts: BTreeMap::from([("laptop".parse().expect("a name"), StateVersion::Number(6))]),
        };
        let text = lock.to_string();
        assert!(
            text.ends_with("[hosts.laptop]\nstate-version = 6\n"),
            "{text}"
        );
        for edited in [
            text.replacen("version = 1", "version = 1\ndigest = \"x\"", 1),
            text.replacen("[cluster]", "[cluster]\nname = \"dev\"", 1),
            format!("{text}[pins.a]\nreference = \"github:a/b\"\n"),
            text.replacen("state-version = 6", "state-version = 6\nsystem = \"x\"", 1),
        ] {
            let refusal = edited.parse::<Lock>().expect_err(&edited);
            assert!(matches!(refusal, Error::Toml { .. }), "{refusal}");
        }
    }
}
