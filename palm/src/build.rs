//! `palm build <cluster>/<host>` — one host's disk image, locally: the UKI,
//! the credential, the declared layout, and the host's pool — its closure as
//! the filesystem a genesis machine converges from with no log to read.
//! Always local, never dispatched — this verb works when the cluster cannot.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use builder::store::Compose;
use identity::{Name, Root, Seed};
use protocol::{Credential, Topology};

use crate::check;

/// Where the cluster's services are: each service host's endpoint id, minted
/// from the cluster seed. `palm build` renders it into a genesis closure and
/// into the credential's bootstrap values — derived, never stored.
fn topology(cluster: &Seed<identity::Cluster>, lock: &protocol::Lock) -> Result<Topology> {
    let ids = |hosts: &[String]| -> Result<Vec<identity::EndpointId>> {
        hosts
            .iter()
            .map(|host| Ok(cluster.child(&host.parse()?).endpoint_id()))
            .collect()
    };
    Ok(Topology::of(
        &ids(lock.log_hosts())?,
        &ids(lock.object_hosts())?,
    ))
}

/// `<cluster-dir>/<host>`: the path names the cluster and the last segment
/// the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub cluster: PathBuf,
    pub host: Name,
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
                host: host.parse()?,
            }),
            _ => bail!(
                "`{s}` names no host; build takes <cluster-dir>/<host> — pass e.g. \
                 clusters/dev/dev-3"
            ),
        }
    }
}

pub fn run(
    seed: &Seed<Root>,
    target: &Target,
    with_closure: bool,
    out: Option<&Path>,
) -> Result<()> {
    if !with_closure {
        bail!(
            "build was asked for a credential-only disk; the UKI's cmdline names this host's \
             toplevel and the initrd fetches nothing, so the pool has to carry that closure — \
             pass --with-closure"
        );
    }
    let resolved = check::verify(&target.cluster)?;

    // The cluster the seed mints from here down; nothing below this line sees
    // the root.
    let name: Name = resolved.lock.cluster.parse()?;
    let cluster = seed.child(&name);

    let host = resolved
        .lock
        .hosts
        .get(target.host.as_str())
        .with_context(|| {
            format!(
                "cluster `{name}` declares no host `{}`; build takes a host the lock names — \
                 declare it in cluster.toml and run palm apply, or name one the lock holds",
                target.host
            )
        })?;
    let out = out_path(target.host.as_str(), out)?;

    // What the host knows about itself at boot: its seed, and the log
    // endpoints it bootstraps with — minted here, recorded nowhere.
    let topology = topology(&cluster, &resolved.lock)?;
    let credential = Credential {
        seed: cluster.child(&target.host),
        cluster: name,
        host: target.host.clone(),
        log: topology.log_endpoints()?,
    };

    // The one derived argument composition takes beside the lock, and the
    // knobs its builds run under.
    let (jobs, cores) = resolved
        .lock
        .services
        .builder
        .as_ref()
        .map_or((2, 0), |b| (b.jobs, b.cores));
    let compose = |jobs, cores| Compose {
        repo: &resolved.root,
        lock: &resolved.lock_json,
        host: target.host.as_str(),
        topology: &topology,
        jobs,
        cores,
    };

    // The pool: the host's closure realised into a finished filesystem by
    // compose (system.build.pool), carrying everything protocol::pool names.
    let pool = with_closure
        .then(|| compose(jobs, cores).build("pool"))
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
            "{} holds no single .efi; system.build.uki is expected to hold exactly one — \
             check the nixpkgs revision the lock pins",
            dir.display()
        ),
    }
}

/// Where the image lands. The file carries the host's seed, so the default is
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
             run palm build --out <path> naming a destination outside it"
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
                host: "dev-3".parse().unwrap()
            }
        );
        for bad in ["dev-3", ""] {
            assert!(bad.parse::<Target>().is_err(), "{bad} should be refused");
        }
    }

    /// The UKI is found by what it is, so a nixpkgs rename of the file is a
    /// named refusal here rather than a malformed ESP.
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
