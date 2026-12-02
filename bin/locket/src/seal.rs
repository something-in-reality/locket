//! `locket seal <PATH>`: a secret sealed under the key at its path: typed at a prompt without
//! echo when standard input is a terminal, else standard input to its end; or with
//! `--from <OLD>` the secret at OLD, which a moved secret needs: a secret is sealed with its path
//! as associated data.

use std::io::{self, Read};
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use declaration::Secret;
use identity::{Root, Seed};
use zeroize::Zeroizing;

use crate::settings::{self, Settings};
use crate::terminal;

/// Seals into `secret`'s file, under the key: the secret at `from`, which is then removed, or
/// else the secret [`plaintext`] reads.
pub(crate) fn run(settings: &Settings, secret: &Secret, from: Option<&Secret>) -> Result<()> {
    let root = settings::root()?;
    let infrastructure = settings.top()?;
    if let Some(from) = from {
        moved(&root, &infrastructure, from, secret)?;
        eprintln!("sealed {secret} from {from}");
        return Ok(());
    }
    let terminal = terminal::is_terminal().then(|| rpassword::ConfigBuilder::new().build());
    let prompt = format!("secret for {secret}: ");
    let plaintext =
        plaintext(terminal, &prompt, io::stdin()).context("failed to read the secret")?;
    secret
        .write(&root, &infrastructure, &plaintext)
        .with_context(|| format!("failed to seal secret `{secret}`"))?;
    eprintln!("sealed {secret}");
    Ok(())
}

/// Returns the secret: with a `terminal`, the line read from it after `prompt`, without echo,
/// taken on Enter; otherwise `input` to its end, which may hold several lines.
fn plaintext(
    terminal: Option<rpassword::Config>,
    prompt: &str,
    mut input: impl Read,
) -> io::Result<Zeroizing<Vec<u8>>> {
    if let Some(terminal) = terminal {
        let line = rpassword::prompt_password_with_config(prompt, terminal)?;
        return Ok(Zeroizing::new(line.into_bytes()));
    }
    let mut plaintext = Zeroizing::new(Vec::new());
    input.read_to_end(&mut plaintext)?;
    Ok(plaintext)
}

/// Opens the secret `from` in the locket's directory `infrastructure` under `root`, seals it as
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

    // At a terminal the secret is the line typed at the prompt, without its newline, and
    // standard input is left unread; elsewhere it is standard input to its end, every line.
    #[test]
    fn a_secret_is_typed_at_a_terminal_or_read_to_its_end() {
        let terminal = rpassword::ConfigBuilder::new()
            .input_data("hunter2\nnext line\n")
            .output_discard()
            .build();
        let typed = plaintext(Some(terminal), "secret: ", io::Cursor::new("unread"))
            .expect("the typed line");
        assert_eq!(typed.as_slice(), b"hunter2");

        let piped = plaintext(None, "secret: ", io::Cursor::new("line one\nline two\n"))
            .expect("standard input");
        assert_eq!(piped.as_slice(), b"line one\nline two\n");
    }

    // A secret moved is sealed again at its new path from the key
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
