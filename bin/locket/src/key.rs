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
/// new file at `path`, readable by its owner alone: on the locket's relay, as a provider stamps it
/// in a machine it makes. A person installs it where the host's module reads it.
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
    identity::file::create_new(path, 0o600, |file| file.write_all(&credential.to_bytes()))
        .with_context(|| format!("failed to write the credential `{}`", path.display()))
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
    use std::collections::BTreeMap;

    use expect_test::expect;
    use identity::Host;

    use super::*;

    // The 24 words print as four rows of six, numbered.
    #[test]
    fn words_print_as_numbered_rows() {
        let words: Vec<String> = (1..=24).map(|n| format!("w{n}")).collect();
        expect![[r#"
             1 w1        2 w2        3 w3        4 w4        5 w5        6 w6
             7 w7        8 w8        9 w9       10 w10      11 w11      12 w12
            13 w13      14 w14      15 w15      16 w16      17 w17      18 w18
            19 w19      20 w20      21 w21      22 w22      23 w23      24 w24
        "#]]
        .assert_eq(&rows(&words.join(" ")));
    }

    /// A terminal that types `line`.
    fn typing(line: &str) -> Option<rpassword::Config> {
        Some(
            rpassword::ConfigBuilder::new()
                .input_data(format!("{line}\n"))
                .output_discard()
                .build(),
        )
    }

    // A host's credential is the one the key derives on the locket's relay, written once: a file
    // at the path, or a host `locket.toml` does not state, is refused.
    #[test]
    fn a_host_s_credential_is_written_once_and_only_for_a_host_of_the_locket() {
        let directory = tempfile::tempdir().expect("a directory");
        let stated = serde_json::json!({
            "locket": { "name": "home", "relay": "relay.example.org" },
            "hosts": {
                "exeter": { "platform": "x86_64-linux", "roles": ["log"], "modules": [], "users": [] },
                "laptop": { "platform": "aarch64-darwin", "roles": [], "modules": [], "users": [] },
            },
        });
        let read = manifest::Read {
            file: manifest::Files::LOCKET.to_owned(),
            stated,
        };
        let lockets = BTreeMap::from([("home".to_owned(), read)]);
        let files = manifest::Files::parse(&lockets, [], []).expect("the locket");
        let locket = files.locket(None).expect("the locket");
        let root = Seed::<Root>::generate();
        let path = directory.path().join("laptop/locket");
        let laptop = Name::from_static("laptop");
        credential(&root, locket, &laptop, &path).expect("the credential is written");
        let written = Credential::<Host>::read(&path).expect("a credential");
        let names = Names {
            locket: Name::from_static("home"),
            host: laptop.clone(),
        };
        let derived = Credential::new(&root, names, locket.relay.clone());
        assert_eq!(written.to_bytes(), derived.to_bytes());
        let again = credential(&root, locket, &laptop, &path).expect_err("a file is there");
        let kind = again.downcast_ref::<io::Error>().map(io::Error::kind);
        assert_eq!(kind, Some(io::ErrorKind::AlreadyExists), "{again:#}");
        let other = directory.path().join("york");
        let york = Name::from_static("york");
        assert!(credential(&root, locket, &york, &other).is_err());
        assert!(!other.exists());
    }

    // The words printed, numbers removed, restore the key, in directories made for it.
    #[test]
    fn the_words_printed_restore_the_key() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("key");
        let key = Seed::<Root>::create_new(&path).expect("a key");
        let mut printed = Vec::new();
        words(&path, Some(&mut printed)).expect("the words");
        let typed: Vec<&str> = std::str::from_utf8(&printed)
            .expect("text")
            .split_whitespace()
            .filter(|word| word.parse::<usize>().is_err())
            .collect();
        let restored = directory.path().join("config/locket/key");
        restore(&restored, typing(&typed.join(" "))).expect("the key");
        let read = Seed::<Root>::read(&restored).expect("the key restored");
        assert_eq!(read.id(), key.id());
    }

    // Words print to a terminal alone and are read from one alone; a key already at the path is
    // refused before the words are asked for, and left as it is; words that are no key write
    // nothing.
    #[test]
    fn import_never_replaces_a_key_and_words_reach_no_pipe() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join("key");
        let held = Seed::<Root>::create_new(&path).expect("a key");
        assert!(words(&path, None::<Vec<u8>>).is_err());
        let absent = directory.path().join("absent");
        assert!(restore(&absent, None).is_err());
        let other = Seed::<Root>::generate();
        assert!(restore(&path, typing(&other.words())).is_err());
        assert_eq!(Seed::<Root>::read(&path).expect("the key").id(), held.id());
        let refused = restore(&absent, typing("abandon abandon")).expect_err("two words");
        assert!(
            matches!(
                refused.downcast_ref::<identity::Error>(),
                Some(identity::Error::Mnemonic(_))
            ),
            "{refused:?}"
        );
        assert!(!absent.exists());
    }
}
