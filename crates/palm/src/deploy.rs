//! `palm deploy` — reconcile every host toward the declared world.
//!
//! Three states, exactly. A *member* (hardware observed) is rebuilt:
//! build, copy, activate. A *fresh* host (declared, never seen) is
//! bootstrapped: kexec into the installer, capture its hardware report,
//! replan the world — it is a member now — then disko, install, reboot,
//! with its identity key delivered into the image. A host with no
//! transport target is reported and skipped. One pass, no retries: the
//! report is one observation of the cluster settling toward the manifest.
//!
//! Transport is rung (a) of the ladder: SSH addresses live in
//! `clusters/<c>.bootstrap.toml`, quarantined there, and the whole rung
//! dies when mesh-native deploy lands.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use palm_core::identity::Seed;
use palm_core::model::Bootstrap;
use palm_core::worldgen::{self, Generated};

use crate::effects;

enum Action {
    SelfSwitch,
    Rebuild(String),
    Bootstrap(String),
    Skip,
}

fn action_of(member: bool, target: Option<&str>) -> Action {
    match (member, target) {
        (true, Some("local")) => Action::SelfSwitch,
        (true, Some(t)) => Action::Rebuild(t.to_string()),
        (false, Some(t)) => Action::Bootstrap(t.to_string()),
        (_, None) => Action::Skip,
    }
}

pub fn run(
    seed: &Seed,
    mut generated: Generated,
    cluster: Option<&str>,
    data: Option<&Path>,
    flake: &Path,
) -> Result<()> {
    let bootstrap = load_bootstrap(&generated)?;
    bootstrap.validate(&generated.world)?;

    let hosts: Vec<String> = generated.world.hosts.keys().cloned().collect();
    let mut report = Vec::with_capacity(hosts.len());
    for host in hosts {
        let member = generated.world.hosts[&host].system.is_some();
        let action = action_of(member, bootstrap.target_of(&host));
        let outcome = match action {
            Action::SelfSwitch => self_switch(seed, &generated, flake, &host),
            // A host with hardware on record may still be sitting in the
            // installer (a bootstrap that stopped partway); the machine is
            // asked, not assumed.
            Action::Rebuild(target) if effects::is_installer(&target) => {
                bootstrap_host(seed, &mut generated, cluster, data, flake, &host, &target)
            }
            Action::Rebuild(target) => rebuild(seed, &generated, flake, &host, &target),
            Action::Bootstrap(target) => {
                bootstrap_host(seed, &mut generated, cluster, data, flake, &host, &target)
            }
            Action::Skip => Ok("no bootstrap target — skipped".to_string()),
        };
        let line = match outcome {
            Ok(line) => line,
            Err(e) => format!("failed — {e:#}"),
        };
        println!("{host}: {line}");
        report.push((host, line));
    }

    println!("\ndeploy report — cluster `{}`:", generated.world.cluster);
    let width = report.iter().map(|(h, _)| h.len()).max().unwrap_or(0);
    for (host, line) in &report {
        println!("  {host:width$}  {line}");
    }
    Ok(())
}

fn load_bootstrap(generated: &Generated) -> Result<Bootstrap> {
    let path = generated
        .root
        .join("clusters")
        .join(format!("{}.bootstrap.toml", generated.world.cluster));
    match fs::read_to_string(&path) {
        Ok(text) => Bootstrap::parse(&text).with_context(|| path.display().to_string()),
        Err(_) => Ok(Bootstrap::default()),
    }
}

/// The member running palm: build, deliver the key, activate in place.
/// An unchanged build hash *is* convergence — nothing runs.
fn self_switch(seed: &Seed, generated: &Generated, flake: &Path, host: &str) -> Result<String> {
    let toplevel = effects::nix_build(flake, &generated.root, host, "toplevel")?;
    if effects::current_generation(None).as_deref() == Some(&toplevel) {
        return Ok(format!("converged — unchanged ({})", short(&toplevel)));
    }
    effects::write_key_local(seed, host)?;
    effects::activate_local(&toplevel)?;
    Ok(format!("switched → {}", short(&toplevel)))
}

/// A remote member: build here, copy the closure, deliver the key, activate.
/// An unchanged build hash *is* convergence — nothing crosses the wire.
fn rebuild(
    seed: &Seed,
    generated: &Generated,
    flake: &Path,
    host: &str,
    target: &str,
) -> Result<String> {
    let toplevel = effects::nix_build(flake, &generated.root, host, "toplevel")?;
    if effects::current_generation(Some(target)).as_deref() == Some(&toplevel) {
        return Ok(format!("converged — unchanged ({})", short(&toplevel)));
    }
    effects::copy_closure(&toplevel, target)?;
    effects::write_key_remote(seed, host, target)?;
    effects::activate_remote(&toplevel, target)?;
    Ok(format!("rebuilt → {}", short(&toplevel)))
}

/// A fresh host: kexec, observe hardware, replan (it is a member now),
/// then install the freshly built system with its key in the image.
fn bootstrap_host(
    seed: &Seed,
    generated: &mut Generated,
    cluster: Option<&str>,
    data: Option<&Path>,
    flake: &Path,
    host: &str,
    target: &str,
) -> Result<String> {
    effects::kexec(flake, host, target)?;
    effects::capture_facter(&generated.root, host, target)?;
    *generated = worldgen::plan(cluster, data)?;
    effects::commit_world(generated)?;
    if generated.world.hosts[host].system.is_none() {
        bail!("hardware report captured but `{host}` is still fresh — facter.json unreadable?");
    }
    let disko = effects::nix_build(flake, &generated.root, host, "diskoScript")?;
    let toplevel = effects::nix_build(flake, &generated.root, host, "toplevel")?;
    effects::install(seed, host, target, &disko, &toplevel)?;
    Ok(format!("bootstrapped → {}", short(&toplevel)))
}

fn short(store_path: &Path) -> String {
    store_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| store_path.display().to_string())
}
