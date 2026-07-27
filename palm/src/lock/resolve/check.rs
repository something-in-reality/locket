//! Seedless validation for the lock-clean invariant.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::lock::manifest::{HostName, Manifest};

use super::locate;

/// Every declared feature — the shared features prepended to each host's — has
/// a directory under `features/`. Seedless, so `check` and a git hook can hold
/// the lock-clean invariant without deriving identities.
pub(super) fn check_feature_dirs(root: &Path, manifest: &Manifest) -> Result<()> {
    for (host, decl) in &manifest.nixos.hosts {
        for f in manifest.nixos.features.iter().chain(&decl.features) {
            if !root.join("features").join(f.as_str()).is_dir() {
                bail!("host `{host}` declares feature `{f}` but features/{f}/ does not exist");
            }
        }
    }
    Ok(())
}

/// Seedless validation for the lock-clean invariant: the manifest parses and
/// validates, every declared feature dir exists, and the committed lock parses
/// as JSON and names exactly the manifest's hosts. Derived facts are palm's to
/// write, so the host set is the one drift a hook can catch without the seed.
pub fn check(cluster: &Path) -> Result<()> {
    let (root, name) = locate(cluster)?;
    let manifest_path = root.join("clusters").join(&name).join("cluster.toml");
    let text = fs::read_to_string(&manifest_path)
        .with_context(|| format!("reading {}", manifest_path.display()))?;
    let manifest = Manifest::parse(&text)?;
    check_feature_dirs(&root, &manifest)?;

    let lock_path = root.join("clusters").join(&name).join("cluster.lock");
    let lock_text = fs::read_to_string(&lock_path)
        .with_context(|| format!("reading {}", lock_path.display()))?;
    let lock: serde_json::Value = serde_json::from_str(&lock_text)
        .with_context(|| format!("parsing {}", lock_path.display()))?;

    let lock_hosts: BTreeSet<&str> = lock["hosts"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys())
        .map(String::as_str)
        .collect();
    let manifest_hosts: BTreeSet<&str> =
        manifest.nixos.hosts.keys().map(HostName::as_str).collect();
    if lock_hosts != manifest_hosts {
        bail!("lock host set {lock_hosts:?} != manifest host set {manifest_hosts:?}");
    }
    println!(
        "cluster `{name}`: {} hosts — manifest, features and lock agree",
        manifest_hosts.len()
    );
    Ok(())
}
