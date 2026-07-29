//! `palm apply` — author the lock, validate it, converge the cloud, commit
//! exactly what was authored, and push: remote main is truth. apply never
//! builds; an image it needs and cannot find is refused by naming the
//! `palm build` to run. `update` lives here too — the same authoring under
//! a deliberately moved pin.

use std::path::Path;

use anyhow::{Context, Result, bail};
use protocol::lock::Placement;

use crate::resolve::Resolved;
use crate::seed::Seed;
use crate::{nix, repo, resolve, secrets};

pub fn run(seed: &Seed, cluster: &Path) -> Result<()> {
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
    converge_cloud(&resolved)?;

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

    let nixpkgs = nix::nixpkgs_pin(
        &root.join("clusters").join(&name),
        &manifest.cluster.nixpkgs,
    )?;
    let tree_pin = nix::pin_tree(&root)?;
    resolve::resolve(cluster, nixpkgs, tree_pin)
}

/// The cloud arm: upload the images the lock references, reconcile
/// instances against the label-filtered listing, delete orphans. The
/// provider implementation arrives in its own wave; until it lands, a
/// cluster declaring cloud hosts refuses here by naming them.
fn converge_cloud(resolved: &Resolved) -> Result<()> {
    let cloud: Vec<&str> = resolved
        .lock
        .hosts
        .iter()
        .filter(|(_, host)| matches!(host.placement, Placement::Cloud { .. }))
        .map(|(name, _)| name.as_str())
        .collect();
    if !cloud.is_empty() {
        bail!(
            "cloud converge: the provider arm arrives in its own wave — \
             hosts {} declare cloud placement",
            cloud.join(", ")
        );
    }
    Ok(())
}

/// `palm update` — refresh the cluster's nixpkgs pin to its branch's newest
/// revision and re-author the lock. The one verb that moves the pin.
pub fn update(cluster: &Path) -> Result<()> {
    let (root, name) = resolve::locate(cluster)?;
    let manifest_path = root.join("clusters").join(&name).join("cluster.toml");
    let text = std::fs::read_to_string(&manifest_path)
        .with_context(|| format!("reading {}", manifest_path.display()))?;
    let manifest = crate::manifest::Manifest::parse(&text)?;

    let nixpkgs = nix::resolve_nixpkgs(&manifest.cluster.nixpkgs)?;
    println!(
        "nixpkgs `{}` → {}",
        manifest.cluster.nixpkgs,
        repo::short(&nixpkgs.rev)
    );
    let tree_pin = nix::pin_tree(&root)?;
    let resolved = resolve::resolve(cluster, nixpkgs, tree_pin)?;
    resolved.commit()?;
    resolved.report();
    Ok(())
}
