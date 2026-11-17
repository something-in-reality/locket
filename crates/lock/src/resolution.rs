//! [`Lock`]: `clusters/<name>/cluster.lock`, what the declaration resolves to: a [`Pin`] for each
//! flake reference it names, the ids of the cluster, its operator's endpoints and its hosts, and
//! the [`Home`] the directory was locked from. TOML, with a `version` read first and an unknown one refused by number.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Component, Path};
use std::str::FromStr;

use identity::{Cluster, EndpointId, Host, Id, Name};
use nix::FlakeRef;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::host::UserName;

/// The file a cluster's resolutions are written to.
pub(crate) const LOCK: &str = "cluster.lock";

/// The version of `cluster.lock` this crate writes, and the latest it reads.
const VERSION: u32 = 1;

/// The line `cluster.lock` opens with.
const HEADER: &str = "# Written by `belmont lock`: the resolutions of cluster.toml.\n";

/// Each pin of a lock, by its reference's text.
pub(crate) type Pins = BTreeMap<String, Pin>;

/// A cluster's resolutions: `cluster.lock`.
///
/// `FromStr` and `Display` read and write the TOML document; [`Lock::read`] reads a cluster
/// directory's. [`Manifest::lock`](crate::Manifest::lock) authors one, and
/// [`Declaration::open`](crate::Declaration::open) holds it to the declaration.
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
    pub(crate) operators: Vec<EndpointId>,
    pub(crate) home: Option<Home>,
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

/// The directory a lock was read from, as a place in a user's home: a plain file placed in that
/// user's home links into it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Table")]
pub struct Home {
    user: UserName,
    path: String,
}

/// A home as `cluster.lock` writes it, before its path is held to its grammar.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    user: UserName,
    path: String,
}

/// `cluster.lock` as written; the `version` key is the version.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Persisted {
    version: u32,
    cluster: ClusterTable,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    home: Option<Home>,
    #[serde(default)]
    pins: BTreeMap<String, Resolution>,
    #[serde(default)]
    hosts: BTreeMap<Name, Id<Host>>,
}

/// The cluster's table: its id, and its operator's endpoint ids in the order the cluster seed
/// derives them.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClusterTable {
    id: Id<Cluster>,
    operators: Vec<EndpointId>,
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

    /// Returns the home the directory was locked from, when the lock records one.
    #[must_use]
    pub fn home(&self) -> Option<&Home> {
        self.home.as_ref()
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
            cluster,
            home,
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
            operators: cluster.operators,
            home,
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
                operators: self.operators.clone(),
            },
            home: self.home.clone(),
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

impl Home {
    /// Returns the home of `user` at `path`, relative to it.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] when `path` is other than plain UTF-8 names joined by `/`.
    pub fn new(user: UserName, path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let refused = || {
            Error::value(
                "a path relative to a home, of plain names joined by `/`",
                path.display().to_string(),
            )
        };
        let names = path
            .components()
            .map(|component| match component {
                Component::Normal(name) => name.to_str(),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .filter(|names| !names.is_empty())
            .ok_or_else(refused)?;
        Ok(Home {
            user,
            path: names.join("/"),
        })
    }

    /// Returns the user whose home holds the directory.
    #[must_use]
    pub fn user(&self) -> &UserName {
        &self.user
    }

    /// Returns the directory's path, relative to the user's home.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }
}

impl TryFrom<Table> for Home {
    type Error = Error;

    fn try_from(Table { user, path }: Table) -> Result<Self> {
        Home::new(user, path)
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

    fn home() -> impl Strategy<Value = Option<Home>> {
        proptest::option::of("[a-z]{1,8}(/[a-z][a-z.]{0,7}){0,2}".prop_map(|path| {
            Home::new(UserName::try_from("dyl".to_owned()).expect("a user"), path).expect("a home")
        }))
    }

    fn lock() -> impl Strategy<Value = Lock> {
        (
            id::<Cluster>(),
            proptest::collection::vec(id::<Cluster>(), 0..3),
            home(),
            proptest::collection::vec(pin(), 0..4),
            btree_map(name(), id::<Host>(), 0..4),
        )
            .prop_map(|(cluster, operators, home, pins, hosts)| Lock {
                cluster,
                operators: operators.into_iter().map(EndpointId::from).collect(),
                home,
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
    fn unknown_version_is_refused_by_name() {
        let refusal = "version = 2\n[cluster]\n"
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
    }

    #[test]
    fn document_refuses_what_its_grammar_does_not_name() {
        let lock = Lock {
            cluster: hex_id([1; 32]).parse().expect("an id"),
            operators: Vec::new(),
            home: None,
            pins: Pins::new(),
            hosts: BTreeMap::new(),
        };
        let text = lock.to_string();
        for edited in [
            text.replacen("version = 1", "version = 1\ndigest = \"x\"", 1),
            text.replacen("[cluster]", "[cluster]\nname = \"dev\"", 1),
            format!("{text}[home]\nuser = \"dyl\"\npath = \"../infra\"\n"),
            format!("{text}[pins.\"github:a/b\"]\nrevision = \"x\"\n"),
            format!("{text}[pins.\"github:a/b\"]\nlocked = \"github:a/b/c\"\nhash = \"x\"\n"),
        ] {
            let refusal = edited.parse::<Lock>().expect_err(&edited);
            assert!(matches!(refusal, Error::Toml { .. }), "{refusal}");
        }
    }
}
