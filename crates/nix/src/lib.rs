//! nix: the boundary to the nix command.
//!
//! Each operation runs `nix` from a typed value, returns a typed value, and follows nix's
//! structured log onto `tracing`: every activity is a span under its parent, and every result and
//! message an event.
//!
//! - [`Tree::add`] puts a directory into the store, pinned by its NAR hash.
//! - [`Expression::evaluate`] evaluates an attribute of an expression to the [`Derivation`] it
//!   names, with the store path its output builds.
//! - [`Derivation::build`] realises that output, linked so the garbage collector keeps it.
//! - [`StorePath::closure`] returns every store path a path refers to.
//! - [`FlakeRef::prefetch`] fetches a reference into the store.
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
//! let derivation = Expression::new(
//!     r#"{ name }: { hello = derivation { inherit name; system = "aarch64-linux"; builder = "/bin/sh"; }; }"#,
//! )
//! .argstr("name", "hello")
//! .evaluate("hello")
//! .await?;
//! if deployed.as_ref() != Some(&derivation.out) {
//!     derivation.build(Path::new("result")).await?;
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

use serde::{Deserialize, Serialize, Serializer};

use crate::command::{nix, run};

pub use error::{Error, Result};
pub use hash::NarHash;
pub use store::{Digest, StorePath};
pub use system::System;

/// The function `nix eval` applies to a derivation: its `.drv` and its output path. `--json`
/// prints a set holding `outPath` as that path, so the keys are `path` and `out`.
const DERIVATION: &str = "derivation: { path = derivation.drvPath; out = derivation.outPath; }";

/// A flake reference: the text nix resolves an input from, as `github:NixOS/nixpkgs/nixos-unstable`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FlakeRef(String);

impl FlakeRef {
    /// Fetches the reference into the store and returns what nix answers for it.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] and [`Error::Exit`] when nix fails, and [`Error::Json`] when it answers in
    /// another shape.
    pub async fn prefetch(&self) -> Result<Prefetched> {
        run(nix().args(["flake", "prefetch", "--json"]).arg(&self.0))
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
        FlakeRef(format!("path:{}?narHash={}", tree.path, tree.nar_hash))
    }
}

impl fmt::Display for FlakeRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for FlakeRef {
    /// Writes the reference's text.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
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

impl Tree {
    /// Adds the directory `dir` to the store, named `source`, and returns it with its NAR hash.
    ///
    /// The store path is the one nix's own fetch of the same tree gives.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] and [`Error::Exit`] when nix fails, and [`Error::Json`] and [`Error::Value`]
    /// when it answers in another shape.
    pub async fn add(dir: &Path) -> Result<Tree> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Info {
            nar_hash: NarHash,
        }

        let added = run(nix()
            .args(["store", "add", "--mode", "nar", "--name", "source"])
            .arg(dir))
        .await?;
        let path: StorePath = added.text().trim_end().parse()?;
        let infos: BTreeMap<StorePath, Info> = run(nix()
            .args(["path-info", "--json", "--json-format", "1"])
            .arg(path.to_string()))
        .await?
        .json()?;
        let nar_hash = infos
            .get(&path)
            .map(|info| info.nar_hash)
            .ok_or_else(|| Error::value("the info of the path added", path.to_string()))?;
        Ok(Tree { path, nar_hash })
    }
}

/// What `nix flake prefetch --json` answers: the store path, the NAR hash, and what the reference
/// locked to.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Prefetched {
    /// Where the tree landed.
    pub store_path: StorePath,
    /// The NAR hash of the tree.
    pub hash: NarHash,
    /// What the reference locked to.
    pub locked: Locked,
}

/// The locked half of a prefetch.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Locked {
    /// The revision, in 40 hex characters, for a reference to a git repository.
    pub rev: Option<String>,
}

/// A nix expression and the arguments nix calls it with, as `nix eval --expr` takes them.
///
/// Arguments carry data: nix receives each as a string value.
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

    /// Calls the expression with its arguments, evaluates its attribute `attribute`, a
    /// derivation, and returns it, written into the store and unbuilt.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] and [`Error::Exit`] when nix fails, and [`Error::Json`] when it answers in
    /// another shape.
    pub async fn evaluate(&self, attribute: &str) -> Result<Derivation> {
        run(nix()
            .args(["eval", "--json"])
            .args(&self.args)
            .arg(attribute)
            .args(["--apply", DERIVATION]))
        .await?
        .json()
    }
}

/// A derivation by its `.drv` file, and the store path its `out` output builds.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize)]
pub struct Derivation {
    /// The `.drv` file.
    pub path: StorePath,
    /// The store path of the `out` output.
    pub out: StorePath,
}

impl Derivation {
    /// Builds the `out` output, links it at `out_link` so the garbage collector keeps it, and
    /// returns its store path.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] and [`Error::Exit`] when nix fails, and [`Error::Value`] when it prints
    /// something other than the store path.
    pub async fn build(&self, out_link: &Path) -> Result<StorePath> {
        run(nix()
            .args(["build", "--print-out-paths", "--out-link"])
            .arg(out_link)
            .arg(format!("{}^out", self.path)))
        .await?
        .text()
        .trim_end()
        .parse()
    }
}

impl StorePath {
    /// Returns the closure of the path: every store path it refers to, directly or through
    /// others, and itself.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] and [`Error::Exit`] when nix fails, including when the path is absent from
    /// the store, and [`Error::Value`] when it prints something other than store paths.
    pub async fn closure(&self) -> Result<BTreeSet<StorePath>> {
        run(nix()
            .args(["path-info", "--recursive"])
            .arg(self.to_string()))
        .await?
        .text()
        .lines()
        .map(str::parse)
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // `nix eval --json --apply` of the function above and `nix flake prefetch --json`, as Nix
    // 2.34.8 printed them.
    #[test]
    fn printed_documents_read_as_nix_prints_them() {
        let derivation: Derivation = serde_json::from_str(
            r#"{"out":"/nix/store/il79s8ys8ajwkv27a4an2q9qmn8d27kn-evalprobe2-probe-doc","path":"/nix/store/58v7xn9ywcikdi16z5fyi9m0rjyzyak1-evalprobe2-probe-doc.drv"}"#,
        )
        .expect("the document");
        assert_eq!(
            derivation.path.to_string(),
            "/nix/store/58v7xn9ywcikdi16z5fyi9m0rjyzyak1-evalprobe2-probe-doc.drv"
        );
        let prefetched: Prefetched = serde_json::from_str(
            r#"{"hash":"sha256-Vy1rq5AaRuLzOxct8nz4T6wlgyUR7zLU309k9mBC768=","locked":{"lastModified":1681028828,"owner":"nix-systems","repo":"default","rev":"da67096a3b9bf56a91d16901293e51ba5b49a27e","type":"github"},"original":{"owner":"nix-systems","repo":"default","type":"github"},"storePath":"/nix/store/yj1wxm9hh8610iyzqnz75kvs6xl8j3my-source"}"#,
        )
        .expect("the document");
        let tree = Tree {
            path: prefetched.store_path,
            nar_hash: prefetched.hash,
        };
        assert_eq!(
            FlakeRef::from(&tree).to_string(),
            "path:/nix/store/yj1wxm9hh8610iyzqnz75kvs6xl8j3my-source?narHash=sha256-Vy1rq5AaRuLzOxct8nz4T6wlgyUR7zLU309k9mBC768="
        );
        assert_eq!(
            prefetched.locked.rev.as_deref(),
            Some("da67096a3b9bf56a91d16901293e51ba5b49a27e")
        );
    }
}
