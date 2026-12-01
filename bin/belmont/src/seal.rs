//! `belmont seal <PATH>`: a secret sealed under the root seed at its path, from standard input,
//! or with `--from <OLD>` from the secret at OLD, which a secret moved in the declaration needs:
//! a secret is sealed with its path as associated data.

use std::io::Read as _;
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use declaration::Secret;
use identity::{Root, Seed};
use zeroize::Zeroizing;

use crate::settings::Settings;

/// Seals into `secret`'s file in the declaration, under the root seed: the secret at `from`,
/// which is then removed, or else standard input, read to its end.
pub(crate) fn run(settings: &Settings, secret: &Secret, from: Option<&Secret>) -> Result<()> {
    let root = settings.root()?;
    let infrastructure = settings.infrastructure()?;
    if let Some(from) = from {
        moved(&root, &infrastructure, from, secret)?;
        eprintln!("sealed {secret} from {from}");
        return Ok(());
    }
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

/// Opens the secret `from` in the declaration `infrastructure` under `root`, seals it as
/// `secret`, and removes `from`'s file.
fn moved(root: &Seed<Root>, infrastructure: &Path, from: &Secret, secret: &Secret) -> Result<()> {
    if from == secret {
        bail!("secret `{secret}` is its own `--from`; name the path it moved from");
    }
    let plaintext = from
        .read(root, infrastructure)
        .with_context(|| format!("failed to open secret `{from}`"))?;
    secret
        .write(root, infrastructure, &plaintext)
        .with_context(|| format!("failed to seal secret `{secret}`"))?;
    fs_err::remove_file(infrastructure.join(from.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // A secret moved in the declaration is sealed again at its new path from the root seed
    // alone: the new file opens to the same plaintext, and the old one is gone.
    #[test]
    fn a_moved_secret_is_sealed_at_its_new_path() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        let root = Seed::<Root>::generate();
        let old: Secret = "users/dyl/home/.netrc.secret".parse().expect("a secret");
        let new: Secret = "modules/net/home/.netrc.secret".parse().expect("a secret");
        old.write(&root, infrastructure.path(), b"machine example.com")
            .expect("sealed");
        moved(&root, infrastructure.path(), &old, &new).expect("moved");
        let opened = new.read(&root, infrastructure.path()).expect("opened");
        assert_eq!(opened.as_slice(), b"machine example.com");
        assert!(!infrastructure.path().join(old.to_string()).exists());
        assert!(moved(&root, infrastructure.path(), &new, &new).is_err());
    }
}
