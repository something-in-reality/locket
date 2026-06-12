//! `palm deploy` — reconcile every host toward the declared world.
//!
//! Three states, exactly. A *member* (hardware observed) is rebuilt:
//! build, copy, activate. A *fresh* host (declared, never seen) is
//! bootstrapped: brought into the installer, its hardware report captured,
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
    Converge(Option<String>),
    Bootstrap(String),
    Skip,
}

fn action_of(member: bool, target: Option<&str>) -> Action {
    match (member, target) {
        (true, Some("local")) => Action::Converge(None),
        (true, Some(t)) => Action::Converge(Some(t.to_string())),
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
    effects::set_jump(bootstrap.jump.clone());
    // Resources converge before machines do; each cloud machine's address
    // comes back from the provider, so a recreated machine cannot leave a
    // stale target behind.
    let cloud = effects::cloud_converge(&generated)?;

    let hosts: Vec<String> = generated.world.hosts.keys().cloned().collect();
    let mut report = Vec::with_capacity(hosts.len());
    for host in hosts {
        let member = generated.world.hosts[&host].system.is_some();
        let cloud_target = cloud.get(&host).map(|ip| format!("root@{ip}"));
        let target = match (&cloud_target, bootstrap.target_of(&host)) {
            (Some(t), Some(s)) => {
                println!("{host}: provider address {t} supersedes bootstrap target {s}");
                Some(t.as_str())
            }
            (Some(t), None) => Some(t.as_str()),
            (None, sidecar) => sidecar,
        };
        let provider = cloud_target.is_some();
        let action = action_of(member, target);
        let outcome = match action {
            // A host with hardware on record may still be sitting in the
            // installer (a bootstrap that stopped partway); the machine is
            // asked, not assumed.
            Action::Converge(Some(target)) if effects::is_installer(&target) => bootstrap_host(
                seed,
                &mut generated,
                cluster,
                data,
                flake,
                &host,
                &target,
                provider,
            ),
            Action::Converge(target) => converge(seed, &generated, flake, &host, target.as_deref()),
            Action::Bootstrap(target) => bootstrap_host(
                seed,
                &mut generated,
                cluster,
                data,
                flake,
                &host,
                &target,
                provider,
            ),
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

/// One member converging toward the declared world: build, and when the
/// build hash differs from the running generation — equal hashes *are*
/// convergence — receive, deliver the key, activate.
fn converge(
    seed: &Seed,
    generated: &Generated,
    flake: &Path,
    host: &str,
    target: Option<&str>,
) -> Result<String> {
    let machine = match target {
        None => effects::Machine::Local,
        Some(t) => effects::Machine::Remote(t),
    };
    effects::seal_secrets(generated, seed, host)?;
    let toplevel = effects::nix_build(flake, &generated.root, host, "toplevel")?;
    if machine.current_generation().as_deref() == Some(&toplevel) {
        return Ok(format!("converged — unchanged ({})", short(&toplevel)));
    }
    if target.is_some() {
        effects::sign_closure(seed, &toplevel)?;
    }
    machine.receive(&toplevel)?;
    machine.deliver_key(seed, host)?;
    machine.activate(&toplevel)?;
    Ok(format!("switched → {}", short(&toplevel)))
}

/// A fresh host: kexec, observe hardware, replan (it is a member now),
/// then install the freshly built system with its key in the image.
#[allow(clippy::too_many_arguments)]
fn bootstrap_host(
    seed: &Seed,
    generated: &mut Generated,
    cluster: Option<&str>,
    data: Option<&Path>,
    flake: &Path,
    host: &str,
    target: &str,
    provider: bool,
) -> Result<String> {
    if provider {
        // A provider-created machine bootstraps itself: its first-boot
        // script kexecs into the installer (the operator key rides
        // across), so our first contact is the finished installer. The
        // window covers boot, image download, and the kexec itself.
        // Observed: first boot + image fetch + kexec can exceed ten
        // minutes on a fresh droplet.
        if !effects::await_installer(target, 1200) {
            bail!("`{target}` never reached the installer — its first-boot log is the next stop");
        }
    } else {
        effects::ensure_keyed(target)?;
        // A machine already in the installer (an earlier bootstrap that
        // stopped partway) is not kexec'd again — the installer is the
        // state kexec exists to reach.
        if !effects::is_installer(target) {
            // An exit code is the tool's claim; the machine's state is
            // the fact. A kexec that "failed" but answers from the
            // installer succeeded.
            if let Err(e) = effects::kexec(flake, host, target)
                && !effects::await_installer(target, 120)
            {
                return Err(e);
            }
        }
    }
    effects::capture_facter(&generated.root, host, target)?;
    *generated = worldgen::plan(cluster, data)?;
    effects::commit_world(generated)?;
    if generated.world.hosts[host].system.is_none() {
        bail!("hardware report captured but `{host}` is still fresh — facter.json unreadable?");
    }
    effects::seal_secrets(generated, seed, host)?;
    let disko = effects::nix_build(flake, &generated.root, host, "diskoScript")?;
    let toplevel = effects::nix_build(flake, &generated.root, host, "toplevel")?;
    effects::install(seed, host, target, &disko, &toplevel)?;
    effects::verify_install_and_reset(target)?;
    Ok(format!("bootstrapped → {}", short(&toplevel)))
}

fn short(store_path: &Path) -> String {
    store_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| store_path.display().to_string())
}
