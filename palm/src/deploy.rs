//! deploy — palm's deploy core: drive every host toward the declared
//! cluster. Planning is pure and lives in `resolve`; this module is the impure
//! edge (nix, tofu, secret sealing, identity minting) plus the per-host
//! drive. One pass, no retries — a report is one observation of the cluster
//! settling toward the manifest.

use std::path::Path;

use anyhow::Result;

use crate::identity::Seed;
use crate::resolve::{self, Resolved};
use crate::{effects, machine};

/// Author the cluster: the generative half of a pass that writes the data
/// repo. Resolves the cluster — host identities are derived from the seed as
/// lock facts, not minted into files — pins the feature tree, then writes the
/// lock and the cloud render.
fn author(seed: &Seed, cluster: Option<&str>, data: Option<&Path>) -> Result<Resolved> {
    let mut resolved = resolve::resolve(seed, cluster, data)?;
    let pin = effects::pin_tree(&resolved.root)?;
    resolved.set_pin(pin)?;
    effects::commit_lock(&resolved)?;
    effects::commit_cloud(&resolved)?;
    Ok(resolved)
}

/// One reconcile pass, run by hand (break-glass): author the cluster, then
/// drive every host toward it. One pass, no retries — the report is one
/// observation of the cluster settling toward the manifest.
pub fn reconcile(
    seed: &Seed,
    cluster: Option<&str>,
    data: Option<&Path>,
    flake: &Path,
) -> Result<()> {
    let resolved = author(seed, cluster, data)?;
    resolved.report();
    machine::run(seed, resolved, flake)
}

/// Resolve the cluster and write its lock, without deploying — palm reads the
/// manifest and generates the lock. The one way to refresh the committed lock
/// outside a full pass; identities are derived from the seed, so it needs the
/// seed as a deploy does.
pub fn lock(seed: &Seed, cluster: Option<&str>, data: Option<&Path>) -> Result<()> {
    let mut resolved = resolve::resolve(seed, cluster, data)?;
    let pin = effects::pin_tree(&resolved.root)?;
    resolved.set_pin(pin)?;
    effects::commit_lock(&resolved)?;
    resolved.report();
    Ok(())
}
