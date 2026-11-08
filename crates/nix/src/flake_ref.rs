//! [`FlakeRef`]: the text nix resolves an input from, and the prefetch that fetches one.

use std::fmt;

use serde::Deserialize;
use serde_with::SerializeDisplay;

use crate::command::{nix, run};
use crate::error::Result;
use crate::prefetched::Prefetched;
use crate::tree::Tree;

/// A flake reference: the text nix resolves an input from, as `github:NixOS/nixpkgs/nixos-unstable`.
///
/// `Display` and serde write the text.
#[derive(Debug, Clone, PartialEq, Eq, Hash, SerializeDisplay, Deserialize)]
#[serde(from = "String")]
pub struct FlakeRef(String);

impl FlakeRef {
    /// Fetches the reference into the store with `nix flake prefetch`, and returns the tree and
    /// what the reference locked to.
    ///
    /// # Errors
    ///
    /// [`Error::Io`](crate::Error::Io) and [`Error::Exit`](crate::Error::Exit) when nix fails, and
    /// [`Error::Json`](crate::Error::Json) when it answers in another shape.
    pub async fn prefetch(&self) -> Result<Prefetched> {
        run(
            nix().args(["flake", "prefetch", "--json"]).arg(&self.0),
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
