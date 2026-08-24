//! One selection of one root, as the tree walks to it: the modules nix
//! imports, the packages it resolves by name, the files it places, and the
//! hash of everything it holds.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::tree::{Root, RootName, Tree};
use protocol::Hash;

/// Every selection a build walks, by the root that names it: what a lock
/// splits into its three tables.
pub(crate) type Selections = BTreeMap<Root, BTreeMap<RootName, Selection>>;

/// One selection of one root, walked.
///
/// What nix imports, what it resolves by name, what it places, and the hash of
/// everything the selection holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    /// The content hash over every file the selection holds.
    pub hash: Hash,
    /// The selection's `.nix` fragments, tree-relative. A leaf is its
    /// directory: `import` resolves the `default.nix`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<String>,
    /// The leaf-convention package names, `pkgs.<name>` for each. Under
    /// `features/` alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<String>,
    /// The files the selection places, in walk order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<Placement>,
}

/// One placed file: the bytes in the tree, and where the tree says they go.
///
/// A home destination is resolved onto the carrying users at composition;
/// ownership and mode derive from the same tree position.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Placement {
    /// The file's path in the data repo.
    pub src: String,
    /// Where the tree says the bytes go, before a `~` is expanded onto the
    /// users that carry it.
    pub destination: Destination,
    /// A sealed file: its `src` bytes are sealed in the closure, and
    /// activation opens them into tmpfs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
}

/// A placement's destination, one case per placement tree.
///
/// Below each carrying user's home (`~/<path>`), or at an absolute path
/// (`/<path>`).
///
/// Serialized as the string the grammar writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Destination {
    /// `~/<path>`: resolved onto every user that carries the placement.
    Home(String),
    /// `/<path>`: one absolute path, owned by root.
    Absolute(String),
}

impl Destination {
    /// Returns the placement tree the destination came from.
    pub(crate) fn tree(&self) -> Tree {
        match self {
            Destination::Home(_) => Tree::Home,
            Destination::Absolute(_) => Tree::Root,
        }
    }
}

impl TryFrom<String> for Destination {
    type Error = Error;

    /// # Errors
    ///
    /// [`Error::Value`] when the text is neither a home nor an absolute path.
    fn try_from(text: String) -> Result<Self> {
        if let Some(sub) = text.strip_prefix("~/") {
            Ok(Destination::Home(sub.to_string()))
        } else if let Some(sub) = text.strip_prefix('/') {
            Ok(Destination::Absolute(sub.to_string()))
        } else {
            Err(Error::Value {
                expected: "a home path (`~/<path>`) or an absolute path (`/<path>`)",
                found: text,
            })
        }
    }
}

impl std::str::FromStr for Destination {
    type Err = Error;

    /// # Errors
    ///
    /// [`Error::Value`] when the text is neither a home nor an absolute path.
    fn from_str(s: &str) -> Result<Self> {
        Destination::try_from(s.to_owned())
    }
}

impl From<Destination> for String {
    fn from(destination: Destination) -> String {
        destination.to_string()
    }
}

impl fmt::Display for Destination {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Destination::Home(sub) => write!(f, "~/{sub}"),
            Destination::Absolute(sub) => write!(f, "/{sub}"),
        }
    }
}
