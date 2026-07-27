//! converge: build, deliver, switch.

use anyhow::{Result, bail};

pub mod activate;
pub mod build;
pub mod cloud;
pub mod deliver;
pub mod image;
pub mod nix;
pub mod operator;
pub mod protocol;
pub(crate) mod roles;
pub mod stamp;
pub mod status;

/// Run one leg of a pass — a target that converges (and fails) on its own.
/// A failure is printed and joins `failed` by name, never propagated: per-leg
/// isolation, honest exit (`converged`).
pub(crate) fn leg(failed: &mut Vec<String>, name: &str, run: impl FnOnce() -> Result<()>) {
    if let Err(e) = run() {
        println!("{name}: failed — {e:#}");
        failed.push(name.to_string());
    }
}

/// The plane's one failure policy: per-leg isolation with an honest exit.
/// Every leg — a push ceremony's publish and delivery legs, each of the
/// builder's hosts — is caught and reported by name (`leg`), so one broken
/// leg never strands the rest; the pass then ends here, nonzero and naming
/// them.
pub fn converged(failed: &[String]) -> Result<()> {
    if failed.is_empty() {
        return Ok(());
    }
    bail!("{} leg(s) failed: {}", failed.len(), failed.join(", "));
}
