//! The store edge: the tree pin, and the staging that computes it. The
//! staged tree is the three roots exactly as a rev would hold them —
//! `.secret` files included, symlinks kept — so the pin agrees with any
//! tree `fetchTree` derives from a commit.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use protocol::lock::{NixpkgsPin, TreePin};

use crate::proc;
use crate::tree;

/// Hash the three roots into the lock's tree pin — the hash alone, never a
/// store path: a store path is machine-local and collectable, and the build
/// injects a fresh one it re-materialises.
pub fn pin_tree(repo: &Path) -> Result<TreePin> {
    let staged = stage_roots(repo)?;
    let out = proc::output(
        Command::new("nix")
            .args(["hash", "path"])
            .arg(staged.path()),
        "nix hash path",
    )?;
    Ok(TreePin::of(out.trim().to_string()))
}

/// The roots, staged alone: what the pin hashes and what the build adds to
/// the store — never the clusters, never the repo's own git state.
pub fn stage_roots(repo: &Path) -> Result<tempfile::TempDir> {
    let tmp = tempfile::tempdir().context("tempdir for the tree")?;
    for root in tree::ROOTS {
        tree::copy_tree(&repo.join(root), &tmp.path().join(root))?;
    }
    Ok(tmp)
}

/// Resolve a nixpkgs branch to its pin — the one resolution that needs the
/// network, performed by `apply` when the branch moves and by `update` on
/// demand.
pub fn resolve_nixpkgs(branch: &str) -> Result<NixpkgsPin> {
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

/// The nixpkgs pin `apply` authors under: the committed resolution while the
/// declared branch stands, a fresh one when it moves — so an apply never
/// silently advances the pin, and `palm update` is the verb that does.
pub fn nixpkgs_pin(cluster: &Path, branch: &str) -> Result<NixpkgsPin> {
    if let Ok(text) = std::fs::read_to_string(cluster.join("cluster.lock"))
        && let Ok(lock) = protocol::Lock::parse(&text)
        && lock.nixpkgs.branch == branch
    {
        return Ok(lock.nixpkgs);
    }
    resolve_nixpkgs(branch)
}

/// Re-materialise the roots into the store for a build, verifying the store
/// add against `pin` — the same agreement `fetchTree` enforces, held before
/// any evaluation starts.
pub fn add_roots(repo: &Path, pin: &TreePin) -> Result<PathBuf> {
    let staged = stage_roots(repo)?;
    let hashed = proc::output(
        Command::new("nix")
            .args(["hash", "path"])
            .arg(staged.path()),
        "nix hash path",
    )?;
    if hashed.trim() != pin.nar_hash {
        bail!(
            "the working tree hashes to {} but the lock pins {} — palm apply re-authors it",
            hashed.trim(),
            pin.nar_hash
        );
    }
    let out = proc::output(
        Command::new("nix")
            .args(["store", "add", "--name", "source"])
            .arg(staged.path()),
        "nix store add",
    )?;
    Ok(PathBuf::from(out.trim()))
}

/// The belmont flake palm evaluates compose from: pinned into the binary at
/// its own build, so the Rust that authored the lock and the Nix that reads
/// it are the same revision. The value is a flake URL; a bare path — the
/// store path a release build carries — gets the `path:` scheme it means.
///
/// A dev build falls back to the workspace as `git+file:`, so the source
/// filter is git's and the tree that reaches the store is the tree that is
/// committed. `path:` copies the directory whole, `target/` and all.
fn belmont_flake() -> String {
    let Some(flake) = option_env!("BELMONT_FLAKE")
        .map(str::to_owned)
        .or_else(|| std::env::var("BELMONT_FLAKE").ok())
    else {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("the palm crate sits inside the workspace");
        return format!("git+file://{}", workspace.display());
    };
    if flake.starts_with('/') {
        format!("path:{flake}")
    } else {
        flake
    }
}

/// Build one attribute of a host's system through `composeLock`, with the
/// two store paths and the topology injected — `palm build`'s closure half.
/// Always local; the builder service is the same evaluation as a daemon.
pub fn build_attr(
    repo: &Path,
    lock_rendered: &str,
    host: &str,
    topology_json: &str,
    attr: &str,
    jobs: u32,
    cores: u32,
) -> Result<PathBuf> {
    println!("building {host}.{attr}");
    let lock: serde_json::Value =
        serde_json::from_str(lock_rendered).context("re-reading the rendered lock")?;
    let tree_path = {
        let pin = serde_json::from_value::<TreePin>(lock["tree"].clone())
            .context("the rendered lock's tree pin")?;
        add_roots(repo, &pin)?
    };
    let expr = format!(
        "let flake = builtins.getFlake \"{belmont}\"; \
         lock = builtins.fromJSON ''{lock}''; \
         pinned = lock // {{ tree = lock.tree // {{ path = \"{tree}\"; }}; }}; \
         topology = builtins.fromJSON ''{topology}''; \
         in (flake.lib.composeLock {{ lock = pinned; inherit topology; }})\
            .\"{host}\".config.system.build.{attr}",
        belmont = belmont_flake(),
        lock = lock,
        tree = tree_path.display(),
        topology = topology_json,
    );
    let out = proc::output(
        Command::new("nix").args([
            "build",
            "--no-link",
            "--print-out-paths",
            "--impure",
            "--max-jobs",
            &jobs.to_string(),
            "--cores",
            &cores.to_string(),
            "--expr",
            &expr,
        ]),
        "nix build",
    )?;
    Ok(PathBuf::from(out.trim()))
}
