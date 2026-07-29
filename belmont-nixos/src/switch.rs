//! The machine edge: realise a closure into /nix/store and switch the system
//! to it. The daemon is already root, and nix rides the unit's PATH.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

/// The generation the machine is running, by observation — `None` when the
/// question cannot be answered.
pub fn current_generation() -> Option<PathBuf> {
    std::fs::read_link("/run/current-system").ok()
}

/// The one switch: realise the closure, then activate it — every deploy takes
/// the same two steps.
pub fn apply(toplevel: &Path) -> Result<()> {
    realise(toplevel)?;
    activate(toplevel)
}

/// Register a shipped closure with nix — `nix-store --load-db`, fed the
/// registration the pool carries. Additive: paths already registered stay
/// registered, so replaying it costs nothing.
pub fn register(registration: File) -> Result<()> {
    run(
        Command::new("nix-store")
            .arg("--load-db")
            .stdin(Stdio::from(registration)),
        "nix-store --load-db",
    )
}

/// Ensure `toplevel` is present in the local store, substituting when it is
/// not — the pull: nix asks its substituters, and the first is this daemon's
/// own loopback cache, which reads through the mesh.
fn realise(toplevel: &Path) -> Result<()> {
    if toplevel.exists() {
        return Ok(());
    }
    run(
        Command::new("nix-store").arg("--realise").arg(toplevel),
        "realising the closure",
    )
}

/// Set the system profile and switch into the new configuration.
fn activate(toplevel: &Path) -> Result<()> {
    run(
        Command::new("nix-env")
            .args(["--profile", "/nix/var/nix/profiles/system", "--set"])
            .arg(toplevel),
        "setting the system profile",
    )?;
    run(
        Command::new(toplevel.join("bin/switch-to-configuration")).arg("switch"),
        "switch-to-configuration",
    )
}

/// Run to completion with output inherited — the journal is where a switch
/// narrates — bailing on a nonzero exit.
fn run(cmd: &mut Command, what: &str) -> Result<()> {
    let status = cmd
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .with_context(|| format!("running {what}"))?;
    if !status.success() {
        bail!("{what} exited with {status}");
    }
    Ok(())
}
