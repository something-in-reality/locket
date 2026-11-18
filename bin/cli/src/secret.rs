//! `belmont secret <path>`: a secret from standard input, sealed under the root seed at its intake.

use std::io::Read as _;

use anyhow::{Context as _, Result};
use lock::Intake;
use zeroize::Zeroizing;

use crate::settings::Settings;

/// Reads standard input to its end and seals it under the root seed into `intake`'s file in the
/// infra directory.
pub(crate) fn run(settings: &Settings, intake: &Intake) -> Result<()> {
    let root = settings.root()?;
    let mut plaintext = Zeroizing::new(Vec::new());
    std::io::stdin()
        .read_to_end(&mut plaintext)
        .context("reading the secret from standard input")?;
    intake
        .write(&root, &settings.infra, &plaintext)
        .with_context(|| format!("sealing {intake}"))?;
    println!("sealed {intake}; each host that reads it holds a copy sealed to it as it evaluates");
    Ok(())
}
