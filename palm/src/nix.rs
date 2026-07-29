//! The store edge: the tree pin, and the staging that computes it. The
//! staged tree is the three roots exactly as a rev would hold them —
//! `.secret` files included, symlinks kept — so the pin agrees with any
//! tree `fetchTree` derives from a commit.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};
use protocol::lock::TreePin;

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
