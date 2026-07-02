//! `palm deploy`: converge the local host toward the declared cluster — build,
//! deliver the key, activate when the closure changed. Remote hosts are
//! reported and skipped until the network transport lands.

use std::path::Path;

use anyhow::Result;

use crate::identity::Seed;
use crate::manifest::HostName;
use crate::resolve::Resolved;
use crate::{effects, secret};

pub fn run(seed: &Seed, resolved: Resolved, flake: &Path) -> Result<()> {
    // Resources converge before machines do.
    effects::cloud_converge(&resolved)?;

    let local = local_host(&resolved);
    let hosts: Vec<HostName> = resolved.lock.hosts.keys().cloned().collect();
    let mut report = Vec::with_capacity(hosts.len());
    for host in hosts {
        let outcome = if local.as_ref() == Some(&host) {
            converge(seed, &resolved, flake, host.as_str())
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

/// Build host closures without touching any machine. `host` scopes to one —
/// cross-system hosts fail to build locally until remote builders exist.
pub fn build(resolved: &Resolved, flake: &Path, host: Option<&str>) -> Result<()> {
    let mut failed = 0;
    for name in resolved.lock.hosts.keys() {
        if host.is_some_and(|h| h != name.as_str()) {
            continue;
        }
        match effects::nix_build(
            flake,
            &resolved.root,
            &resolved.path,
            name.as_str(),
            "toplevel",
        ) {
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

fn converge(seed: &Seed, resolved: &Resolved, flake: &Path, host: &str) -> Result<String> {
    let toplevel = effects::nix_build(flake, &resolved.root, &resolved.path, host, "toplevel")?;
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
    Ok(if switched {
        format!("switched → {} (secrets delivered)", short(&toplevel))
    } else {
        format!(
            "converged — unchanged ({}); secrets delivered",
            short(&toplevel)
        )
    })
}

fn short(store_path: &Path) -> String {
    store_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| store_path.display().to_string())
}
