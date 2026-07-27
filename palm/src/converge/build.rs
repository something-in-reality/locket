//! Remote main into a resolved cluster: `source` reads the pushed rev and
//! resolves the cluster from inside it, so every artifact corresponds to a rev
//! and the working tree is never a source.

use std::path::Path;

use anyhow::{Result, bail};

use crate::Seed;
use crate::converge::nix;
use crate::lock::resolve::{self, Resolved};
use crate::repo::remote;

/// Fetch remote main and resolve the cluster from inside the rev — the local
/// clone contributes nothing but the pointer. A rev whose committed lock no
/// longer matches its own manifest refuses.
pub(crate) fn source(seed: &Seed, cluster: &Path) -> Result<(remote::Source, Resolved)> {
    let src = remote::fetch(cluster)?;
    let mut resolved = resolve::resolve(seed, &src.cluster)?;
    let pin = nix::pin_tree(&resolved.root)?;
    resolved.set_pin(pin)?;
    if resolved.changed {
        bail!("pushed lock is stale — palm push re-authors it");
    }
    println!(
        "cluster `{}`: remote main {} — {} hosts",
        resolved.lock.cluster,
        remote::short(&src.rev),
        resolved.lock.hosts.len(),
    );
    Ok((src, resolved))
}
