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

/// The one switch: realise the closure, record the generation, activate —
/// every deploy takes the same steps.
pub fn apply(toplevel: &Path) -> Result<()> {
    realise(toplevel)?;
    set_profile(toplevel)?;
    switch_to(toplevel, false)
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

/// Record the generation: the system profile is what makes a closure this
/// machine's own — boot entries render from it, and its presence is the mark
/// genesis reads.
pub fn set_profile(toplevel: &Path) -> Result<()> {
    run(
        Command::new("nix-env")
            .args(["--profile", "/nix/var/nix/profiles/system", "--set"])
            .arg(toplevel),
        "setting the system profile",
    )
}

/// Switch into the configuration. `install_bootloader` is genesis's ask —
/// NixOS's own switch for an ESP that has never held the loader; every later
/// switch updates what genesis installed. Safe to run before any generation
/// exists: systemd-boot's auto-entries still reach the removable-path UKI.
pub fn switch_to(toplevel: &Path, install_bootloader: bool) -> Result<()> {
    let mut cmd = Command::new(toplevel.join("bin/switch-to-configuration"));
    cmd.arg("switch");
    if install_bootloader {
        cmd.env("NIXOS_INSTALL_BOOTLOADER", "1");
    }
    run(&mut cmd, "switch-to-configuration")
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
