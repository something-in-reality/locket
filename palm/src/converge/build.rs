//! build — remote main into closures: `source` reads the pushed rev and
//! resolves the cluster from inside it; `run` builds every host, touching
//! no machine.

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

/// The output forms of one system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Artifact {
    /// The host's toplevel.
    Closure,
    /// A disk image written to the machine's own disk. Boots as the system it
    /// contains and grows to fill the disk.
    Image,
    /// kernel + initrd + cmdline, loaded into RAM by firmware over the network
    /// or by a running Linux.
    Bundle,
}

/// Build from remote main; no machine is touched. `host` scopes to one —
/// cross-system hosts fail to build locally until remote builders exist.
pub fn run(seed: &Seed, cluster: &Path, artifact: Artifact, host: Option<&str>) -> Result<()> {
    let (src, resolved) = source(seed, cluster)?;
    let mut failed = Vec::new();
    for name in resolved.lock.hosts.keys() {
        if host.is_some_and(|h| h != name.as_str()) {
            continue;
        }
        crate::converge::leg(&mut failed, name.as_str(), || {
            let decl = &resolved.lock.hosts[name];
            // An embedded host holds no closure.
            if decl.placement == crate::lock::manifest::Placement::Embedded {
                bail!(
                    "`{name}` is embedded — it converges apps at runtime, not a \
                     closure; there is no artifact to build"
                );
            }
            let out = match artifact {
                Artifact::Closure => nix::build(
                    &src.root,
                    &resolved.path,
                    name.as_str(),
                    "toplevel",
                    resolved.lock.jobs(),
                    resolved.lock.cores(),
                )?,
                Artifact::Bundle => nix::build_bundle(
                    &src.root,
                    decl.system.as_str(),
                    resolved.lock.jobs(),
                    resolved.lock.cores(),
                )?,
                Artifact::Image => nix::build_image(
                    &src.root,
                    decl.system.as_str(),
                    resolved.lock.jobs(),
                    resolved.lock.cores(),
                )?,
            };
            println!("{name}: {}", out.display());
            Ok(())
        });
    }
    crate::converge::converged(&failed)
}
