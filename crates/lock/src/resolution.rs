//! [`Lock`]: `clusters/<name>/cluster.lock`, what the declaration resolves to: the belmont revision
//! that authored it, the nixpkgs pin, and the ids of the cluster, its hosts and their services.
//! TOML, with a `version` read first and an unknown one refused by number.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::Path;
use std::str::FromStr;

use gix::ObjectId;
use identity::{Cluster, Host, Id, Name, Service};
use nix::{FlakeRef, NarHash};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::role::Role;

/// The file a cluster's resolutions are written to.
pub(crate) const LOCK: &str = "cluster.lock";

/// The version of `cluster.lock` this crate writes, and the latest it reads.
const VERSION: u32 = 1;

/// The line `cluster.lock` opens with.
const HEADER: &str = "# Written by `belmont lock`: the resolutions of cluster.toml.\n";

/// A cluster's resolutions: `cluster.lock`.
///
/// `FromStr` and `Display` read and write the TOML document; [`Lock::open`] reads a cluster
/// directory's. [`Manifest::lock`](crate::Manifest::lock) authors one, and
/// [`Declaration::open`](crate::Declaration::open) holds it to the declaration.
///
/// # Examples
///
/// ```no_run
/// use lock::Lock;
///
/// let lock = Lock::open("infra/clusters/dev")?;
/// println!("nixpkgs {} at {}", lock.nixpkgs().branch, lock.nixpkgs().revision);
/// # Ok::<(), lock::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lock {
    pub(crate) belmont: ObjectId,
    pub(crate) nixpkgs: Nixpkgs,
    pub(crate) cluster: Id<Cluster>,
    pub(crate) hosts: BTreeMap<Name, Resolved>,
}

/// A host's resolutions: its id and its services' ids, by role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Resolved {
    pub(crate) id: Id<Host>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) services: BTreeMap<Role, Id<Service>>,
}

/// The nixpkgs the cluster's hosts build from: the declared branch and what it resolved to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nixpkgs {
    /// The branch `cluster.toml` declares.
    pub branch: String,
    /// The revision the branch resolved to.
    #[serde(with = "object_id")]
    pub revision: ObjectId,
    /// The NAR hash of the tree at that revision, which `fetchTree` holds the fetch to.
    pub hash: NarHash,
}

/// `cluster.lock` as written; the `version` key is the version.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Persisted {
    version: u32,
    #[serde(with = "object_id")]
    belmont: ObjectId,
    nixpkgs: Nixpkgs,
    cluster: ClusterTable,
    #[serde(default)]
    hosts: BTreeMap<Name, Resolved>,
}

/// The cluster's table: its id.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClusterTable {
    id: Id<Cluster>,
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

    /// Reads the resolutions of the cluster at `dir`: its `cluster.lock`.
    ///
    /// # Errors
    ///
    /// [`Error::NoLock`] when the cluster has none, and whatever [`Lock::read`] refuses.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref();
        Lock::read(dir)?.ok_or_else(|| Error::NoLock {
            path: dir.join(LOCK),
        })
    }

    /// Returns the revision of the belmont that authored the lock, which every build evaluates.
    #[must_use]
    pub fn belmont(&self) -> ObjectId {
        self.belmont
    }

    /// Returns the nixpkgs pin.
    #[must_use]
    pub fn nixpkgs(&self) -> &Nixpkgs {
        &self.nixpkgs
    }
}

impl FromStr for Lock {
    type Err = Error;

    /// Parses `cluster.lock`: the version first, then the document of that version.
    ///
    /// # Errors
    ///
    /// [`Error::Version`] when the document declares a version newer than this crate reads, and
    /// [`Error::Toml`] when it breaks the grammar of its version.
    fn from_str(text: &str) -> Result<Self> {
        let refused = |source| Error::Toml {
            path: LOCK.into(),
            source,
        };
        let Versioned { version } = toml::from_str(text).map_err(refused)?;
        match version {
            VERSION => {}
            0 => return Err(Error::value("a cluster.lock version from 1", "0")),
            found => {
                return Err(Error::Version {
                    found,
                    latest: VERSION,
                });
            }
        }
        let Persisted {
            version: _,
            belmont,
            nixpkgs,
            cluster,
            hosts,
        } = toml::from_str(text).map_err(refused)?;
        Ok(Lock {
            belmont,
            nixpkgs,
            cluster: cluster.id,
            hosts,
        })
    }
}

impl fmt::Display for Lock {
    /// Writes `cluster.lock`: a header line, then the document.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let persisted = Persisted {
            version: VERSION,
            belmont: self.belmont,
            nixpkgs: self.nixpkgs.clone(),
            cluster: ClusterTable { id: self.cluster },
            hosts: self.hosts.clone(),
        };
        let document = toml::to_string(&persisted).map_err(|_| fmt::Error)?;
        f.write_str(HEADER)?;
        f.write_str(&document)
    }
}

/// Holds the cluster id `locked` records to `derived`, the id a root derives for the cluster.
///
/// # Errors
///
/// [`Error::Root`] when the two differ: the cluster was locked under another root.
pub(crate) fn check_root(locked: Id<Cluster>, derived: Id<Cluster>) -> Result<()> {
    if locked == derived {
        Ok(())
    } else {
        Err(Error::Root { locked, derived })
    }
}

impl Nixpkgs {
    /// Resolves `branch` of nixpkgs on GitHub to its newest revision and that tree's NAR hash, with
    /// one `nix flake prefetch`. The branch is the one a [`Manifest`](crate::Manifest) declares.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] when nix locks the branch to no revision, and [`Error::Nix`] when the
    /// prefetch fails.
    pub async fn resolve(branch: &str) -> Result<Self> {
        let prefetched = FlakeRef::from(format!("github:NixOS/nixpkgs/{branch}"))
            .prefetch()
            .await?;
        let rev = prefetched.locked.rev;
        let revision = rev.as_deref().and_then(object_id::parse).ok_or_else(|| {
            Error::value(
                "a revision nix locks the branch to",
                rev.unwrap_or_default(),
            )
        })?;
        Ok(Nixpkgs {
            branch: branch.to_owned(),
            revision,
            hash: *prefetched.tree.nar_hash(),
        })
    }
}

impl From<&Nixpkgs> for FlakeRef {
    /// Returns the GitHub reference locked to the pin: `github:NixOS/nixpkgs/<revision>` with its
    /// NAR hash.
    fn from(pin: &Nixpkgs) -> Self {
        FlakeRef::from(format!(
            "github:NixOS/nixpkgs/{}?narHash={}",
            pin.revision, pin.hash
        ))
    }
}

/// An object id as its 40 lowercase hex characters, the spelling git prints.
pub(crate) mod object_id {
    use gix::ObjectId;
    use serde::{Deserialize as _, Deserializer, Serializer};

    /// Writes the id's hex.
    pub(crate) fn serialize<S: Serializer>(
        id: &ObjectId,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_str(id)
    }

    /// Reads 40 lowercase hex characters.
    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<ObjectId, D::Error> {
        let text = String::deserialize(deserializer)?;
        parse(&text).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "expected an object id of 40 lowercase hex characters, found `{text}`"
            ))
        })
    }

    /// Returns the object id `text` spells in 40 lowercase hex characters.
    pub(crate) fn parse(text: &str) -> Option<ObjectId> {
        let lowercase = text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !lowercase || text.len() != 40 {
            return None;
        }
        ObjectId::from_hex(text.as_bytes()).ok()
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

    fn object() -> impl Strategy<Value = ObjectId> {
        any::<[u8; 20]>().prop_map(ObjectId::from)
    }

    fn role() -> impl Strategy<Value = Role> {
        prop_oneof![Just(Role::Log), Just(Role::Object), Just(Role::Builder)]
    }

    fn lock() -> impl Strategy<Value = Lock> {
        (
            object(),
            ("[a-z][a-z0-9.-]{0,20}", object(), any::<[u8; 32]>()),
            id::<Cluster>(),
            btree_map(
                name(),
                (id::<Host>(), btree_map(role(), id::<Service>(), 0..3)),
                0..4,
            ),
        )
            .prop_map(|(belmont, (branch, revision, hash), cluster, hosts)| Lock {
                belmont,
                nixpkgs: Nixpkgs {
                    branch,
                    revision,
                    hash: NarHash::from(hash),
                },
                cluster,
                hosts: hosts
                    .into_iter()
                    .map(|(name, (id, services))| (name, Resolved { id, services }))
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
    fn unknown_version_is_refused_by_name() {
        let refusal = "version = 2\nbelmont = \"x\"\n"
            .parse::<Lock>()
            .expect_err("version 2");
        assert!(
            matches!(
                refusal,
                Error::Version {
                    found: 2,
                    latest: 1
                }
            ),
            "{refusal}"
        );
        assert_eq!(
            refusal.to_string(),
            "expected cluster.lock of version 1 or older, found version 2"
        );
    }

    #[test]
    fn document_refuses_what_its_grammar_does_not_name() {
        let lock = Lock {
            belmont: ObjectId::from([7; 20]),
            nixpkgs: Nixpkgs {
                branch: "nixos-unstable".into(),
                revision: ObjectId::from([8; 20]),
                hash: NarHash::from([9; 32]),
            },
            cluster: hex_id([1; 32]).parse().expect("an id"),
            hosts: BTreeMap::new(),
        };
        let text = lock.to_string();
        for (from, to) in [
            ("version = 1", "version = 1\ndigest = \"x\""),
            ("belmont = \"0707", "belmont = \"0X07"),
            ("[cluster]", "[cluster]\nname = \"dev\""),
        ] {
            let edited = text.replacen(from, to, 1);
            let refusal = edited.parse::<Lock>().expect_err(&edited);
            assert!(matches!(refusal, Error::Toml { .. }), "{refusal}");
        }
    }
}
