//! [`Lock`]: `clusters/<name>/cluster.lock`, what guards the seed, the log and the relay: the id
//! of the cluster, the id of the log's host, and the cluster's relay. TOML, with a `version` read
//! first and any other than this crate's refused by number.

use std::fmt;
use std::io;
use std::path::Path;
use std::str::FromStr;

use identity::{Cluster, Host, Id, RelayUrl, Seed};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// The file a cluster's pinned identity is written to, beside its `cluster.toml`.
pub const LOCK: &str = "cluster.lock";

/// The version of `cluster.lock` this crate writes and reads.
const VERSION: u32 = 1;

/// The line `cluster.lock` opens with.
const HEADER: &str = "# Written by `belmont`: the identity cluster.toml is pinned to.\n";

/// A cluster's pinned identity: `cluster.lock`. The cluster's id holds the file to its root seed,
/// and the log's host and the relay, which the first lock pins, are refused once they move, since
/// each imaged host's credential holds them.
///
/// `FromStr` and `Display` read and write the TOML document; [`Lock::read`] reads a cluster
/// directory's. [`Declaration::open`](crate::Declaration::open) writes one. A verb that reaches a
/// host by its name reads the lock alone: the host's id derives from the cluster's seed, which
/// [`Lock::verify`] holds to the lock, and its endpoint binds on [`Lock::relay`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lock {
    pub(crate) cluster: Id<Cluster>,
    pub(crate) log: Id<Host>,
    pub(crate) relay: Option<RelayUrl>,
}

/// `cluster.lock` as written; the `version` key is the version.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Persisted {
    version: u32,
    cluster: ClusterTable,
}

/// The cluster's table: its id, the id of the log's host, and its relay when it declares one.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClusterTable {
    id: Id<Cluster>,
    log: Id<Host>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relay: Option<RelayUrl>,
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

    /// Holds the lock to `cluster`, the seed of the cluster it pins.
    ///
    /// # Errors
    ///
    /// [`Error::Root`] when `cluster` derives another id than the lock pins: the root seed is
    /// other than the one the lock was written under.
    pub fn verify(&self, cluster: &Seed<Cluster>) -> Result<()> {
        let derived = cluster.id();
        if derived == self.cluster {
            Ok(())
        } else {
            Err(Error::Root {
                locked: self.cluster,
                derived,
            })
        }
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
        } = toml::from_str(text).map_err(refused)?;
        Ok(Lock {
            cluster: cluster.id,
            log: cluster.log,
            relay: cluster.relay,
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
                relay: self.relay.clone(),
            },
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

    fn lock() -> impl Strategy<Value = Lock> {
        (
            id::<Cluster>(),
            id::<Host>(),
            proptest::option::of("https://[a-z]{1,12}\\.example\\.org"),
        )
            .prop_map(|(cluster, log, relay)| Lock {
                cluster,
                log,
                relay: relay.map(|relay| relay.parse().expect("a relay's URL")),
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
            cluster: hex_id([1; 32]).parse().expect("an id"),
            log: hex_id([2; 32]).parse().expect("an id"),
            relay: None,
        };
        let text = lock.to_string();
        for edited in [
            text.replacen("version = 1", "version = 1\ndigest = \"x\"", 1),
            text.replacen("[cluster]", "[cluster]\nname = \"dev\"", 1),
            format!("{text}[pins.a]\nreference = \"github:a/b\"\n"),
        ] {
            let refusal = edited.parse::<Lock>().expect_err(&edited);
            assert!(matches!(refusal, Error::Toml { .. }), "{refusal}");
        }
    }
}
