//! `palm apply` — author the lock, validate it, commit exactly what was
//! authored, converge the cloud, and push: remote main is truth. `update`
//! lives here too — the same authoring under a deliberately moved pin.
//!
//! # The order, and why it is that order
//!
//! 1. **Refuse before mutate.** The branch and the tree are checked first,
//!    because an apply that cannot push is one that must not converge — and
//!    a dirty tree would let the ceremony commit bytes nobody reviewed.
//! 2. **Author, then validate.** Resolutions only: the pins, and each cloud
//!    host's image resolved off the disk `palm build` wrote.
//! 3. **Commit, then converge.** The lock reaches disk and git *before* the
//!    cloud leg, and that ordering is what breaks the first-apply circle: a
//!    cloud host is stood up from an image, `palm build` writes that image
//!    and validates against the committed lock, so the lock has to be truth
//!    on disk before an image can exist at all. The first apply of a new
//!    cloud host therefore commits its lock and then refuses the cloud leg
//!    by naming the `palm build` to run; the apply after it converges. Apply
//!    never builds, and it commits exactly what it authored — both hold.
//! 4. **Push last.** The push is what makes this apply the cluster's.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use builder::proc;
use protocol::Lock;
use protocol::lock::{Image, NixpkgsPin};

use crate::resolve::{Pins, Resolved};
use crate::seed::Seed;
use crate::{cloud, repo, resolve, secrets};

pub fn run(seed: &Seed, cluster: &Path, images: &Path) -> Result<()> {
    let (root, name) = resolve::locate(cluster)?;

    // Remote main is truth, so an apply that could not push is one that must
    // not converge: the refusal comes before anything irreversible.
    let branch = repo::current_branch(&root)?;
    if branch != "main" {
        bail!(
            "cluster `{name}` sits on `{branch}` — apply authors, converges and pushes \
             remote main; merge, then run apply from main"
        );
    }

    // A dirty tree would let this ceremony commit bytes nobody reviewed;
    // everything below must be palm's own writes.
    let dirty = repo::changed_paths(&root)?;
    if !dirty.is_empty() {
        bail!(
            "the data repo has uncommitted changes ({}) — commit before apply",
            dirty.join(", ")
        );
    }

    // The lock as it stood before this apply authored over it: dropping the
    // last cloud host still has to collect what that host left behind, and
    // the commit below is what stops the file saying so.
    let prior = committed(cluster).and_then(|text| Lock::parse(&text).ok());

    let resolved = author(cluster, images)?;
    secrets::validate(seed, &resolved)?;

    resolved.commit()?;
    resolved.report();
    repo::commit_authored(&root, std::slice::from_ref(&resolved.path))?;

    cloud::converge(&resolved, prior.as_ref(), images)?;

    repo::push(seed, &root)
}

/// Author the lock from the working tree: pins resolved, each cloud host's
/// image resolved off the disk `palm build` wrote, projection rendered.
/// Seedless — the seed enters only for what apply validates.
pub fn author(cluster: &Path, images: &Path) -> Result<Resolved> {
    let (root, name) = resolve::locate(cluster)?;
    let dir = root.join("clusters").join(&name);
    let manifest_path = dir.join("cluster.toml");
    let text = std::fs::read_to_string(&manifest_path)
        .with_context(|| format!("reading {}", manifest_path.display()))?;
    let manifest = crate::manifest::Manifest::parse(&text)?;

    let committed = committed(cluster);
    resolve::resolve(
        cluster,
        Pins {
            nixpkgs: nixpkgs_pin(committed.as_deref(), &manifest.cluster.nixpkgs)?,
            tree: builder::store::pin_tree(&root)?,
            images: cloud::resolutions(
                &name,
                &manifest,
                &committed_images(committed.as_deref()),
                images,
            )?,
        },
    )
}

/// The committed lock's text, if a lock has ever been authored.
fn committed(cluster: &Path) -> Option<String> {
    std::fs::read_to_string(cluster.join("cluster.lock")).ok()
}

/// The nixpkgs pin `apply` authors under: the committed resolution while the
/// declared branch stands, a fresh one when it moves — so an apply never
/// silently advances the pin, and `palm update` is the verb that does. The
/// pin is read as the one node it is, not through the whole lock schema:
/// re-authoring is exactly when the rest of the lock may predate the
/// schema, and a grammar change must not advance the pin as a side effect.
fn nixpkgs_pin(committed: Option<&str>, branch: &str) -> Result<NixpkgsPin> {
    if let Some(text) = committed
        && let Ok(committed) = serde_json::from_str::<serde_json::Value>(text)
        && let Ok(pin) = serde_json::from_value::<NixpkgsPin>(committed["nixpkgs"].clone())
        && pin.branch == branch
    {
        return Ok(pin);
    }
    resolve_nixpkgs(branch)
}

/// Each cloud host's committed image, read as the nodes they are for exactly
/// the reason the pin above is: a grammar change elsewhere in the lock must
/// not cost a host its image, because losing one plans a replacement of the
/// machine it names.
fn committed_images(committed: Option<&str>) -> BTreeMap<String, Image> {
    let Some(text) = committed else {
        return BTreeMap::new();
    };
    let Ok(lock) = serde_json::from_str::<serde_json::Value>(text) else {
        return BTreeMap::new();
    };
    let Some(hosts) = lock["hosts"].as_object() else {
        return BTreeMap::new();
    };
    hosts
        .iter()
        .filter_map(|(host, entry)| {
            serde_json::from_value::<Image>(entry["image"].clone())
                .ok()
                .map(|image| (host.clone(), image))
        })
        .collect()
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
/// revision and re-author the lock. The one verb that moves the pin, and the
/// one thing it moves: every other resolution the lock holds is carried
/// forward exactly as committed.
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
    let resolved = resolve::resolve(
        cluster,
        Pins {
            nixpkgs,
            tree: builder::store::pin_tree(&root)?,
            images: committed_images(committed(cluster).as_deref()),
        },
    )?;
    resolved.commit()?;
    resolved.report();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCK: &str = r#"{"cluster":"dev","nixpkgs":{"type":"github","owner":"nixos",
        "repo":"nixpkgs","branch":"nixos-unstable",
        "rev":"e4bae1bd10c9c57b2cf517953ab70060a828ee6f",
        "narHash":"sha256-Kell/SpJYVkHWMvnhqJz/8DqQg2b6PguxVWOuadbHCc="},
        "hosts":{
          "dev-3":{"placement":"metal"},
          "cloud-1":{"placement":{"cloud":"gcp"},
                     "image":{"name":"belmont-dev-cloud-1-9f86d081884c7d65","size-gb":3}}},
        "key-this-schema-never-had":{}}"#;

    /// A committed lock that predates the current schema still carries its
    /// pin: the pin is one node, and a grammar change elsewhere in the lock
    /// must not advance it as a side effect of re-authoring.
    #[test]
    fn the_pin_survives_a_lock_schema_change() {
        let pin = nixpkgs_pin(Some(LOCK), "nixos-unstable").unwrap();
        assert_eq!(pin.rev, "e4bae1bd10c9c57b2cf517953ab70060a828ee6f");
    }

    /// And so does each cloud host's image, for the same reason and a louder
    /// consequence: an image dropped on re-authoring is a machine replaced.
    #[test]
    fn a_cloud_hosts_image_survives_a_lock_schema_change() {
        let images = committed_images(Some(LOCK));
        assert_eq!(images.len(), 1, "a metal host names no image");
        assert_eq!(
            images["cloud-1"],
            Image {
                name: "belmont-dev-cloud-1-9f86d081884c7d65".into(),
                size_gb: 3,
            }
        );
        assert!(committed_images(None).is_empty());
    }
}
