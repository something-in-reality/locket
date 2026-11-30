//! [`Lock`]: `clusters/<name>/cluster.lock`, what the declaration resolves to: a [`Pin`] for each
//! input the declaration names, by its [`InputName`], the id of the cluster, the id of the log's host,
//! and the cluster's relay.
//! TOML, with a `version` read first and any other than this crate's refused by number.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::Path;
use std::str::FromStr;

use identity::{Cluster, Host, Id, RelayUrl};
use nix::FlakeRef;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::error::{Error, Result};

/// The file a cluster's resolutions are written to.
pub(crate) const LOCK: &str = "cluster.lock";

/// The version of `cluster.lock` this crate writes and reads.
const VERSION: u32 = 5;

/// The line `cluster.lock` opens with.
const HEADER: &str = "# Written by `belmont`: the resolutions of cluster.toml.\n";

/// Each pin of a lock, by its input's name.
pub(crate) type Pins = BTreeMap<InputName, Pin>;

/// A cluster's resolutions: `cluster.lock`.
///
/// `FromStr` and `Display` read and write the TOML document; [`Lock::read`] reads a cluster
/// directory's. [`Manifest::lock`](crate::Manifest::lock) resolves and writes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Lock {
    pub(crate) cluster: Id<Cluster>,
    pub(crate) log: Id<Host>,
    pub(crate) relay: Option<RelayUrl>,
    pub(crate) pins: Pins,
}

/// An input's flake reference, resolved once to the reference nix locks it to, as `flake.lock`
/// holds an input's `original` and `locked`.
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
    pins: Pins,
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
    /// Reads the resolutions of the cluster at `dir`, its `cluster.lock`, or `None` when the
    /// cluster has none yet.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the file fails to read, and whatever [`Lock::from_str`] refuses.
    pub(crate) fn read(dir: impl AsRef<Path>) -> Result<Option<Self>> {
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
        } = toml::from_str(text).map_err(refused)?;
        Ok(Lock {
            cluster: cluster.id,
            log: cluster.log,
            relay: cluster.relay,
            pins,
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
            pins: self.pins.clone(),
        };
        let document = toml::to_string(&persisted).map_err(|_| fmt::Error)?;
        f.write_str(HEADER)?;
        f.write_str(&document)
    }
}

/// The name of an input, as a flake names its inputs: a letter, then letters, digits, `_` and
/// `-`. `[cluster]` names three, `nixpkgs`, `nix-darwin` and `belmont`, by their keys, and a
/// fragment names each of its own as `inputs.<name>`, which its modules read.
///
/// `FromStr` and `Display` read and write the name.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct InputName(String);

impl InputName {
    /// The nixpkgs every host builds from, which every declaration names.
    pub(crate) const NIXPKGS: &'static str = "nixpkgs";
    /// The nix-darwin that composes the darwin hosts, which a declaration with one names.
    pub(crate) const NIX_DARWIN: &'static str = "nix-darwin";
    /// The belmont that evaluates the declaration, which every declaration names.
    pub const BELMONT: &'static str = "belmont";

    /// Returns the name as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for InputName {
    type Err = Error;

    /// Parses an input's name.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] for text other than a letter followed by letters, digits, `_` and `-`.
    fn from_str(text: &str) -> Result<Self> {
        let mut characters = text.chars();
        let first = characters.next().is_some_and(|c| c.is_ascii_alphabetic());
        let rest = characters.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if first && rest {
            Ok(InputName(text.to_owned()))
        } else {
            Err(Error::value(
                "an input's name: a letter, then letters, digits, `_` and `-`",
                text,
            ))
        }
    }
}

impl fmt::Display for InputName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// The pins [`Manifest::lock`](crate::Manifest::lock) resolves again beside those
/// `cluster.lock` lacks, as `cargo update` takes them: every pin, or the pins it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    /// Every pin the declaration names.
    Every,
    /// The pins of the inputs named, none when the set is empty.
    Named(BTreeSet<InputName>),
}

impl Default for Update {
    /// Returns the update that resolves no pin `cluster.lock` holds.
    fn default() -> Self {
        Update::Named(BTreeSet::new())
    }
}

impl Update {
    /// Returns whether the update resolves the pin of `input` again.
    pub(crate) fn names(&self, input: &InputName) -> bool {
        match self {
            Update::Every => true,
            Update::Named(names) => names.contains(input),
        }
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
    use proptest::prelude::*;

    use super::*;

    fn id<L: identity::Level>() -> impl Strategy<Value = Id<L>> {
        any::<[u8; 32]>().prop_map(|bytes| hex_id(bytes).parse().expect("an id"))
    }

    // The id of the ed25519 key whose seed is `bytes`, through iroh's own text form.
    fn hex_id(bytes: [u8; 32]) -> String {
        identity::SecretKey::from_bytes(&bytes).public().to_string()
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
            proptest::option::of("https://[a-z]{1,12}\\.example\\.org"),
            proptest::collection::vec(pin(), 0..4),
        )
            .prop_map(|(cluster, log, relay, pins)| Lock {
                cluster,
                log,
                relay: relay.map(|relay| relay.parse().expect("a relay's URL")),
                pins: pins
                    .into_iter()
                    .enumerate()
                    .map(|(index, pin)| (format!("input-{index}").parse().expect("a name"), pin))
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
        for found in [0, 1, 2, 3, 4, 6] {
            let refusal = format!("version = {found}\n[cluster]\n")
                .parse::<Lock>()
                .expect_err("another version");
            assert!(
                matches!(refusal, Error::Version { found: f, expected: 5 } if f == found),
                "{refusal}"
            );
        }
    }

    #[test]
    fn input_name_is_a_flakes_input_name() {
        for text in ["nixpkgs", "nix-darwin", "alt", "home_manager2"] {
            let name: InputName = text.parse().expect(text);
            assert_eq!(name.to_string(), text);
        }
        for text in ["", "2nixpkgs", "-a", "a.b", "a b"] {
            let refusal = text.parse::<InputName>().expect_err(text);
            assert!(matches!(refusal, Error::Value { .. }), "{refusal}");
        }
    }

    #[test]
    fn document_refuses_what_its_grammar_does_not_name() {
        let lock = Lock {
            cluster: hex_id([1; 32]).parse().expect("an id"),
            log: hex_id([2; 32]).parse().expect("an id"),
            relay: None,
            pins: Pins::new(),
        };
        let text = lock.to_string();
        for edited in [
            text.replacen("version = 5", "version = 5\ndigest = \"x\"", 1),
            text.replacen("[cluster]", "[cluster]\nname = \"dev\"", 1),
            format!("{text}[pins.a]\nreference = \"github:a/b\"\n"),
            format!(
                "{text}[pins.a]\nreference = \"github:a/b\"\nlocked = \"github:a/b/c\"\nhash = \"x\"\n"
            ),
            format!(
                "{text}[pins.\"a.b\"]\nreference = \"github:a/b\"\nlocked = \"github:a/b/c\"\n"
            ),
        ] {
            let refusal = edited.parse::<Lock>().expect_err(&edited);
            assert!(matches!(refusal, Error::Toml { .. }), "{refusal}");
        }
    }
}
