//! deploy — the reconciler's core: drive every host toward the declared
//! world. Planning is pure and lives in `world`; this crate is the impure
//! edge (nix, ssh, nixos-anywhere, tofu, secret sealing, identity minting)
//! plus the per-host state machine. One pass, no retries — a report is one
//! observation of the cluster settling toward the manifest.

use std::path::Path;

use anyhow::Result;
use identity::Seed;
use world::worldgen;

mod effects;
mod machine;

/// The shared impure-edge subprocess runner: the reconciler's git `Source`
/// drives commands through the same helper deploy uses for nix and ssh.
pub use effects::run_visible;

/// One reconcile pass: plan the world, mint any missing identities and keys,
/// commit the regenerated world and cloud render, then drive every host
/// toward it. The break-glass invocation (run by hand, once) and the
/// continuous loop (long against the git remote) both call this — one way to
/// deploy, two invocations.
pub fn reconcile(
    seed: &Seed,
    cluster: Option<&str>,
    data: Option<&Path>,
    flake: &Path,
) -> Result<()> {
    let mut generated = worldgen::plan(cluster, data)?;
    let minted = effects::mint_identities(&generated, seed)?;
    let cache = effects::mint_cache_key(&generated, seed)?;
    if effects::mint_operator_id(&generated, seed)? || cache || minted {
        generated = worldgen::plan(cluster, data)?;
    }
    effects::commit_world(&generated)?;
    effects::commit_cloud(&generated)?;
    generated.report();
    machine::run(seed, generated, cluster, data, flake)
}
