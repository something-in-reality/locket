//! The nix edge: the expressions build ships, materialised where nix reads
//! them, and the one call that realises an attribute. Nix's stdout carries
//! the store paths it printed and nothing else is read from it; a failure
//! rides out as nix's own words.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use lock::{Nixpkgs, spec::Fetch};
use protocol::Layout;
use serde_json::Value;

use crate::Artifact;

/// The expressions, embedded in the binary. They import one another by
/// relative path, so an invocation writes them out together.
const EXPRESSIONS: [(&str, &str); 5] = [
    ("boot.nix", include_str!("../nix/boot.nix")),
    ("compose.nix", include_str!("../nix/compose.nix")),
    ("generic.nix", include_str!("../nix/generic.nix")),
    ("pool.nix", include_str!("../nix/pool.nix")),
    ("route.nix", include_str!("../nix/route.nix")),
];

/// The expressions on disk, for the length of one invocation.
pub(crate) struct Expressions(tempfile::TempDir);

impl Expressions {
    /// Write the embedded expressions out.
    pub(crate) fn open() -> Result<Self> {
        let dir = tempfile::tempdir().context("a directory for the nix expressions")?;
        for (name, source) in EXPRESSIONS {
            std::fs::write(dir.path().join(name), source)
                .with_context(|| format!("writing the expression {name}"))?;
        }
        Ok(Expressions(dir))
    }

    /// The path an expression is imported by.
    pub(crate) fn at(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    /// Write `args` beside the expressions and answer the path they read it
    /// from. Every argument travels in this one document rather than as
    /// interpolated text, so nothing an argument holds can be read as nix
    /// syntax.
    pub(crate) fn document(&self, name: &str, args: &Value) -> Result<PathBuf> {
        let path = self.at(name);
        let json = serde_json::to_vec(args).context("rendering the arguments")?;
        std::fs::write(&path, json).with_context(|| format!("writing the argument {name}"))?;
        Ok(path)
    }
}

/// The belmont the composition evaluates from. `BELMONT_FLAKE` is the flake
/// ref this binary was built with — a release build pins the revision into it
/// and a builder host carries it in the daemon's environment. Absent, the
/// workspace answers as a git flake, so a development build composes from the
/// tree it was compiled in and the source filter is git's.
pub(crate) fn belmont() -> String {
    let Some(flake) = option_env!("BELMONT_FLAKE")
        .map(str::to_owned)
        .or_else(|| std::env::var("BELMONT_FLAKE").ok())
    else {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("the build crate sits in the workspace root");
        return format!("git+file://{}", workspace.display());
    };
    // A bare path is a flake ref under the `path:` scheme; anything else is
    // already one.
    if flake.starts_with('/') {
        format!("path:{flake}")
    } else {
        flake
    }
}

/// The declared disk layout as the expressions read it. protocol owns the one
/// copy, and both the pool the system mounts and the disk assembly writes are
/// shaped by it.
pub(crate) fn layout() -> Result<Value> {
    serde_json::to_value(Layout::declared()).context("rendering the layout")
}

/// The lock's nixpkgs pin as the `fetchTree` node nix resolves it through —
/// the same node the spec renders, so the generic system and a host's system
/// fetch one nixpkgs.
pub(crate) fn nixpkgs(pin: &Nixpkgs) -> Result<Value> {
    serde_json::to_value(Fetch {
        kind: "github",
        owner: "nixos",
        repo: "nixpkgs",
        rev: &pin.rev,
        nar_hash: &pin.hash,
    })
    .context("rendering the nixpkgs pin")
}

/// Realise `expr` and answer the artifact nix printed. `--impure` because the
/// expression reads the data repo and the belmont flake by path; `--no-link`
/// because nothing here is a garbage-collection root — the builder roots what
/// it holds.
pub(crate) async fn realise(expr: &str) -> Result<Artifact> {
    let out = proc::Command::new("nix")
        .args([
            "build",
            "--no-link",
            "--print-out-paths",
            "--impure",
            "--expr",
        ])
        .arg(expr)
        .output()
        .await?;
    let printed = String::from_utf8(out).context("nix printed a path that is not UTF-8")?;
    let mut paths = printed.split_whitespace();
    match (paths.next(), paths.next()) {
        (Some(path), None) => Ok(Artifact::realised(PathBuf::from(path))),
        _ => bail!(
            "nix realised {} paths for one attribute; a build answers with exactly one — check \
             the belmont revision the lock pins",
            printed.split_whitespace().count()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every expression the composition imports is carried in the binary, and
    /// a materialised set is the set they import one another by.
    #[test]
    fn the_expressions_travel_in_the_binary() {
        let expressions = Expressions::open().unwrap();
        for (name, source) in EXPRESSIONS {
            assert_eq!(
                std::fs::read_to_string(expressions.at(name)).unwrap(),
                source
            );
        }
        assert!(expressions.at("compose.nix").is_file());
    }

    /// The layout nix reads is protocol's declared one, in repart's own key
    /// spellings — the pool module matches its partitions by `Label`.
    #[test]
    fn the_layout_reaches_nix_as_repart_sections() {
        let rendered = layout().unwrap();
        assert_eq!(rendered["partitions"]["10-esp"]["Label"], "esp");
        assert_eq!(rendered["partitions"]["20-pool"]["Format"], "ext4");
    }

    /// The pin reaches nix as a fetchTree node, which verifies the hash
    /// against what it fetches.
    #[test]
    fn the_nixpkgs_pin_reaches_nix_as_a_fetch_node() {
        let pin = Nixpkgs {
            rev: "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".parse().unwrap(),
            hash: "sha256-Kell/SpJYVkHWMvnhqJz/8DqQg2b6PguxVWOuadbHCc=".into(),
        };
        let node = nixpkgs(&pin).unwrap();
        assert_eq!(node["type"], "github");
        assert_eq!(node["owner"], "nixos");
        assert_eq!(node["repo"], "nixpkgs");
        assert_eq!(node["rev"], pin.rev.as_str());
        assert_eq!(node["narHash"], pin.hash);
    }

    /// A flake ref reaches nix as one: a store path takes the scheme it
    /// means, and a development build names the workspace it was compiled in.
    #[test]
    fn the_belmont_source_is_a_flake_ref() {
        let flake = belmont();
        assert!(
            flake.starts_with("path:/") || flake.starts_with("git+file://") || flake.contains(':'),
            "{flake}"
        );
    }
}
