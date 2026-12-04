//! `locket seal <PATH>`: a secret sealed under the key at its path: typed at a prompt without
//! echo when standard input is a terminal, else standard input to its end; or with
//! `--from <OLD>` the file sealed at OLD, any path in the locket, which a moved secret needs: a
//! secret's path is part of its seal, as associated data.

use std::io::{self, Read};
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use declaration::{Secret, unseal};
use identity::{Root, Seed};
use zeroize::Zeroizing;

use crate::settings::{self, Settings};
use crate::terminal;

/// Seals into `secret`'s file, under the key: the file sealed at `from`, which is then removed,
/// or else the secret [`plaintext`] reads.
pub(crate) fn run(settings: &Settings, secret: &Secret, from: Option<&Path>) -> Result<()> {
    let root = settings::root()?;
    let infrastructure = settings.top()?;
    if let Some(from) = from {
        moved(&root, &infrastructure, from, secret)?;
        eprintln!("sealed {secret} from {}", from.display());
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

/// Opens the file sealed at `from` in the locket's directory `infrastructure` under `root`, seals
/// it as `secret`, and removes `from`'s file.
fn moved(root: &Seed<Root>, infrastructure: &Path, from: &Path, secret: &Secret) -> Result<()> {
    if from == Path::new(&secret.to_string()) {
        bail!(deploy::render::Help::new(
            format!("secret `{secret}` is its own `--from`"),
            "name the path it moved from"
        ));
    }
    let plaintext = unseal(root, infrastructure, from)
        .with_context(|| format!("failed to open secret `{}`", from.display()))?;
    secret
        .write(root, infrastructure, &plaintext)
        .with_context(|| format!("failed to seal secret `{secret}`"))?;
    fs_err::remove_file(infrastructure.join(from))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use identity::Format as _;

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

    // A secret moved is sealed again at its new path from the key alone: the new file opens to
    // the same plaintext, and the old one is gone. The old path may be one no secret has, as a
    // file sealed at a path that is no longer a secret's; one outside the locket is refused.
    #[test]
    fn a_moved_secret_is_sealed_at_its_new_path() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        let root = Seed::<Root>::generate();
        let source = "users/dyl/home/.netrc.secret";
        let file = infrastructure.path().join(source);
        fs_err::create_dir_all(file.parent().expect("a directory")).expect("home/");
        let sealed = root.seal(&[source.as_bytes()], b"machine example.com");
        fs_err::write(&file, sealed.encode()).expect("sealed");
        let new: Secret = "users/dyl/secrets/netrc.secret".parse().expect("a secret");
        let from = Path::new(source);
        moved(&root, infrastructure.path(), from, &new).expect("moved");
        let opened = new.read(&root, infrastructure.path()).expect("opened");
        assert_eq!(opened.as_slice(), b"machine example.com");
        assert!(!file.exists());
        let own = Path::new("users/dyl/secrets/netrc.secret");
        assert!(moved(&root, infrastructure.path(), own, &new).is_err());

        let source = "services/cloudflare/token.secret";
        let file = infrastructure.path().join(source);
        fs_err::create_dir_all(file.parent().expect("a directory")).expect("services/");
        fs_err::write(&file, root.seal(&[source.as_bytes()], b"token").encode()).expect("sealed");
        let token: Secret = "accounts/cloudflare/token.secret"
            .parse()
            .expect("a secret");
        moved(&root, infrastructure.path(), Path::new(source), &token).expect("moved");
        let opened = token.read(&root, infrastructure.path()).expect("opened");
        assert_eq!(opened.as_slice(), b"token");

        let outside = Path::new("../elsewhere.secret");
        let refusal = moved(&root, infrastructure.path(), outside, &token).expect_err("outside");
        expect!["failed to open secret `../elsewhere.secret`: invalid `../elsewhere.secret`: expected a path inside the locket's directory"].assert_eq(&format!("{refusal:#}"));
    }
}
