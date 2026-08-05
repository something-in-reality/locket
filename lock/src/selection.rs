//! One selection of one root, as the tree walks to it: the modules nix
//! imports, the packages it resolves by name, the files it places, and the
//! hash of everything it holds.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::Hash;
use crate::tree::{Root, RootName};

/// Every selection a build walks, by the root that names it — what a lock
/// splits into its three tables.
pub(crate) type Selections = BTreeMap<Root, BTreeMap<RootName, Selection>>;

/// One selection of one root, walked: what nix imports, what it resolves by
/// name, what it places, and the hash of everything the selection holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub hash: Hash,
    /// The selection's `.nix` fragments, tree-relative. A leaf is its
    /// directory: `import` resolves the `default.nix`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<String>,
    /// The leaf-convention package names — `pkgs.<name>` for each. Under
    /// `features/` alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<Placement>,
}

/// One placed file: the bytes in the tree, and where the tree says they go.
/// `~` is the carrying user's home, resolved at composition from the host's
/// `users`. Ownership and mode derive from the same tree position.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Placement {
    pub src: String,
    pub path: String,
    /// A sealed file: its `src` bytes are age-sealed in the closure, and
    /// activation opens them into tmpfs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
}
