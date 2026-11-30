//! [`FlakeRef`]: the text nix resolves an input from, and the locking of a flake's inputs.

use std::fmt;

use serde::Deserialize;
use serde_with::SerializeDisplay;

use crate::command::{nix, run};
use crate::error::Result;
use crate::tree::Tree;

/// A flake reference: the text nix resolves an input from, as `github:NixOS/nixpkgs/nixos-unstable`.
///
/// `Display` and serde write the text.
#[derive(Debug, Clone, PartialEq, Eq, Hash, SerializeDisplay, Deserialize)]
#[serde(from = "String")]
pub struct FlakeRef(String);

impl FlakeRef {
    /// Locks each input of the flake the reference names that its `flake.lock` lacks or holds
    /// of another reference, and writes `flake.lock` beside its `flake.nix`, with
    /// `nix flake lock`. An input the lock holds is kept.
    ///
    /// # Errors
    ///
    /// [`Error::Io`](crate::Error::Io) and [`Error::Exit`](crate::Error::Exit) when nix fails.
    pub async fn lock(&self) -> Result<()> {
        run(nix().args(["flake", "lock"]).arg(&self.0), &[]).await?;
        Ok(())
    }

    /// Locks again the inputs `inputs` of the flake the reference names, or every input when
    /// `inputs` is empty, and writes `flake.lock`, with `nix flake update`.
    ///
    /// # Errors
    ///
    /// [`Error::Io`](crate::Error::Io) and [`Error::Exit`](crate::Error::Exit) when nix fails,
    /// as it does for a name that is none of the flake's inputs.
    pub async fn update(&self, inputs: impl IntoIterator<Item = impl fmt::Display>) -> Result<()> {
        let mut command = nix();
        command.args(["flake", "update", "--flake", &self.0]);
        command.args(inputs.into_iter().map(|input| input.to_string()));
        run(&mut command, &[]).await?;
        Ok(())
    }

    /// Returns the reference to the flake in the subdirectory `dir` of the tree this reference
    /// names, as nix's `dir` attribute states it.
    #[must_use]
    pub fn dir(&self, dir: &str) -> Self {
        let separator = if self.0.contains('?') { '&' } else { '?' };
        FlakeRef(format!("{}{separator}dir={dir}", self.0))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dir_is_an_attribute_of_the_reference() {
        let tree = FlakeRef::from(String::from("path:/nix/store/x-source?narHash=sha256-A="));
        assert_eq!(
            tree.dir("clusters/dev").to_string(),
            "path:/nix/store/x-source?narHash=sha256-A=&dir=clusters/dev"
        );
        let bare = FlakeRef::from(String::from("path:/infra"));
        assert_eq!(
            bare.dir("clusters/dev").to_string(),
            "path:/infra?dir=clusters/dev"
        );
    }
}
