//! `palm apply` — author the lock, validate it, converge the cloud, commit
//! exactly what was authored, and push: remote main is truth. apply never
//! builds; an image it needs and cannot find is refused by naming the
//! `palm build` to run. `update` lives here too — the same authoring under
//! a deliberately moved pin.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use builder::proc;
use protocol::lock::NixpkgsPin;

use crate::resolve::Resolved;
use crate::seed::Seed;
use crate::{cloud, repo, resolve, secrets};

pub fn run(seed: &Seed, cluster: &Path, images: &Path) -> Result<()> {
    let (root, name) = resolve::locate(cluster)?;

    // A dirty tree would let this ceremony commit bytes nobody reviewed;
    // everything below must be palm's own writes.
    let dirty = repo::changed_paths(&root)?;
    if !dirty.is_empty() {
        bail!(
            "the data repo has uncommitted changes ({}) — commit before apply",
            dirty.join(", ")
        );
    }

    let resolved = author(cluster)?;
    secrets::validate(seed, &resolved)?;
    cloud::converge(&resolved, images)?;

    resolved.commit()?;
    resolved.report();
    repo::commit_authored(&root, std::slice::from_ref(&resolved.path))?;

    // Remote main is truth: the push is what makes this apply the cluster's.
    // Off main the authored lock stays a local commit, said plainly.
    let branch = repo::current_branch(&root)?;
    if branch != "main" {
        bail!(
            "cluster `{name}` authored and committed on `{branch}` — \
             apply pushes remote main; merge, then re-run apply from main"
        );
    }
    repo::push(seed, &root)
}

/// Author the lock from the working tree: pins resolved, projection
/// rendered. Seedless — the seed enters only for what apply validates.
pub fn author(cluster: &Path) -> Result<Resolved> {
    let (root, name) = resolve::locate(cluster)?;
    let manifest_path = root.join("clusters").join(&name).join("cluster.toml");
    let text = std::fs::read_to_string(&manifest_path)
        .with_context(|| format!("reading {}", manifest_path.display()))?;
    let manifest = crate::manifest::Manifest::parse(&text)?;

    let nixpkgs = nixpkgs_pin(
        &root.join("clusters").join(&name),
        &manifest.cluster.nixpkgs,
    )?;
    let tree_pin = builder::store::pin_tree(&root)?;
    resolve::resolve(cluster, nixpkgs, tree_pin)
}

/// The nixpkgs pin `apply` authors under: the committed resolution while the
/// declared branch stands, a fresh one when it moves — so an apply never
/// silently advances the pin, and `palm update` is the verb that does. The
/// pin is read as the one node it is, not through the whole lock schema:
/// re-authoring is exactly when the rest of the lock may predate the
/// schema, and a grammar change must not advance the pin as a side effect.
fn nixpkgs_pin(cluster: &Path, branch: &str) -> Result<NixpkgsPin> {
    if let Ok(text) = std::fs::read_to_string(cluster.join("cluster.lock"))
        && let Ok(committed) = serde_json::from_str::<serde_json::Value>(&text)
        && let Ok(pin) = serde_json::from_value::<NixpkgsPin>(committed["nixpkgs"].clone())
        && pin.branch == branch
    {
        return Ok(pin);
    }
    resolve_nixpkgs(branch)
}

/// Resolve a nixpkgs branch to its pin — the one resolution that needs the
/// network, performed by `apply` when the branch moves and by `update` on
/// demand.
fn resolve_nixpkgs(branch: &str) -> Result<NixpkgsPin> {
    let out = proc::output(
        Command::new("nix")
            .args(["flake", "metadata", "--json"])
            .arg(format!("github:nixos/nixpkgs/{branch}")),
        "nix flake metadata",
    )?;
    let json: serde_json::Value =
        serde_json::from_slice(out.as_bytes()).context("parsing nix flake metadata output")?;
    let locked = &json["locked"];
    let field = |name: &str| {
        locked[name]
            .as_str()
            .map(str::to_owned)
            .with_context(|| format!("nix flake metadata reported no locked {name}"))
    };
    Ok(NixpkgsPin::github(
        branch.to_string(),
        field("rev")?,
        field("narHash")?,
    ))
}

/// `palm update` — refresh the cluster's nixpkgs pin to its branch's newest
/// revision and re-author the lock. The one verb that moves the pin.
pub fn update(cluster: &Path) -> Result<()> {
    let (root, name) = resolve::locate(cluster)?;
    let manifest_path = root.join("clusters").join(&name).join("cluster.toml");
    let text = std::fs::read_to_string(&manifest_path)
        .with_context(|| format!("reading {}", manifest_path.display()))?;
    let manifest = crate::manifest::Manifest::parse(&text)?;

    let nixpkgs = resolve_nixpkgs(&manifest.cluster.nixpkgs)?;
    println!(
        "nixpkgs `{}` → {}",
        manifest.cluster.nixpkgs,
        repo::short(&nixpkgs.rev)
    );
    let tree_pin = builder::store::pin_tree(&root)?;
    let resolved = resolve::resolve(cluster, nixpkgs, tree_pin)?;
    resolved.commit()?;
    resolved.report();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A committed lock that predates the current schema still carries its
    /// pin: the pin is one node, and a grammar change elsewhere in the lock
    /// must not advance it as a side effect of re-authoring.
    #[test]
    fn the_pin_survives_a_lock_schema_change() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("cluster.lock"),
            r#"{"cluster":"dev","nixpkgs":{"type":"github","owner":"nixos",
                "repo":"nixpkgs","branch":"nixos-unstable",
                "rev":"e4bae1bd10c9c57b2cf517953ab70060a828ee6f",
                "narHash":"sha256-Kell/SpJYVkHWMvnhqJz/8DqQg2b6PguxVWOuadbHCc="},
                "key-this-schema-never-had":{}}"#,
        )
        .unwrap();
        let pin = nixpkgs_pin(dir.path(), "nixos-unstable").unwrap();
        assert_eq!(pin.rev, "e4bae1bd10c9c57b2cf517953ab70060a828ee6f");
    }
}
