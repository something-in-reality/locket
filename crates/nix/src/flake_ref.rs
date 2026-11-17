//! [`FlakeRef`]: the text nix resolves an input from, and the resolution that locks one.

use std::fmt;

use serde::Deserialize;
use serde_with::SerializeDisplay;

use crate::command::{nix, run};
use crate::error::Result;
use crate::metadata::Metadata;
use crate::tree::Tree;

/// A flake reference: the text nix resolves an input from, as `github:NixOS/nixpkgs/nixos-unstable`.
///
/// `Display` and serde write the text.
#[derive(Debug, Clone, PartialEq, Eq, Hash, SerializeDisplay, Deserialize)]
#[serde(from = "String")]
pub struct FlakeRef(String);

impl FlakeRef {
    /// Resolves the reference with `nix flake metadata`, which fetches its tree into the store, and
    /// returns the tree and the reference nix locks it to.
    ///
    /// # Errors
    ///
    /// [`Error::Io`](crate::Error::Io) and [`Error::Exit`](crate::Error::Exit) when nix fails, and
    /// [`Error::Json`](crate::Error::Json) when it answers in another shape.
    pub async fn metadata(&self) -> Result<Metadata> {
        run(
            nix().args(["flake", "metadata", "--json"]).arg(&self.0),
            &[],
        )
        .await?
        .json()
    }
}

impl From<String> for FlakeRef {
    fn from(text: String) -> Self {
        FlakeRef(text)
    }
}

impl From<&Tree> for FlakeRef {
    /// Returns the `path` reference locked to the tree: `path:<store path>?narHash=<hash>`.
    fn from(tree: &Tree) -> Self {
        FlakeRef(format!(
            "path:{}?narHash={}",
            tree.store_path(),
            tree.nar_hash()
        ))
    }
}

impl fmt::Display for FlakeRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
