//! `palm build <cluster>/<host>` — one host's stamped disk, locally: the
//! UKI, the credential, the declared layout, and with `--with-closure` the
//! host's toplevel in the pool. Always local, never dispatched — this verb
//! exists to work when the cluster cannot. Assembly crosses the [`crate::image`]
//! seam, which is checked first so an unwired seam refuses before any
//! expensive build.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use protocol::Credential;

use crate::seed::{Seed, host_root, topology};
use crate::{check, image, nix, resolve};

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
    // The seam first: with the image crate unwired, refuse before anything
    // expensive.
    let assembler = image::assembler()?;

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
    }
    .encode();

    let pool = with_closure
        .then(|| {
            let services = &resolved.lock.services;
            let (jobs, cores) = services
                .builder
                .as_ref()
                .map_or((2, 0), |b| (b.jobs, b.cores));
            nix::build_attr(
                &resolved.root,
                &resolved.rendered,
                &target.host,
                &topology_json(&topology)?,
                "toplevel",
                jobs,
                cores,
            )
        })
        .transpose()?;
    let uki = nix::build_attr(
        &resolved.root,
        &resolved.rendered,
        &target.host,
        &topology_json(&topology)?,
        "uki",
        2,
        0,
    )?;

    assembler.assemble(&image::DiskSpec {
        uki: &uki,
        credential: &credential,
        layout: &resolved.lock.layout,
        pool: pool.as_deref(),
        out: &out,
    })?;
    println!("{}: {} → {}", target.host, host.system, out.display());
    Ok(())
}

/// The topology as compose's injected argument: endpoint ids as hex.
fn topology_json(topology: &protocol::Topology) -> Result<String> {
    let hex = |ids: &[Vec<u8>]| -> Vec<String> { ids.iter().map(hex::encode).collect() };
    serde_json::to_string(&serde_json::json!({
        "log": hex(&topology.log),
        "object": hex(&topology.object),
    }))
    .context("rendering topology")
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

    /// The seam refuses before anything is built or written — the image
    /// crate joins here.
    #[test]
    fn build_stops_at_the_assembly_seam() {
        let target = "clusters/dev/dev-3".parse::<Target>().unwrap();
        let err = run(&Seed::test_only([7u8; 32]), &target, false, None).unwrap_err();
        assert!(format!("{err:#}").contains("image crate"), "{err:#}");
    }
}
