//! [`FlakeRef`], a flake reference.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_with::SerializeDisplay;

use crate::command::{nix, run};
use crate::derivation::{Derivation, Output};
use crate::error::{Error, Result};
use crate::store_path::{STORE_DIR, StorePath};
use crate::tree::Tree;

/// The output of a derivation that locket evaluates.
const OUT: &str = "out";

/// A flake reference, as `github:NixOS/nixpkgs/nixos-unstable`.
///
/// `Display` and serde write the text.
#[derive(Debug, Clone, PartialEq, Eq, Hash, SerializeDisplay, Deserialize)]
#[serde(from = "String")]
pub struct FlakeRef(String);

impl FlakeRef {
    /// Locks the flake's inputs with `nix flake lock`, keeping each input the lock holds at its
    /// reference.
    ///
    /// # Errors
    ///
    /// [`Error::Io`](crate::Error::Io) or [`Error::Exit`](crate::Error::Exit) if nix fails.
    pub async fn lock(&self) -> Result<()> {
        run(nix().args(["flake", "lock"]).arg(&self.0), &[]).await?;
        Ok(())
    }

    /// Relocks `inputs` of the flake, or every input if `inputs` is empty, with
    /// `nix flake update`.
    ///
    /// # Errors
    ///
    /// [`Error::Io`](crate::Error::Io) or [`Error::Exit`](crate::Error::Exit) if nix fails, as it
    /// does for a name that is not an input of the flake.
    pub async fn update(&self, inputs: impl IntoIterator<Item = impl fmt::Display>) -> Result<()> {
        let mut command = nix();
        command.args(["flake", "update", "--flake", &self.0]);
        command.args(inputs.into_iter().map(|input| input.to_string()));
        run(&mut command, &[]).await?;
        Ok(())
    }

    /// Evaluates the derivation at `attribute` of the flake with `nix derivation show`.
    ///
    /// Evaluation is pure and refuses import-from-derivation, so it builds nothing. For a locked
    /// reference, such as a [`Tree`]'s, nix's evaluation cache answers a repeated evaluation.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] or [`Error::Exit`] if nix fails, [`Error::Json`] if nix prints other than
    /// derivations, and [`Error::Value`] if the attribute is not one derivation with an `out`
    /// output.
    pub async fn evaluate<T: Output>(&self, attribute: &str) -> Result<Derivation<T>> {
        let mut command = nix();
        command
            .args(["derivation", "show"])
            .args(["--option", "allow-import-from-derivation", "false"])
            .arg(format!("{self}#{attribute}"));
        let Shown { derivations } = run(&mut command, &[]).await?.json()?;
        let mut derivations = derivations.into_iter();
        let (Some((drv_path, shown)), None) = (derivations.next(), derivations.next()) else {
            return Err(Error::value("one derivation", attribute));
        };
        let out = shown
            .outputs
            .get(OUT)
            .ok_or_else(|| Error::value("an `out` output", attribute))?;
        Ok(Derivation::new(
            store_path(&drv_path)?,
            store_path(&out.path)?,
        ))
    }

    /// Returns `function`, a nix function, applied to the value at `attribute` of the flake, as
    /// `nix eval --json --apply` prints it.
    ///
    /// Evaluation is pure and refuses import-from-derivation; for a locked reference nix's
    /// evaluation cache answers a repeated evaluation.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] or [`Error::Exit`] if nix fails, and [`Error::Json`] if the value is not a
    /// `T`.
    pub async fn apply<T: DeserializeOwned>(&self, attribute: &str, function: &str) -> Result<T> {
        let mut command = nix();
        command
            .args(["eval", "--json"])
            .args(["--option", "allow-import-from-derivation", "false"])
            .arg(format!("{self}#{attribute}"))
            .args(["--apply", function]);
        run(&mut command, &[]).await?.json()
    }
}

/// Returns the store path `text` names, relative to the store or absolute.
fn store_path(text: &str) -> Result<StorePath> {
    Path::new(STORE_DIR).join(text).to_string_lossy().parse()
}

/// What `nix derivation show` prints: each derivation it evaluates, by its `.drv`'s name.
#[derive(Deserialize)]
struct Shown {
    derivations: BTreeMap<String, Described>,
}

/// One derivation of [`Shown`].
#[derive(Deserialize)]
struct Described {
    outputs: BTreeMap<String, Built>,
}

/// An output of [`Described`], by the name of its store path.
#[derive(Deserialize)]
struct Built {
    path: String,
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
