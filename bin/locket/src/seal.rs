//! `locket seal <component> <secret>`: a component's secret, typed at the terminal without echo,
//! sealed under the key into the file `manifest::secret` names.

use std::io::Write as _;
use std::path::Path;

use anyhow::{Context as _, Result};
use identity::{Format as _, Name};
use zeroize::Zeroizing;

use crate::key;

/// Reads the secret `secret` of `component` at the terminal, and writes it sealed into the
/// locket's directory `directory`.
///
/// # Errors
///
/// Returns an error where the key or the secret does not read, or the file does not write.
pub(crate) fn run(directory: &Path, component: &Name, secret: &Name) -> Result<()> {
    let root = key::read()?;
    let file = manifest::secret(component, secret);
    let plaintext = Zeroizing::new(
        rpassword::prompt_password(format!("{file}: ")).context("failed to read the secret")?,
    );
    let sealed = root.seal(&[file.as_bytes()], plaintext.as_bytes()).encode();
    identity::file::write(directory.join(&file), 0o600, |written| {
        written.write_all(&sealed)
    })
    .with_context(|| format!("failed to write `{file}`"))?;
    println!("sealed {file}");
    Ok(())
}
