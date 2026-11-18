//! `belmont secret <path>`: a secret from standard input, sealed under the root seed at its path.

use std::io::Read as _;

use anyhow::{Context as _, Result};
use lock::Secret;
use zeroize::Zeroizing;

use crate::settings::Settings;

/// Reads standard input to its end and seals it under the root seed into `secret`'s file in the
/// infra directory.
pub(crate) fn run(settings: &Settings, secret: &Secret) -> Result<()> {
    let root = settings.root()?;
    let mut plaintext = Zeroizing::new(Vec::new());
    std::io::stdin()
        .read_to_end(&mut plaintext)
        .context("reading the secret from standard input")?;
    secret
        .write(&root, &settings.infra, &plaintext)
        .with_context(|| format!("sealing {secret}"))?;
    println!(
        "sealed {secret}; each host that reads it holds it rekeyed for the host as it evaluates"
    );
    Ok(())
}
