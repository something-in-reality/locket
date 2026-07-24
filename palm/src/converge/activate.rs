//! The machine edge: switch the system to a built closure.

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::proc;

/// The generation the local machine is running, by observation. `None` when
/// the question can't be answered (not a NixOS system).
pub fn current_generation() -> Option<PathBuf> {
    std::fs::read_link("/run/current-system").ok()
}

/// Sets the system profile and switches into the new configuration.
pub fn activate(toplevel: &Path) -> Result<()> {
    proc::run_visible(
        proc::escalate("nix-env")
            .args(["--profile", "/nix/var/nix/profiles/system", "--set"])
            .arg(toplevel),
        "setting system profile",
    )?;
    proc::run_visible(
        proc::escalate(toplevel.join("bin/switch-to-configuration")).arg("switch"),
        "switch-to-configuration",
    )
}
