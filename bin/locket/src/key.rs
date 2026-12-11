//! The key, the root seed, in the file at `$LOCKET_KEY_FILE` or `~/.config/locket/key`: `locket key export` prints it as 24 words, for a copy on paper, and `locket key
//! import` restores it from them. The words are printed to a terminal alone and read from one
//! without echo, so they reach no log, pipe or file; a key is never replaced. `locket new` makes
//! the key where there is none ([`ensure`]). `locket key credential` writes a host's credential,
//! which the key derives, for a machine that exists: one no provider makes and stamps.

use std::io::{self, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use identity::{Credential, Names, Root, Seed};
use schema::Name;
use zeroize::Zeroizing;

/// The variable that names the key's file.
const VARIABLE: &str = "LOCKET_KEY_FILE";

/// Returns the path of the key's file: `$LOCKET_KEY_FILE`, or `~/.config/locket/key`.
///
/// # Errors
///
/// Returns an error where neither `$LOCKET_KEY_FILE` nor the home directory is known.
pub(crate) fn path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os(VARIABLE) {
        return Ok(path.into());
    }
    let home = std::env::home_dir().context("no home directory, and no `$LOCKET_KEY_FILE`")?;
    Ok(home.join(".config/locket/key"))
}

/// Reads the key.
///
/// # Errors
///
/// Returns an error where the file does not read or holds no key.
pub fn read() -> Result<Seed<Root>> {
    let path = path()?;
    Seed::<Root>::read(&path)
        .with_context(|| format!("failed to read the key `{}`", path.display()))
}

/// Makes the key in a new file where there is none, and prints its path and id; leaves one
/// there as it is.
///
/// # Errors
///
/// Returns an error where the path does not read, or the file does not write.
pub(crate) fn ensure() -> Result<()> {
    let path = path()?;
    let held = path
        .try_exists()
        .with_context(|| format!("failed to read `{}`", path.display()))?;
    if held {
        return Ok(());
    }
    let root = Seed::<Root>::create_new(&path)
        .with_context(|| format!("failed to make the key `{}`", path.display()))?;
    eprintln!("made the key {}", path.display());
    eprintln!("id {}", root.id());
    Ok(())
}

/// Writes the credential of the host `host` of the locket `locket`, which `root` derives, to a
/// new file at `path`, readable by its owner alone: on the locket's relay, as a provider writes it
/// for a machine it makes. A person installs it at [`Credential::PATH`] of a NixOS host it brings.
///
/// # Errors
///
/// Returns an error where the locket states no host `host`, and an I/O error, of kind
/// [`AlreadyExists`](io::ErrorKind::AlreadyExists) where a file is at `path`.
pub fn credential(
    root: &Seed<Root>,
    locket: &manifest::Locket,
    host: &Name,
    path: &Path,
) -> Result<()> {
    if !locket.hosts.contains_key(host) {
        bail!("`{host}` is no host of the locket `{}`", locket.name);
    }
    let names = Names {
        locket: locket.name.clone(),
        host: host.clone(),
    };
    let credential = Credential::new(root, names, locket.relay.clone());
    let write = || -> io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt as _;

        let mut file = std::fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(&credential.to_bytes())?;
        file.sync_all()
    };
    write().with_context(|| format!("failed to write the credential `{}`", path.display()))
}

/// Prints the words of the key to standard output, which is a terminal, as rows of numbered
/// words, and its id to standard error.
///
/// # Errors
///
/// Returns an error where standard output is no terminal, or the key does not read.
pub fn export() -> Result<()> {
    let out = io::stdout();
    let terminal = out.is_terminal().then(|| out.lock());
    words(&path()?, terminal)
}

/// Restores the key from the words typed at the terminal, where no key is.
///
/// # Errors
///
/// Returns an error where standard input is no terminal, a key is at the key's path, the words
/// are no key, or the file does not write.
pub fn import() -> Result<()> {
    let terminal = io::stdin()
        .is_terminal()
        .then(|| rpassword::ConfigBuilder::new().build());
    restore(&path()?, terminal)
}

/// Writes the words of the key at `path` to `out`, which is a terminal, as rows of numbered words.
fn words(path: &Path, out: Option<impl io::Write>) -> Result<()> {
    let Some(mut out) = out else {
        bail!("the key's words print to a terminal alone");
    };
    let key = Seed::<Root>::read(path)
        .with_context(|| format!("failed to read the key `{}`", path.display()))?;
    out.write_all(rows(&key.words()).as_bytes())?;
    out.flush()?;
    eprintln!("id {}", key.id());
    Ok(())
}

/// Writes the key at `path` from the words read from `terminal`, without echo, making the
/// directories above it; a key already there is refused before the words are asked for.
fn restore(path: &Path, terminal: Option<rpassword::Config>) -> Result<()> {
    let Some(terminal) = terminal else {
        bail!("the key's words are read at a terminal alone");
    };
    let held = path
        .try_exists()
        .with_context(|| format!("failed to read `{}`", path.display()))?;
    if held {
        bail!("a key is at `{}` already", path.display());
    }
    let typed = Zeroizing::new(rpassword::prompt_password_with_config(
        "the key's 24 words: ",
        terminal,
    )?);
    let key = Seed::<Root>::from_words(&typed).context("failed to read the words")?;
    key.write_new(path)
        .with_context(|| format!("failed to write the key `{}`", path.display()))?;
    eprintln!("restored the key {}", path.display());
    eprintln!("id {}", key.id());
    Ok(())
}

/// The words of a key on each line of [`rows`].
const ROW: usize = 6;

/// Returns `words`, separated by spaces, as lines of [`ROW`] words numbered from 1.
fn rows(words: &str) -> Zeroizing<String> {
    let mut text = Zeroizing::new(String::new());
    for (index, word) in words.split(' ').enumerate() {
        let column = index % ROW;
        if column > 0 {
            text.push(' ');
        }
        text.push_str(&format!("{:>2} {word:<8}", index + 1));
        if column == ROW - 1 {
            while text.ends_with(' ') {
                text.pop();
            }
            text.push('\n');
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use identity::{Root, Seed};

    use super::{rows, words};

    #[test]
    fn key_export_refuses_a_non_terminal() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("key");
        let key = Seed::<Root>::create_new(&path).expect("a key");
        assert!(words(&path, None::<Vec<u8>>).is_err());
        let mut terminal = Vec::new();
        words(&path, Some(&mut terminal)).expect("the words");
        assert_eq!(terminal, rows(&key.words()).as_bytes());
    }
}
