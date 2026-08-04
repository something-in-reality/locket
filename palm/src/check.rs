//! `palm check` — seedless validation: the declaration parses, its
//! selections exist, and the committed lock is the one the declaration
//! re-authors. Possible precisely because the lock stores no derived facts:
//! everything but the nixpkgs resolution re-derives without a seed, and the
//! resolution is held to its declared branch. `verify` is the shared
//! implementation — `check` fronts it for CI, and `apply`, `build` and
//! `release` call it before acting.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use protocol::Lock;

use crate::resolve;
use crate::resolve::Resolved;

/// The lock-clean invariant, verified: the committed lock parses, and it is
/// byte-for-byte the lock the working declaration re-authors under a
/// re-derived tree pin. Returns the resolution for callers that act on it.
pub fn verify(cluster: &Path) -> Result<Resolved> {
    let (root, name) = resolve::locate(cluster)?;

    let lock_path = root.join("clusters").join(&name).join("cluster.lock");
    let committed = fs::read_to_string(&lock_path).with_context(|| {
        format!(
            "reading {}; every verb reads the committed lock — run palm apply to author it",
            lock_path.display()
        )
    })?;
    let lock = Lock::parse(&committed).with_context(|| lock_path.display().to_string())?;

    // The tree pin re-derives from the working tree; the other two cannot —
    // a branch resolves over the network, an image over an artifact `apply`
    // holds and `check` does not — so both committed resolutions are taken
    // as-is, and the nixpkgs one is held to the declared branch below.
    let resolved = resolve::resolve(
        cluster,
        resolve::Pins {
            nixpkgs: lock.nixpkgs.clone(),
            tree: builder::store::pin_tree(&root)?,
            images: lock.images(),
        },
    )?;

    if lock.nixpkgs.branch != resolved.manifest.cluster.nixpkgs {
        bail!(
            "the lock pins nixpkgs from `{}`; cluster.toml declares `{}` — run palm apply to \
             re-resolve the pin",
            lock.nixpkgs.branch,
            resolved.manifest.cluster.nixpkgs
        );
    }
    if resolved.lock_json != committed {
        bail!(
            "cluster `{name}`: the committed lock differs from the one this declaration \
             authors — run palm apply to re-author it"
        );
    }
    Ok(resolved)
}

pub fn check(cluster: &Path) -> Result<()> {
    let resolved = verify(cluster)?;
    println!(
        "cluster `{}`: {} hosts — declaration, tree and lock agree",
        resolved.lock.cluster,
        resolved.lock.hosts.len()
    );
    Ok(())
}
