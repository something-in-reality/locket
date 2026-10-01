//! nix: the boundary to the nix command.
//!
//! Each verb runs `nix`, takes and returns typed values, and follows nix's structured log onto
//! `tracing`: every activity is a span under its parent, and every result and message an event.
//!
//! - [`add`] puts a directory into the store as a [`Tree`], pinned by its NAR hash.
//! - [`evaluate`] instantiates an [`Expression`] and returns the [`Derivation`] it names, with the
//!   store path its output builds, without building it.
//! - [`build`] realises a derivation's output under a garbage collector root.
//! - [`closure`] returns every store path a path refers to.
//! - [`prefetch`] fetches a [`FlakeRef`] into the store.
//!
//! # Examples
//!
//! Build a derivation only when its output differs from the one deployed:
//!
//! ```no_run
//! use std::path::Path;
//!
//! use nix::{Expression, StorePath};
//!
//! # async fn deploy(deployed: Option<StorePath>) -> nix::Result<()> {
//! let expression = Expression::new(
//!     r#"{ name }: derivation { inherit name; system = "aarch64-linux"; builder = "/bin/sh"; }"#,
//! )
//! .argstr("name", "hello");
//! let derivation = nix::evaluate(&expression).await?;
//! if deployed.as_ref() != Some(&derivation.out) {
//!     nix::build(&derivation, Path::new("result")).await?;
//! }
//! # Ok(())
//! # }
//! ```

mod command;
mod error;
mod hash;
mod log;
mod store;
mod system;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt;
use std::path::Path;

use serde::Deserialize;

pub use error::{Error, Result};
pub use hash::NarHash;
pub use store::{Digest, StorePath};
pub use system::System;

/// A flake reference: the text nix resolves an input from, as `github:NixOS/nixpkgs/nixos-unstable`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FlakeRef(String);

impl From<String> for FlakeRef {
    fn from(text: String) -> Self {
        FlakeRef(text)
    }
}

impl From<&Tree> for FlakeRef {
    /// Returns the `path` reference locked to the tree: `path:<store path>?narHash=<hash>`.
    fn from(tree: &Tree) -> Self {
        FlakeRef(format!("path:{}?narHash={}", tree.path, tree.nar_hash))
    }
}

impl fmt::Display for FlakeRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A tree in the store and the NAR hash that pins it, as `fetchTree` locks a `path` input.
///
/// [`FlakeRef::from`] gives the reference pure evaluation reads it under.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Tree {
    /// Where the tree is.
    pub path: StorePath,
    /// The NAR hash of its contents.
    pub nar_hash: NarHash,
}

/// What `nix flake prefetch` answers: the tree it fetched, and the revision a git reference locked
/// to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prefetched {
    /// The tree.
    pub tree: Tree,
    /// The revision, in 40 hex characters, for a reference to a git repository.
    pub revision: Option<String>,
}

impl<'de> Deserialize<'de> for Prefetched {
    /// Reads `{ storePath, hash, locked: { rev } }`.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Printed {
            store_path: StorePath,
            hash: NarHash,
            locked: Locked,
        }

        #[derive(Deserialize)]
        struct Locked {
            rev: Option<String>,
        }

        let Printed {
            store_path,
            hash,
            locked,
        } = Printed::deserialize(deserializer)?;
        Ok(Prefetched {
            tree: Tree {
                path: store_path,
                nar_hash: hash,
            },
            revision: locked.rev,
        })
    }
}

/// A nix expression and the arguments nix calls it with, as `nix build --expr` takes them.
///
/// Arguments carry data, so nothing they hold is read as nix syntax.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expression {
    args: Vec<OsString>,
}

impl Expression {
    /// Returns the expression `text`, with no arguments.
    #[must_use]
    pub fn new(text: &str) -> Self {
        Expression {
            args: vec!["--expr".into(), text.into()],
        }
    }

    /// Passes `value` as the string argument `name`, as `--argstr` does.
    #[must_use]
    pub fn argstr(mut self, name: &str, value: impl fmt::Display) -> Self {
        self.args
            .extend(["--argstr".into(), name.into(), value.to_string().into()]);
        self
    }

    /// Passes the contents of the file at `path` as the string argument `name`, as
    /// `--arg-from-file` does.
    #[must_use]
    pub fn arg_from_file(mut self, name: &str, path: &Path) -> Self {
        self.args
            .extend(["--arg-from-file".into(), name.into(), path.into()]);
        self
    }
}

/// A derivation by its `.drv` file, and the store path its `out` output builds.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Derivation {
    /// The `.drv` file.
    pub path: StorePath,
    /// The store path of the `out` output.
    pub out: StorePath,
}

impl<'de> Deserialize<'de> for Derivation {
    /// Reads one entry of what `nix build --json` prints: `{ drvPath, outputs: { out } }`.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Printed {
            drv_path: StorePath,
            outputs: Outputs,
        }

        #[derive(Deserialize)]
        struct Outputs {
            out: StorePath,
        }

        let Printed { drv_path, outputs } = Printed::deserialize(deserializer)?;
        Ok(Derivation {
            path: drv_path,
            out: outputs.out,
        })
    }
}

/// Adds the directory `dir` to the store, named `source`, and returns it with its NAR hash.
///
/// The store path is the one nix's own fetch of the same tree gives.
///
/// # Errors
///
/// [`Error::Io`] and [`Error::Nix`] when nix fails, and [`Error::Json`] and [`Error::Value`] when
/// it answers something else.
pub async fn add(dir: &Path) -> Result<Tree> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Info {
        nar_hash: NarHash,
    }

    let added = command::run([
        "store".as_ref(),
        "add".as_ref(),
        "--mode".as_ref(),
        "nar".as_ref(),
        "--name".as_ref(),
        "source".as_ref(),
        dir.as_os_str(),
    ])
    .await?;
    let path: StorePath = added.text().trim_end().parse()?;
    let infos: BTreeMap<StorePath, Info> = command::run([
        "path-info",
        "--json",
        "--json-format",
        "1",
        &path.to_string(),
    ])
    .await?
    .json()?;
    let nar_hash = infos
        .get(&path)
        .map(|info| info.nar_hash)
        .ok_or_else(|| Error::value("the info of the path added", path.to_string()))?;
    Ok(Tree { path, nar_hash })
}

/// Evaluates `expression` and returns the derivation it names, without building it.
///
/// Evaluation writes the derivation into the store, where [`build`] realises it.
///
/// # Errors
///
/// [`Error::Io`] and [`Error::Nix`] when nix fails, and [`Error::Json`] when it answers something
/// else.
pub async fn evaluate(expression: &Expression) -> Result<Derivation> {
    let flags = ["build", "--dry-run", "--json"].map(OsString::from);
    let [derivation]: [Derivation; 1] = command::run(flags.iter().chain(&expression.args))
        .await?
        .json()?;
    Ok(derivation)
}

/// Builds `derivation`'s `out` output, linked at `root` so the garbage collector keeps it, and
/// returns its store path.
///
/// # Errors
///
/// [`Error::Io`] and [`Error::Nix`] when nix fails, and [`Error::Value`] when it prints something
/// other than the store path.
pub async fn build(derivation: &Derivation, root: &Path) -> Result<StorePath> {
    let installable = format!("{}^out", derivation.path);
    command::run([
        "build".as_ref(),
        "--print-out-paths".as_ref(),
        "--out-link".as_ref(),
        root.as_os_str(),
        installable.as_ref(),
    ])
    .await?
    .text()
    .trim_end()
    .parse()
}

/// Returns the closure of `path`: every store path it refers to, directly or through others, and
/// `path` itself.
///
/// # Errors
///
/// [`Error::Io`] and [`Error::Nix`] when nix fails, including when `path` is not in the store, and
/// [`Error::Value`] when it prints something other than store paths.
pub async fn closure(path: &StorePath) -> Result<BTreeSet<StorePath>> {
    command::run(["path-info", "--recursive", &path.to_string()])
        .await?
        .text()
        .lines()
        .map(str::parse)
        .collect()
}

/// Fetches `flake` into the store and returns the tree and the revision it locked to.
///
/// # Errors
///
/// [`Error::Io`] and [`Error::Nix`] when nix fails, and [`Error::Json`] when it answers something
/// else.
pub async fn prefetch(flake: &FlakeRef) -> Result<Prefetched> {
    command::run(["flake", "prefetch", "--json", &flake.to_string()])
        .await?
        .json()
}

#[cfg(test)]
mod tests {
    use super::*;

    // `nix build --dry-run --json` and `nix flake prefetch --json`, as Nix 2.34.8 printed them.
    #[test]
    fn printed_documents_read_as_nix_prints_them() {
        let [derivation]: [Derivation; 1] = serde_json::from_str(
            r#"[{"drvPath":"/nix/store/b3s8qmvd4k3vlz511mamyhg990f79a7r-x.drv","outputs":{"out":"/nix/store/zqgvfpg5w772fqfsg5sglkfdrzkpzx07-x"}}]"#,
        )
        .expect("the document");
        assert_eq!(
            derivation.path.to_string(),
            "/nix/store/b3s8qmvd4k3vlz511mamyhg990f79a7r-x.drv"
        );
        assert_eq!(
            derivation.out.to_string(),
            "/nix/store/zqgvfpg5w772fqfsg5sglkfdrzkpzx07-x"
        );
        let prefetched: Prefetched = serde_json::from_str(
            r#"{"hash":"sha256-Vy1rq5AaRuLzOxct8nz4T6wlgyUR7zLU309k9mBC768=","locked":{"lastModified":1681028828,"owner":"nix-systems","repo":"default","rev":"da67096a3b9bf56a91d16901293e51ba5b49a27e","type":"github"},"original":{"owner":"nix-systems","repo":"default","type":"github"},"storePath":"/nix/store/yj1wxm9hh8610iyzqnz75kvs6xl8j3my-source"}"#,
        )
        .expect("the document");
        assert_eq!(
            FlakeRef::from(&prefetched.tree).to_string(),
            "path:/nix/store/yj1wxm9hh8610iyzqnz75kvs6xl8j3my-source?narHash=sha256-Vy1rq5AaRuLzOxct8nz4T6wlgyUR7zLU309k9mBC768="
        );
        assert_eq!(
            prefetched.revision.as_deref(),
            Some("da67096a3b9bf56a91d16901293e51ba5b49a27e")
        );
    }
}
