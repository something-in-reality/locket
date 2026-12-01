//! `belmont secret <PATH>`: a secret from standard input, sealed under the root seed at its path.

use std::io::Read as _;

use anyhow::{Context as _, Result};
use declaration::Secret;
use zeroize::Zeroizing;

use crate::settings::Settings;

/// Reads standard input to its end and seals it under the root seed into `secret`'s file in the
/// infrastructure directory.
pub(crate) fn run(settings: &Settings, secret: &Secret) -> Result<()> {
    let root = settings.root()?;
    let infrastructure = settings.infrastructure()?;
    let mut plaintext = Zeroizing::new(Vec::new());
    std::io::stdin()
        .read_to_end(&mut plaintext)
        .context("failed to read standard input")?;
    secret
        .write(&root, &infrastructure, &plaintext)
        .with_context(|| format!("failed to seal secret `{secret}`"))?;
    eprintln!("sealed {secret}");
    Ok(())
}
