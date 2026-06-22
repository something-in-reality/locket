//! deploy — the reconciler's core: drive every host toward the declared
//! world. Planning is pure and lives in `world`; this crate is the impure
//! edge (nix, ssh, nixos-anywhere, tofu, secret sealing, identity minting)
//! plus the per-host state machine. One pass, no retries — a report is one
//! observation of the cluster settling toward the manifest.

use std::path::Path;

use anyhow::Result;
use identity::Seed;
use world::worldgen::{self, Generated};

mod effects;
mod machine;

/// The shared impure-edge subprocess runner: the reconciler's git `Source`
/// drives commands through the same helper deploy uses for nix and ssh.
pub use effects::run_visible;

/// Author the world: the generative half of a pass, which writes the data
/// repo and only the operator may run. Mints any missing host identities, the
/// store-signing key, and the operator key, re-planning once when minting
/// changed the inputs so the committed world carries the new keys, then writes
/// and stages world.json and the cloud render.
///
/// Sealing each host's secrets and capturing a fresh host's hardware are
/// likewise generative, but stay inside the per-host drive in `machine` — a
/// fresh host can only be sealed once it is a member. Lifting those out, so a
/// converge writes nothing, is the daemon-safe seam this split sets up; see
/// `needs_authoring`.
fn author(seed: &Seed, cluster: Option<&str>, data: Option<&Path>) -> Result<Generated> {
    let mut generated = worldgen::plan(cluster, data)?;
    let minted = effects::mint_identities(&generated, seed)?;
    let cache = effects::mint_cache_key(&generated, seed)?;
    if effects::mint_operator_id(&generated, seed)? || cache || minted {
        generated = worldgen::plan(cluster, data)?;
    }
    effects::commit_world(&generated)?;
    effects::commit_cloud(&generated)?;
    Ok(generated)
}

/// One reconcile pass, run by the operator (break-glass): author the world,
/// then drive every host toward it. One pass, no retries — the report is one
/// observation of the cluster settling toward the manifest.
pub fn reconcile(
    seed: &Seed,
    cluster: Option<&str>,
    data: Option<&Path>,
    flake: &Path,
) -> Result<()> {
    let generated = author(seed, cluster, data)?;
    generated.report();
    machine::run(seed, generated, cluster, data, flake)
}

/// Why the tree is not yet ready for the daemon to converge, or `None` when it
/// is. Checks the evidence that the operator's generative pass has run: the
/// store-signing key and operator identity minted, and every host a member
/// with a minted identity and its declared secrets sealed.
///
/// The pull daemon consults this before it touches a revision: `reconcile`
/// would mint and seal an under-authored checkout, but the daemon never pushes
/// and the next fetch resets the checkout away, so those writes are lost and
/// re-made every revision. The daemon therefore converges a ready revision and
/// skips one that is not, leaving authoring to the operator's break-glass pass.
/// (A secret whose source changed without a reseal is not detected here — that
/// is an authoring mistake the operator's pass resolves.)
pub fn needs_authoring(generated: &Generated) -> Option<String> {
    let world = &generated.world;
    if world.cache_key.is_none() {
        return Some("the store-signing key is not minted".to_string());
    }
    if world.operator.is_none() {
        return Some("the operator identity is not minted".to_string());
    }
    for (name, host) in &world.hosts {
        if host.is_fresh() {
            return Some(format!("host `{name}` is fresh — needs bootstrap"));
        }
        if host.endpoint.is_none() {
            return Some(format!("host `{name}` has no minted identity"));
        }
        if let Some(p) = host
            .sealed
            .iter()
            .find(|p| !generated.root.join(&p.src).exists())
        {
            return Some(format!("secret `{}` is not sealed", p.dst));
        }
    }
    None
}
