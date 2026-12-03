//! `locket key export` and `locket key import`: the key as 24 words, for a copy on paper, and the
//! key restored from them. The words are printed to a terminal alone and read from one without
//! echo, so they reach no log, pipe or file; a key is never replaced.

use std::io::{self, IsTerminal as _};
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use identity::{Root, Seed};
use zeroize::Zeroizing;

use deploy::render::Help;

use crate::settings;

/// The words of a key on a line each of six, numbered from 1.
const ROW: usize = 6;

/// Prints the words of the key at the path [`settings::key`] names to standard output, which
/// is a terminal.
pub(crate) fn export() -> Result<()> {
    let out = io::stdout();
    let terminal = out.is_terminal().then(|| out.lock());
    words(&settings::key()?, terminal)
}

/// Restores the key at the path [`settings::key`] names from the words typed at the terminal.
pub(crate) fn import() -> Result<()> {
    let terminal = crate::terminal::is_terminal().then(|| rpassword::ConfigBuilder::new().build());
    restore(&settings::key()?, terminal)
}

/// Writes the words of the key at `path` to `out`, which is a terminal, as rows of numbered
/// words.
fn words(path: &Path, out: Option<impl io::Write>) -> Result<()> {
    let Some(mut out) = out else {
        bail!(Help::new(
            "the key's words are printed to a terminal alone",
            "run `locket key export` at a terminal, not into a pipe or a file"
        ));
    };
    let key = settings::read(path)?;
    let words = key.words();
    out.write_all(rows(&words).as_bytes())?;
    out.flush()?;
    eprintln!("id {}", key.id());
    deploy::render::advise("write the words on paper; whoever holds them holds the key");
    Ok(())
}

/// Returns `words` as lines of [`ROW`] numbered words.
fn rows(words: &str) -> Zeroizing<String> {
    let mut text = Zeroizing::new(String::new());
    for (index, word) in words.split(' ').enumerate() {
        let (number, column) = (index + 1, index % ROW);
        if column > 0 {
            text.push(' ');
        }
        text.push_str(&format!("{number:>2} {word:<8}"));
        if column == ROW - 1 {
            while text.ends_with(' ') {
                text.pop();
            }
            text.push('\n');
        }
    }
    text
}

/// Writes the key at `path` from the words read from `terminal`, without echo, creating the
/// directories above it; a key already there is refused before the words are asked for.
fn restore(path: &Path, terminal: Option<rpassword::Config>) -> Result<()> {
    let Some(terminal) = terminal else {
        bail!(Help::new(
            "the key's words are read at a terminal alone",
            "run `locket key import` at a terminal"
        ));
    };
    if path
        .try_exists()
        .with_context(|| format!("failed to read `{}`", path.display()))?
    {
        bail!(Help::new(
            format!("a key is at `{}` already", path.display()),
            "import restores a key where there is none; move the file away to restore another"
        ));
    }
    let typed = Zeroizing::new(rpassword::prompt_password_with_config(
        "the key's 24 words: ",
        terminal,
    )?);
    let key = Seed::<Root>::from_words(&typed).context("failed to read the words")?;
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs_err::create_dir_all(parent)?;
    }
    key.write_new(path)
        .with_context(|| format!("failed to write the key at `{}`", path.display()))?;
    eprintln!("restored the key at {}", path.display());
    eprintln!("id {}", key.id());
    Ok(())
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    /// A file holding the key `byte` repeated, in `dir`.
    fn keyed(dir: &Path, byte: u8) -> std::path::PathBuf {
        let path = dir.join("key");
        fs_err::write(&path, format!("{}\n", format!("{byte:02x}").repeat(32))).expect("a key");
        path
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

    // The words of a key are printed as four rows of six numbered words.
    #[test]
    fn the_words_are_printed_as_numbered_rows() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = keyed(dir.path(), 0x42);
        let mut printed = Vec::new();
        words(&path, Some(&mut printed)).expect("the words");
        expect![[r#"
             1 drastic   2 bamboo    3 mountain  4 loyal     5 category  6 cancel
             7 animal    8 embark    9 drastic  10 bamboo   11 mountain 12 loyal
            13 category 14 cancel   15 animal   16 embark   17 drastic  18 bamboo
            19 mountain 20 loyal    21 category 22 cancel   23 animal   24 embark
        "#]]
        .assert_eq(&String::from_utf8(printed).expect("text"));
    }

    // The words printed read back as the key, numbers removed.
    #[test]
    fn the_words_printed_restore_the_key() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = keyed(dir.path(), 0x42);
        let mut printed = Vec::new();
        words(&path, Some(&mut printed)).expect("the words");
        let typed: Vec<&str> = std::str::from_utf8(&printed)
            .expect("text")
            .split_whitespace()
            .filter(|word| word.parse::<usize>().is_err())
            .collect();

        let restored = dir.path().join("restored/key");
        restore(&restored, typing(&typed.join(" "))).expect("the key");
        assert_eq!(
            fs_err::read(&restored).expect("the key"),
            fs_err::read(&path).expect("the original")
        );
    }

    // A key restored from words is a file of the key's mode, in directories made for it.
    #[test]
    fn a_restored_key_is_private() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("config/locket/key");
        let key = Seed::<Root>::generate();
        restore(&path, typing(&key.words())).expect("the key");
        let mode = fs_err::metadata(&path)
            .expect("the file")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(Seed::<Root>::read(&path).expect("the key").id(), key.id());
    }

    // A key already at the path is refused before the words are asked for, and left as it is;
    // words that are no key write nothing.
    #[test]
    fn import_never_replaces_a_key_and_writes_none_from_bad_words() {
        let dir = tempfile::tempdir().expect("a directory");
        let held = keyed(dir.path(), 0x42);
        let before = fs_err::read(&held).expect("the key");
        let other = Seed::<Root>::generate();
        let refused = restore(&held, typing(&other.words())).expect_err("a key is there");
        assert!(refused.downcast_ref::<Help>().is_some(), "{refused:?}");
        assert_eq!(fs_err::read(&held).expect("the key"), before);

        let absent = dir.path().join("absent");
        let refused = restore(&absent, typing("abandon abandon")).expect_err("two words");
        assert!(
            matches!(
                refused.downcast_ref::<identity::Error>(),
                Some(identity::Error::Words(identity::Words::Count { found: 2 }))
            ),
            "{refused:?}"
        );
        assert!(!absent.exists());
    }

    // What a key's words refuse outside a terminal, over a key and without one, as the terminal
    // shows it.
    #[test]
    fn refusals_render() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = keyed(dir.path(), 0x42);
        let missing = dir.path().join("missing");
        let at = |text: String| text.replace(&dir.path().display().to_string(), "<dir>");
        let mut rendered = String::new();
        let mut note = |case: &str, error: anyhow::Error| {
            rendered.push_str(&format!(
                "{case}\n{}\n",
                at(deploy::render::rendered(&error))
            ));
        };
        note(
            "export into a pipe",
            words(&path, None::<Vec<u8>>).expect_err("no terminal"),
        );
        note(
            "export of no key",
            words(&missing, Some(Vec::new())).expect_err("no key"),
        );
        note(
            "import without a terminal",
            restore(&missing, None).expect_err("no terminal"),
        );
        note(
            "import over a key",
            restore(&path, typing("")).expect_err("a key"),
        );
        note(
            "import of a mistyped word",
            restore(
                &missing,
                typing(&format!("{} locket", ["abandon"; 23].join(" "))),
            )
            .expect_err("a word off the list"),
        );
        note(
            "import of a misplaced word",
            restore(
                &missing,
                typing(&format!("{} abandon", ["abandon"; 23].join(" "))),
            )
            .expect_err("a checksum"),
        );
        expect![[r#"
            export into a pipe
            the key's words are printed to a terminal alone
            help: run `locket key export` at a terminal, not into a pipe or a file
            export of no key
            no key at `<dir>/missing`
            help: create one with `locket new`
            import without a terminal
            the key's words are read at a terminal alone
            help: run `locket key import` at a terminal
            import over a key
            a key is at `<dir>/key` already
            help: import restores a key where there is none; move the file away to restore another
            import of a mistyped word
            failed to read the words

            Caused by:
                0: invalid words for a key
                1: word 24 is not on the list
            import of a misplaced word
            failed to read the words

            Caused by:
                0: invalid words for a key
                1: the words fail their checksum
        "#]]
        .assert_eq(&rendered);
    }
}
