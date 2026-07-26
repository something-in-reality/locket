//! build — remote main into closures: `source` reads the pushed rev and
//! resolves the cluster from inside it; `run` builds every host, touching
//! no machine.

use std::path::Path;

use anyhow::{Result, bail};

use crate::Seed;
use crate::converge::{nix, stamp};
use crate::lock::resolve::{self, Resolved};
use crate::mesh::enroll::Medium;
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
    /// contains and grows to fill the disk. Given a destination, it is
    /// stamped: the host's medium rides its kernel cmdline, and booting it is
    /// that host's birth.
    Image,
}

/// Build from remote main; no machine is touched. `host` scopes to one —
/// cross-system hosts fail to build locally until remote builders exist.
/// `out` is where a stamped image lands; it names one host's birth artifact,
/// so it comes with `--as image --host`.
pub fn run(
    seed: &Seed,
    cluster: &Path,
    artifact: Artifact,
    host: Option<&str>,
    out: Option<&Path>,
) -> Result<()> {
    if out.is_some() && artifact != Artifact::Image {
        bail!("--out writes a stamped image — pass `--as image`");
    }
    let (src, resolved) = source(seed, cluster)?;
    let mut failed = Vec::new();
    for name in resolved.lock.hosts.keys() {
        if host.is_some_and(|h| h != name.as_str()) {
            continue;
        }
        crate::converge::leg(&mut failed, name.as_str(), || {
            let decl = &resolved.lock.hosts[name];
            match artifact {
                Artifact::Closure => {
                    let toplevel = nix::build(
                        &src.root,
                        &resolved.path,
                        name.as_str(),
                        "toplevel",
                        resolved.lock.jobs(),
                        resolved.lock.cores(),
                    )?;
                    println!("{name}: {}", toplevel.display());
                }
                Artifact::Image => {
                    let image = nix::build_image(
                        &src.root,
                        decl.system.as_str(),
                        resolved.lock.jobs(),
                        resolved.lock.cores(),
                    )?;
                    match out {
                        None => println!("{name}: {}", image.display()),
                        Some(out) => {
                            let medium = Medium::of(seed, &resolved.lock, name.as_str())?;
                            let spent = stamp::write(&image, &medium, out)?;
                            println!(
                                "{name}: {} — medium {} bytes, cmdline {}/{} bytes",
                                out.display(),
                                spent.medium,
                                spent.cmdline,
                                spent.region
                            );
                        }
                    }
                }
            }
            Ok(())
        });
    }
    crate::converge::converged(&failed)
}
