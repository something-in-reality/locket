//! `palm build <cluster>/<host>` — one host's stamped disk, locally: the
//! UKI, the credential, the declared layout, and the host's pool — its closure
//! as the filesystem a genesis machine converges from with no log to read.
//! Always local, never dispatched — this verb exists to work when the cluster
//! cannot.
//!
//! `--with-closure` is required, and the flag stays because the disk it asks
//! for is the one the boot path can use: the UKI's cmdline names this host's
//! own toplevel, so a disk whose pool does not hold that closure boots into
//! emergency with nothing there able to fetch it. What a credential-only disk
//! should do instead is a design that has not landed.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use builder::store::Compose;
use protocol::Credential;

use crate::seed::{Seed, host_root, topology, trusted_keys};
use crate::{check, resolve};

/// `<cluster-dir>/<host>`: the path names the cluster and the last segment
/// the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub cluster: PathBuf,
    pub host: String,
}

impl FromStr for Target {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        let path = Path::new(s);
        let cluster = path.parent().filter(|c| !c.as_os_str().is_empty());
        let host = path
            .file_name()
            .and_then(|h| h.to_str())
            .filter(|h| !h.is_empty());
        match (cluster, host) {
            (Some(cluster), Some(host)) => Ok(Target {
                cluster: cluster.to_path_buf(),
                host: host.to_string(),
            }),
            _ => bail!("`{s}` is not <cluster-dir>/<host>"),
        }
    }
}

pub fn run(seed: &Seed, target: &Target, with_closure: bool, out: Option<&Path>) -> Result<()> {
    if !with_closure {
        bail!(
            "a credential-only disk cannot boot: the UKI names a closure the pool does not hold, \
             and nothing in the initrd can fetch one — pass --with-closure (the credential-only \
             boot design has not landed)"
        );
    }
    let resolved = check::verify(&target.cluster)?;
    let (_, name) = resolve::locate(&target.cluster)?;
    let host = resolved
        .lock
        .hosts
        .get(&target.host)
        .with_context(|| format!("cluster `{name}` declares no host `{}`", target.host))?;

    let out = out_path(&target.host, out)?;

    // What the host knows about itself at boot: its root, and the log
    // endpoints as birth values — derived here, recorded nowhere.
    let cluster_name = &resolved.lock.cluster;
    let topology = topology(seed, &resolved.lock);
    let credential = Credential {
        host_root: host_root(seed, cluster_name, &target.host),
        cluster: cluster_name.clone(),
        host: target.host.clone(),
        log: topology.log_endpoints()?,
    };

    // The two derived arguments composition takes beside the lock, and the
    // knobs its builds run under.
    let trusted = trusted_keys(seed, &resolved.lock);
    let (jobs, cores) = resolved
        .lock
        .services
        .builder
        .as_ref()
        .map_or((2, 0), |b| (b.jobs, b.cores));
    let compose = |jobs, cores| Compose {
        repo: &resolved.root,
        lock: &resolved.rendered,
        host: &target.host,
        topology: &topology,
        trusted: &trusted,
        jobs,
        cores,
    };

    // The pool: the host's closure realised into a finished filesystem by
    // compose (system.build.pool), carrying everything protocol::pool names.
    let pool = with_closure
        .then(|| -> Result<_> {
            let pool = compose(jobs, cores).build("pool")?;
            // Signed as the cluster's builder and not as this host: members
            // trust the builder's derived key alone, so a genesis closure
            // carries that signature or is substitutable from nowhere. The
            // key derives here from the seed and there from the builder's
            // credential — the same bytes by construction.
            let toplevel = compose(jobs, cores).build("toplevel")?;
            if let Some(builder_host) = resolved.lock.builder_hosts().first() {
                builder::sign::closure(
                    &host_root(seed, cluster_name, builder_host),
                    cluster_name,
                    builder_host,
                    &toplevel,
                )?;
            }
            Ok(pool)
        })
        .transpose()?;
    let uki = uki_file(&compose(2, 0).build("uki")?)?;

    let image = image::assemble(
        &resolved.lock.layout,
        &image::Parts {
            uki: &uki,
            credential: &credential,
            pool: pool.as_deref(),
        },
        &out,
    )?;
    println!(
        "{}: {} → {} ({})",
        target.host,
        host.system,
        image.path.display(),
        image.name
    );
    Ok(())
}

/// The UKI inside the built attr: `system.build.uki` is a directory holding
/// exactly one `.efi`, named by nixpkgs.
fn uki_file(dir: &Path) -> Result<PathBuf> {
    let mut found = Vec::new();
    for entry in
        std::fs::read_dir(dir).with_context(|| format!("reading the uki {}", dir.display()))?
    {
        let path = entry?.path();
        if path.extension().is_some_and(|x| x == "efi") {
            found.push(path);
        }
    }
    match (found.pop(), found.is_empty()) {
        (Some(uki), true) => Ok(uki),
        _ => bail!(
            "{} does not hold exactly one .efi — system.build.uki changed shape",
            dir.display()
        ),
    }
}

/// Where the image lands. The file carries `host_root`, so the default is
/// deliberate: refuse to write one into a git worktree — where it could be
/// committed — unless `--out` names the destination explicitly.
fn out_path(host: &str, out: Option<&Path>) -> Result<PathBuf> {
    if let Some(out) = out {
        return Ok(out.to_path_buf());
    }
    let inside = Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .map(|o| o.status.success() && o.stdout.starts_with(b"true"))
        .unwrap_or(false);
    if inside {
        bail!(
            "this directory is a git worktree and the image carries the host's identity — \
             name the destination: --out <path>"
        );
    }
    Ok(PathBuf::from(format!("{host}.img")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_target_is_a_cluster_dir_and_a_host() {
        assert_eq!(
            "clusters/dev/dev-3".parse::<Target>().unwrap(),
            Target {
                cluster: PathBuf::from("clusters/dev"),
                host: "dev-3".into()
            }
        );
        for bad in ["dev-3", ""] {
            assert!(bad.parse::<Target>().is_err(), "{bad} should be refused");
        }
    }

    /// The UKI is found by what it is, so a nixpkgs rename of the file is a
    /// named refusal here rather than a mangled ESP.
    #[test]
    fn the_uki_is_the_one_efi_in_the_attr() {
        let dir = tempfile::tempdir().unwrap();
        assert!(uki_file(dir.path()).is_err());

        std::fs::write(dir.path().join("nixos.efi"), b"pe").unwrap();
        assert_eq!(uki_file(dir.path()).unwrap(), dir.path().join("nixos.efi"));

        std::fs::write(dir.path().join("other.efi"), b"pe").unwrap();
        let err = uki_file(dir.path()).unwrap_err().to_string();
        assert!(err.contains("exactly one"), "{err}");
    }
}
