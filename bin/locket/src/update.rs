//! `locket update [<INPUT>...]` relocks the locket's flake with `nix flake update`, either every
//! input or the named inputs; nix writes each input that moved. No host changes; `diff` and
//! `deploy` read the new `flake.lock`.

use std::io::Write as _;

use anyhow::{Context as _, Result};

use crate::operator::Within;
use crate::{Exit, Machine};

/// Relocks `inputs` of the flake in the directory named by `within` (every input if `inputs` is
/// empty) using nix on `machine`, and writes nix's report to the terminal.
///
/// # Errors
///
/// Returns an error if nix fails.
pub(crate) async fn update(machine: &Machine, within: &Within, inputs: &[String]) -> Result<Exit> {
    let directory = &within.files()?;
    let report = (machine.nix().update(directory, inputs).await)
        .context("failed to lock the flake with nix")?;
    write!(machine.terminal.err(), "{report}")?;
    Ok(Exit::Converged)
}
