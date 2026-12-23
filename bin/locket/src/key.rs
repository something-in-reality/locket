//! The key (the root seed), stored in the machine's key file ([`Machine::key`]).
//!
//! `locket key export` prints the key as 24 words for a paper copy, and `locket key import`
//! restores it from those words. The words are only printed to a terminal and are read from a
//! terminal without echo, so they never reach a log, pipe or file. An existing key is never
//! replaced. `locket new` creates the key if none exists ([`ensure`]). `locket key credential`
//! writes a host's first files, its credential and a declaration signed with the key, for a machine
//! that no provider creates and stamps. `locket key secret` prints a host's derived secret, which
//! needs the key and the names of the locket, the host and the secret alone, so it is read again on
//! any machine, such as to restore a host's backup elsewhere.
//!
//! The key is on the machine where a person made or restored it, and nothing else needs it there: a
//! command that can do without it does ([`held`]).

use std::io::Write;
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use identity::{Credential, Host, Id, Root, Seed};
use manifest::{Class, SecretName};
use schema::declaration::{Declaration, Signed};
use schema::{Name, native};
use zeroize::Zeroizing;

use crate::change::{Evaluated, changes};
use crate::line::Line;
use crate::{Exit, Machine, Refusal, files};

/// The file of a host's credential among its first files.
const CREDENTIAL: &str = "locket.cred";

/// The file of a host's declaration among its first files, which its kernel stores under the same
/// name.
const DECLARATIONS: &str = "declarations";

/// Reads the key of `machine`.
///
/// # Errors
///
/// Returns an error if the file cannot be read or does not contain a key.
pub(crate) fn read(machine: &Machine) -> Result<Seed<Root>> {
    let path = &machine.key.clone()?;
    Seed::<Root>::read(path).with_context(|| format!("failed to read key `{}`", path.display()))
}

/// Reads the key of `machine`, or returns `None` if it has none.
///
/// # Errors
///
/// Returns an error if the file cannot be read or does not contain a key.
pub(crate) fn held(machine: &Machine) -> Result<Option<Seed<Root>>> {
    let Ok(path) = &machine.key else {
        return Ok(None);
    };
    let exists = path.try_exists();
    let exists = exists.with_context(|| format!("failed to read `{}`", path.display()))?;
    exists.then(|| read(machine)).transpose()
}

/// Creates the key of `machine` in a new file if none exists, and writes its path and id to the
/// terminal. An existing key is left unchanged.
///
/// # Errors
///
/// Returns an error if the path cannot be checked or the file cannot be written.
pub(crate) fn ensure(machine: &Machine) -> Result<()> {
    let path = &machine.key.clone()?;
    let exists = path
        .try_exists()
        .with_context(|| format!("failed to read `{}`", path.display()))?;
    if exists {
        return Ok(());
    }
    let root = Seed::<Root>::create_new(path)
        .with_context(|| format!("failed to create key `{}`", path.display()))?;
    let line = Line::status(
        "Created",
        format!("key {} (id {})", path.display(), root.id()),
    );
    writeln!(machine.terminal.err(), "{line}")?;
    Ok(())
}

/// Writes everything `host`, of the locket whose files `within` finds, needs to start with nobody to
/// ask to the directory `directory`, relative to the machine's working directory: its credential,
/// [`CREDENTIAL`], and the files' declaration signed with the locket's key, [`DECLARATIONS`], as a
/// kernel stores it. The declaration is the locket's first, of serial 1, and the same files make the
/// same bytes for each host. Only their owner can read the two files. Writes a note of where a person
/// installs them, and one where this machine runs something else than the files say, which the host
/// begins with until another hands it that.
///
/// # Errors
///
/// Returns an error if the files cannot be read or the locket declares no host `host`, and an I/O
/// error of kind [`AlreadyExists`](std::io::ErrorKind::AlreadyExists) if the directory has either file.
pub(crate) async fn credential(
    machine: &Machine,
    within: Option<&Path>,
    host: &Name,
    directory: &Path,
) -> Result<Exit> {
    let root = read(machine)?;
    let evaluated = Evaluated::read(machine, within).await?;
    let locket = &evaluated.files.locket;
    let Some(configured) = locket.hosts.get(host) else {
        bail!("no host `{host}` in locket `{}`", locket.name);
    };
    let declared = evaluated.declare(Some(&root), None);
    let (declaration, _) = declared.map_err(Refusal::Manifest)?;
    let Signed { envelope, body } = Signed::draft(&declaration, None, evaluated.format());
    let envelope = envelope.sign(None, &root.child(&locket.name));
    let signed = Signed { envelope, body };
    let credential = locket.credential(&root, host);
    let directory = machine.working.join(directory);
    let write = |name: &str, bytes: &[u8]| -> Result<()> {
        use std::os::unix::fs::OpenOptionsExt as _;

        let path = directory.join(name);
        let mut options = std::fs::File::options();
        let file = options.write(true).create_new(true).mode(0o600).open(&path);
        file.and_then(|mut file| file.write_all(bytes).and_then(|()| file.sync_all()))
            .with_context(|| format!("failed to write `{}`", path.display()))
    };
    std::fs::create_dir_all(&directory)
        .with_context(|| format!("failed to create `{}`", directory.display()))?;
    write(CREDENTIAL, &credential.to_bytes())?;
    write(DECLARATIONS, &schema::encode(&vec![signed]))?;
    let line = Line::status(
        "Created",
        format!("first files of {host} in {}", directory.display()),
    );
    let (at, state) = match Class::from(configured.platform) {
        Class::Darwin => (
            Credential::<Host>::DARWIN_PATH,
            "/Library/Application Support/locket/state",
        ),
        Class::Nixos => (Credential::<Host>::PATH, "/var/lib/locket"),
    };
    let installed = format!(
        "install them on {host} before its `locketd` starts: `{CREDENTIAL}` at `{at}`, and \
         `{DECLARATIONS}` at `{state}/{}/{DECLARATIONS}`",
        native::KERNEL,
    );
    writeln!(machine.terminal.err(), "{line}\n{}", Line::note(installed))?;
    if let Some(running) = running(machine).await {
        let deployed = evaluated.declare(Some(&root), Some(&running));
        let (deployed, _) = deployed.map_err(Refusal::Manifest)?;
        if !changes(&running, &deployed).is_empty() {
            let text = format!(
                "the files differ from what this machine runs, and {host} begins with them until \
                 another host answers it"
            );
            writeln!(machine.terminal.err(), "{}", Line::note(text))?;
        }
    }
    Ok(Exit::Converged)
}

/// Returns the newest declaration that `machine` has, or `None` where it is no host, or has one
/// that this release does not read.
async fn running(machine: &Machine) -> Option<Declaration> {
    let declared = machine.locketd().declared(None).await.ok()?;
    declared.last()?.read().ok()
}

/// Writes the secret `name` that the key of `machine` derives for `host` to the terminal's output, and a
/// newline: the file that `nixos` or `nix-darwin` places for the host's `locket.derivedSecrets`
/// of that name. The files that `within` finds are read only for the locket's name.
///
/// # Errors
///
/// Returns an error if the key or the files cannot be read.
pub(crate) async fn secret(
    machine: &Machine,
    within: Option<&Path>,
    host: &Name,
    name: &SecretName,
) -> Result<Exit> {
    let directory = files::directory(machine, within)?;
    let locket = machine.nix().locket(&directory).await;
    let locket = read(machine)?.child(&locket.map_err(Refusal::Nix)?.name);
    let secret = locket.child(host).password(name.as_str());
    let mut out = machine.terminal.out();
    writeln!(out, "{}", *secret)?;
    out.flush()?;
    Ok(Exit::Converged)
}

/// Writes the words of the key of `machine` as rows of numbered words, if standard output is a
/// terminal, and writes the key's id to standard error.
///
/// # Errors
///
/// Returns an error if standard output is not a terminal or the key cannot be read.
pub(crate) fn export(machine: &Machine) -> Result<Exit> {
    let mut out = machine.terminal.out();
    let terminal: Option<&mut (dyn Write + Send)> = match machine.terminal.is_terminal() {
        true => Some(&mut *out),
        false => None,
    };
    let id = words(&machine.key.clone()?, terminal)?;
    writeln!(
        machine.terminal.err(),
        "{}",
        Line::note(format!("key id {id}"))
    )?;
    Ok(Exit::Converged)
}

/// Restores the key of `machine` from words typed at its terminal without echo, if no key
/// exists.
///
/// # Errors
///
/// Returns an error if a key already exists at the key's path, standard input is not a
/// terminal, the words are not a valid key, or the file cannot be written.
pub(crate) async fn import(machine: &Machine) -> Result<Exit> {
    let path = &machine.key.clone()?;
    let exists = path
        .try_exists()
        .with_context(|| format!("failed to read `{}`", path.display()))?;
    if exists {
        bail!("key `{}` already exists", path.display());
    }
    let typed = machine
        .line("enter the key's 24 words: ".to_owned(), false)
        .await?;
    let Some(typed) = typed else {
        bail!("cannot read the key's words: standard input is not a terminal");
    };
    let key = Seed::<Root>::from_words(&typed).context("failed to read the key's words")?;
    key.write_new(path)
        .with_context(|| format!("failed to write key `{}`", path.display()))?;
    let line = Line::status(
        "Restored",
        format!("key {} (id {})", path.display(), key.id()),
    );
    writeln!(machine.terminal.err(), "{line}")?;
    Ok(Exit::Converged)
}

/// Writes the words of the key at `path` to the terminal `out` as rows of numbered words, and
/// returns the key's id. Returns an error if `out` is `None`, meaning it is not a terminal.
fn words(path: &Path, out: Option<&mut (dyn Write + Send)>) -> Result<Id<Root>> {
    let Some(out) = out else {
        bail!("refusing to print the key's words: standard output is not a terminal");
    };
    let key = Seed::<Root>::read(path)
        .with_context(|| format!("failed to read key `{}`", path.display()))?;
    out.write_all(rows(&key.words()).as_bytes())?;
    out.flush()?;
    Ok(key.id())
}

/// The number of words on each line of [`rows`].
const ROW: usize = 6;

/// Returns `words`, separated by spaces, as lines of [`ROW`] words numbered from 1. The words are
/// written only into the returned string, which is zeroized when dropped and reserved up front
/// ([`reserved`]), so it never grows and leaves no copy of the words behind.
fn rows(words: &str) -> Zeroizing<String> {
    use std::fmt::Write as _;

    let mut text = Zeroizing::new(String::with_capacity(reserved(words)));
    for (index, word) in words.split(' ').enumerate() {
        let column = index % ROW;
        if column > 0 {
            text.push(' ');
        }
        write!(text, "{:>2} {word:<8}", index + 1).expect("a string accepts every write");
        if column == ROW - 1 {
            while text.ends_with(' ') {
                text.pop();
            }
            text.push('\n');
        }
    }
    text
}

/// Returns the most bytes [`rows`] writes for `words`: each word's letters, padded to 8, with
/// its number, a space after the number and a separator after the word.
fn reserved(words: &str) -> usize {
    words.len() + words.split(' ').count() * (8 + 4)
}

#[cfg(test)]
mod tests {
    use identity::{Root, Seed};

    use super::{reserved, rows, words};

    #[test]
    fn the_words_rows_are_written_into_a_string_that_never_grows() {
        let words = Seed::<Root>::generate().words();
        let written = rows(&words);
        assert_eq!(written.capacity(), reserved(&words));
    }

    #[test]
    fn key_export_refuses_a_non_terminal() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("key");
        let key = Seed::<Root>::create_new(&path).expect("a key");
        assert!(words(&path, None).is_err());
        let mut terminal = Vec::new();
        let id = words(&path, Some(&mut terminal)).expect("the words");
        assert_eq!(
            (terminal, id),
            (rows(&key.words()).as_bytes().to_vec(), key.id())
        );
    }
}
