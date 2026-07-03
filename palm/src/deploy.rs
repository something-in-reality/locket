//! deploy — palm's impure edge: nix, tofu, secret sealing, identity minting,
//! and the per-host drive. One pass, no retries.

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::identity::Seed;
use crate::manifest::HostName;
use crate::protocol::{self, Deploy};
use crate::resolve::{self, Resolved};
use crate::{effects, secret};

fn author(seed: &Seed, cluster: &Path) -> Result<Resolved> {
    let mut resolved = resolve::resolve(seed, cluster)?;
    let pin = effects::pin_tree(&resolved.root)?;
    resolved.set_pin(pin)?;
    effects::commit_lock(&resolved)?;
    effects::commit_cloud(&resolved)?;
    Ok(resolved)
}

/// Author the cluster and drive every host toward it. One break-glass pass.
pub fn reconcile(seed: &Seed, cluster: &Path) -> Result<()> {
    let resolved = author(seed, cluster)?;
    resolved.report();

    // Resources converge before machines do.
    effects::cloud_converge(&resolved)?;

    let local = local_host(&resolved);
    let hosts: Vec<HostName> = resolved.lock.hosts.keys().cloned().collect();
    let mut report = Vec::with_capacity(hosts.len());
    let mut built = Vec::new();
    for host in hosts {
        let outcome = if local.as_ref() == Some(&host) {
            converge(seed, &resolved, host.as_str()).map(|(line, toplevel)| {
                built.push((host.clone(), toplevel));
                line
            })
        } else {
            Ok("remote — awaiting network transport".to_string())
        };
        let line = match outcome {
            Ok(line) => line,
            Err(e) => format!("failed — {e:#}"),
        };
        println!("{host}: {line}");
        report.push((host, line));
    }

    publish_deploys(&built)?;

    println!("\ndeploy report — cluster `{}`:", resolved.lock.cluster);
    let width = report
        .iter()
        .map(|(h, _)| h.as_str().len())
        .max()
        .unwrap_or(0);
    for (host, line) in &report {
        println!("  {host:width$}  {line}");
    }
    Ok(())
}

/// Resolve the cluster, pin the tree, and write the lock — no deploy.
/// Needs the seed because identities are derived, not stored.
pub fn lock(seed: &Seed, cluster: &Path) -> Result<()> {
    let mut resolved = resolve::resolve(seed, cluster)?;
    let pin = effects::pin_tree(&resolved.root)?;
    resolved.set_pin(pin)?;
    effects::commit_lock(&resolved)?;
    resolved.report();
    Ok(())
}

/// Author the lock and build host closures; no machine is touched. `host`
/// scopes to one — cross-system hosts fail to build locally until remote
/// builders exist.
pub fn build(seed: &Seed, cluster: &Path, host: Option<&str>) -> Result<()> {
    let mut resolved = resolve::resolve(seed, cluster)?;
    let pin = effects::pin_tree(&resolved.root)?;
    resolved.set_pin(pin)?;
    effects::commit_lock(&resolved)?;
    resolved.report();
    let mut failed = 0;
    for name in resolved.lock.hosts.keys() {
        if host.is_some_and(|h| h != name.as_str()) {
            continue;
        }
        match effects::nix_build(&resolved.root, &resolved.path, name.as_str(), "toplevel") {
            Ok(toplevel) => println!("{name}: {}", toplevel.display()),
            Err(e) => {
                failed += 1;
                println!("{name}: failed — {e:#}");
            }
        }
    }
    if failed > 0 {
        anyhow::bail!("{failed} host(s) failed to build");
    }
    Ok(())
}

/// Publish each built closure as a deploy instruction — the record palmd
/// acts on. An unreachable log is reported, not fatal: the direct converge
/// already happened, and palm may run where no log exists yet.
fn publish_deploys(built: &[(HostName, PathBuf)]) -> Result<()> {
    if built.is_empty() {
        return Ok(());
    }
    tokio::runtime::Runtime::new()?.block_on(async {
        let log = match event_log::Log::open(event_log::LOCAL).await {
            Ok(log) => log,
            Err(e) => {
                tracing::warn!(error = %e, "log unreachable, no deploy published");
                return Ok(());
            }
        };
        for (host, toplevel) in built {
            let deploy = Deploy {
                host: host.as_str().to_string(),
                closure: toplevel.display().to_string(),
            };
            log.publish(protocol::DEPLOY, &deploy).await?;
            println!("{host}: deploy published");
        }
        Ok(())
    })
}

fn local_host(resolved: &Resolved) -> Option<HostName> {
    let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname").ok()?;
    let name = hostname.trim();
    resolved
        .lock
        .hosts
        .keys()
        .find(|h| h.as_str() == name)
        .cloned()
}

fn converge(seed: &Seed, resolved: &Resolved, host: &str) -> Result<(String, PathBuf)> {
    let toplevel = effects::nix_build(&resolved.root, &resolved.path, host, "toplevel")?;
    let switched = effects::current_generation().as_deref() != Some(&toplevel);
    if switched {
        effects::deliver_key(seed, &resolved.lock.cluster, host)?;
        effects::activate(&toplevel)?;
    }
    // Secrets delivered every pass — a `.secret` can change without the closure changing.
    let entry = &resolved.lock.hosts[host];
    let humans: Vec<String> = entry
        .users
        .iter()
        .map(|a| a.name.clone())
        .filter(|n| n != "root")
        .collect();
    secret::deliver(seed, &resolved.root, &entry.features, &humans)?;
    let line = if switched {
        format!("switched → {} (secrets delivered)", short(&toplevel))
    } else {
        format!(
            "converged — unchanged ({}); secrets delivered",
            short(&toplevel)
        )
    };
    Ok((line, toplevel))
}

fn short(store_path: &Path) -> String {
    store_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| store_path.display().to_string())
}
