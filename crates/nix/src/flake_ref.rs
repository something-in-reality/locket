//! [`FlakeRef`]: the text nix resolves an input from, and the locking of a flake's inputs.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use serde::Deserialize;
use serde_with::SerializeDisplay;

use crate::command::{nix, run};
use crate::derivation::{Derivation, Output};
use crate::error::{Error, Result};
use crate::store_path::{STORE_DIR, StorePath};
use crate::tree::Tree;

/// The output of a derivation that belmont evaluates.
const OUT: &str = "out";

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

    /// Evaluates `attribute` of the flake the reference names, a derivation, with
    /// `nix derivation show`, and returns it, written into the store.
    ///
    /// Evaluation is pure and refuses import-from-derivation, so it builds nothing. A reference
    /// that locks the flake, as [`Tree`]'s does, has nix keep what it evaluates in its evaluation
    /// cache, so evaluating the attribute again answers from the cache.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] and [`Error::Exit`] when nix fails, [`Error::Json`] when it answers in
    /// another shape, and [`Error::Value`] when the answer holds other than one derivation with
    /// an `out` output.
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
}

/// Returns the store path `text` names, a base name below the store or an absolute path.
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
