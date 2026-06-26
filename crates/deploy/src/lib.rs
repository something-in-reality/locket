//! deploy — palm's deploy core: drive every host toward the declared
//! cluster. Planning is pure and lives in `cluster`; this crate is the impure
//! edge (nix, tofu, secret sealing, identity minting) plus the per-host
//! drive. One pass, no retries — a report is one observation of the cluster
//! settling toward the manifest.

use std::path::Path;

use anyhow::Result;
use identity::Seed;
use cluster::resolve::{self, Resolved};

mod effects;
mod machine;

/// Author the cluster: the generative half of a pass that writes the data
/// repo. Mints any missing host identities, re-resolving once when minting
/// changed the inputs so the committed lock carries the new keys, pins the
/// feature tree, then writes the lock and the cloud render.
fn author(seed: &Seed, cluster: Option<&str>, data: Option<&Path>) -> Result<Resolved> {
    let mut resolved = resolve::resolve(cluster, data)?;
    if effects::mint_identities(&resolved, seed)? {
        resolved = resolve::resolve(cluster, data)?;
    }
    // The pin covers the post-mint tree (id.pub now under hosts/), so it is
    // taken after minting and completes the lock before it is committed.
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
/// outside a full pass; mints nothing, so identities must already exist.
pub fn lock(cluster: Option<&str>, data: Option<&Path>) -> Result<()> {
    let mut resolved = resolve::resolve(cluster, data)?;
    let pin = effects::pin_tree(&resolved.root)?;
    resolved.set_pin(pin)?;
    effects::commit_lock(&resolved)?;
    resolved.report();
    Ok(())
}
