//! deploy — palm's impure edge: nix, tofu, secret sealing, identity minting,
//! and the per-host drive. One pass, no retries.

use std::path::Path;

use anyhow::Result;

use crate::identity::Seed;
use crate::resolve::{self, Resolved};
use crate::{effects, machine};

fn author(seed: &Seed, cluster: &Path) -> Result<Resolved> {
    let mut resolved = resolve::resolve(seed, cluster)?;
    let pin = effects::pin_tree(&resolved.root)?;
    resolved.set_pin(pin)?;
    effects::commit_lock(&resolved)?;
    effects::commit_cloud(&resolved)?;
    Ok(resolved)
}

/// Author the cluster and drive every host toward it. One break-glass pass.
pub fn reconcile(seed: &Seed, cluster: &Path, flake: &Path) -> Result<()> {
    let resolved = author(seed, cluster)?;
    resolved.report();
    machine::run(seed, resolved, flake)
}

/// Resolve the cluster, pin the tree, and write the lock — no deploy.
/// Needs the seed because identities are derived, not stored.
pub fn lock(seed: &Seed, cluster: &Path) -> Result<()> {
    let mut resolved = resolve::resolve(seed, cluster)?;
    let pin = effects::pin_tree(&resolved.root)?;
    resolved.set_pin(pin)?;
    effects::commit_lock(&resolved)?;
    resolved.report();
    Ok(())
}

/// Author the lock and build host closures; no machine is touched.
pub fn build(seed: &Seed, cluster: &Path, flake: &Path, host: Option<&str>) -> Result<()> {
    let mut resolved = resolve::resolve(seed, cluster)?;
    let pin = effects::pin_tree(&resolved.root)?;
    resolved.set_pin(pin)?;
    effects::commit_lock(&resolved)?;
    resolved.report();
    machine::build(&resolved, flake, host)
}
