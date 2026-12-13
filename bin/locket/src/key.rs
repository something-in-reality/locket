//! The key, the root seed, in the machine's key file ([`Machine::key`]): `locket key export`
//! prints it as 24 words, for a copy on paper, and `locket key import` restores it from them. The
//! words are printed to a terminal alone and read from one without echo, so they reach no log,
//! pipe or file; a key is never replaced. `locket new` makes the key where there is none
//! ([`ensure`]). `locket key credential` writes a host's credential, which the key derives, for a
//! machine that exists: one no provider makes and stamps.

use std::io::{self, Write};
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use identity::{Credential, Id, Names, Root, Seed};
use zeroize::Zeroizing;

use crate::line::Line;
use crate::operator::Within;
use crate::{Exit, HostRef, Machine};

/// Reads the key of `machine`.
///
/// # Errors
///
/// Returns an error where the file does not read or holds no key.
pub(crate) fn read(machine: &Machine) -> Result<Seed<Root>> {
    let path = &machine.key.clone()?;
    Seed::<Root>::read(path).with_context(|| format!("failed to read key `{}`", path.display()))
}

/// Makes the key of `machine` in a new file where there is none, and writes its path and id to
/// the terminal; leaves one there as it is.
///
/// # Errors
///
/// Returns an error where the path does not read, or the file does not write.
pub(crate) fn ensure(machine: &Machine) -> Result<()> {
    let path = &machine.key.clone()?;
    let held = path
        .try_exists()
        .with_context(|| format!("failed to read `{}`", path.display()))?;
    if held {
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

/// Writes the credential of the host `host`, of the locket of the files `within` finds, which the
/// key of `machine` derives, to a new file at `path` of its working directory, readable by its
/// owner alone: on the locket's relay, as a provider writes it for a machine it makes. A person
/// installs it at [`Credential::PATH`], on the ESP of a NixOS host it brings.
///
/// # Errors
///
/// Returns the errors of the files, an error where the locket states no host `host`, and an I/O
/// error, of kind [`AlreadyExists`](io::ErrorKind::AlreadyExists) where a file is at `path`.
pub(crate) async fn credential(
    machine: &Machine,
    within: &Within,
    host: &HostRef,
    path: &Path,
) -> Result<Exit> {
    let opened = within.opened(machine, host.locket.as_ref()).await?;
    let locket = &opened.locket;
    let root = read(machine)?;
    if !locket.hosts.contains_key(&host.host) {
        bail!("no host `{}` in locket `{}`", host.host, locket.name);
    }
    let names = Names {
        locket: locket.name.clone(),
        host: host.host.clone(),
    };
    let credential = Credential::new(&root, names, locket.relay.clone());
    let file = machine.working.join(path);
    let write = || -> io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt as _;

        let mut file = std::fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)?;
        file.write_all(&credential.to_bytes())?;
        file.sync_all()
    };
    write().with_context(|| format!("failed to write credential `{}`", path.display()))?;
    let line = Line::status(
        "Created",
        format!("credential for {host} at {}", path.display()),
    );
    writeln!(machine.terminal.err(), "{line}")?;
    Ok(Exit::Converged)
}

/// Writes the words of the key of `machine` to `out`, where its terminal shows standard output,
/// as rows of numbered words, and its id to standard error.
///
/// # Errors
///
/// Returns an error where standard output is no terminal, or the key does not read.
pub(crate) fn export(machine: &Machine, out: &mut (dyn Write + Send)) -> Result<Exit> {
    let terminal = machine.terminal.is_terminal().then_some(out);
    let id = words(&machine.key.clone()?, terminal)?;
    writeln!(
        machine.terminal.err(),
        "{}",
        Line::note(format!("key id {id}"))
    )?;
    Ok(Exit::Converged)
}

/// Restores the key of `machine` from the words typed at its terminal, without echo, where no
/// key is.
///
/// # Errors
///
/// Returns an error where a key is at the key's path, standard input is no terminal, the words
/// are no key, or the file does not write.
pub(crate) async fn import(machine: &Machine) -> Result<Exit> {
    let path = &machine.key.clone()?;
    let held = path
        .try_exists()
        .with_context(|| format!("failed to read `{}`", path.display()))?;
    if held {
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

/// Writes the words of the key at `path` to `out`, which is a terminal, as rows of numbered
/// words; returns its id.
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
        assert!(words(&path, None).is_err());
        let mut terminal = Vec::new();
        let id = words(&path, Some(&mut terminal)).expect("the words");
        assert_eq!(
            (terminal, id),
            (rows(&key.words()).as_bytes().to_vec(), key.id())
        );
    }
}
