//! `palm deploy` — converge the local host toward the declared cluster.
//!
//! A host is converged only when palm runs on it: build, and when the build
//! differs from the running generation, deliver the key and activate. Remote
//! hosts await the network hot-switch transport, which lands with the log; until
//! then they are reported and skipped. One pass, no retries: the report is one
//! observation of the cluster settling toward the manifest.

use std::path::Path;

use anyhow::Result;
use identity::Seed;
use cluster::HostName;
use cluster::resolve::Resolved;

use crate::effects;

pub fn run(seed: &Seed, resolved: Resolved, flake: &Path) -> Result<()> {
    // Resources converge before machines do.
    effects::cloud_converge(&resolved)?;

    let local = local_host(&resolved);
    let hosts: Vec<HostName> = resolved.lock.hosts.keys().cloned().collect();
    let mut report = Vec::with_capacity(hosts.len());
    for host in hosts {
        let outcome = if local.as_ref() == Some(&host) {
            if resolved.lock.hosts[&host].is_buildable() {
                converge(seed, &resolved, flake, host.as_str())
            } else {
                Ok("declared, no hardware report — skipped".to_string())
            }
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
    let width = report.iter().map(|(h, _)| h.as_str().len()).max().unwrap_or(0);
    for (host, line) in &report {
        println!("  {host:width$}  {line}");
    }
    Ok(())
}

/// The cluster host palm is running on, matched by hostname — the one machine
/// this pass can converge until the network transport lands.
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

/// The local host converging toward the declared cluster: build, and when the
/// build hash differs from the running generation — equal hashes *are*
/// convergence — deliver the key and activate.
fn converge(seed: &Seed, resolved: &Resolved, flake: &Path, host: &str) -> Result<String> {
    let toplevel = effects::nix_build(flake, &resolved.root, &resolved.path, host, "toplevel")?;
    let switched = effects::current_generation().as_deref() != Some(&toplevel);
    if switched {
        effects::deliver_key(seed, host)?;
        effects::activate(&toplevel)?;
    }
    // Secrets are delivered every pass, independent of the closure: a `.secret`
    // can change without the system changing. The seed decrypts; the host's
    // users decide who a `home/` secret lands for.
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
        format!("converged — unchanged ({}); secrets delivered", short(&toplevel))
    })
}

fn short(store_path: &Path) -> String {
    store_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| store_path.display().to_string())
}
