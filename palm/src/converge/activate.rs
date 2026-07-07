//! The machine edge: deliver root-owned material outside the store and
//! switch the system to a built closure.

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::proc;
use crate::seed::identity::{self, Seed};

/// The runtime feature hands this path to the network daemon via systemd
/// credentials.
pub const KEY_PATH: &str = "/var/lib/012-network/iroh.key";

/// The generation the local machine is running, by observation. `None` when
/// the question can't be answered (not a NixOS system).
pub fn current_generation() -> Option<PathBuf> {
    std::fs::read_link("/run/current-system").ok()
}

/// Deliver the host's iroh key to [`KEY_PATH`], root-owned, outside the store.
pub fn deliver_key(seed: &Seed, cluster: &str, host: &str) -> Result<()> {
    install(
        KEY_PATH,
        identity::key_file(seed, cluster, host)?.as_bytes(),
    )
}

/// Install `content` at `dst`, root-owned mode 0600, parents created. The
/// bytes ride stdin — plaintext never rests anywhere but the destination.
pub fn install(dst: &str, content: &[u8]) -> Result<()> {
    proc::pipe_into(
        proc::escalate("install").args(["-D", "-m", "600", "/dev/stdin", dst]),
        content,
        "installing a delivered file",
    )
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
