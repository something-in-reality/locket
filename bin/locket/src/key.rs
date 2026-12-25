//! The locket's key, and what it makes: a host's credential, and the passwords of its components.

use std::io::Write;
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use identity::{Credential, Host, Id, Root, Seed};
use schema::declaration::{self, Declaration, Platform, Signed};
use schema::{Name, native};
use zeroize::Zeroizing;

use crate::change::{Evaluated, changes};
use crate::files::{self, Within};
use crate::line::Line;
use crate::{Exit, Machine, Refusal};

const CREDENTIAL: &str = "locket.cred";

/// A host's first declaration, under the name that its kernel stores it by.
const DECLARATIONS: &str = "declarations";

pub(crate) fn read(machine: &Machine) -> Result<Seed<Root>> {
    let path = &machine.key.clone()?;
    Seed::<Root>::read(path).with_context(|| format!("failed to read key `{}`", path.display()))
}

pub(crate) fn held(machine: &Machine) -> Result<Option<Seed<Root>>> {
    let Ok(path) = &machine.key else {
        return Ok(None);
    };
    let exists = path.try_exists();
    let exists = exists.with_context(|| format!("failed to read `{}`", path.display()))?;
    exists.then(|| read(machine)).transpose()
}

pub(crate) fn ensure(machine: &Machine) -> Result<()> {
    let path = &machine.key.clone()?;
    if held(machine)?.is_some() {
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

/// Writes what `host` needs to start with nobody to ask: its credential, and the files' declaration
/// signed with the locket's key, which is the same for every host. That has no resources of a provider, nor
/// the credentials of machines that one makes, which wait for a deploy that shows them. A sealed file that
/// does not name its readers is sealed again first.
pub(crate) async fn credential(
    machine: &Machine,
    within: Within<'_>,
    host: &Name,
    directory: &Path,
) -> Result<Exit> {
    let root = read(machine)?;
    let mut evaluated = Evaluated::read(machine, within).await?;
    let directory = machine.working.join(directory);
    files::outside(&evaluated.directory, &directory, "the host's credential")?;
    let locket = evaluated.files.locket.clone();
    let Some(configured) = locket.hosts.get(host) else {
        bail!("no host `{host}` in locket `{}`", locket.name);
    };
    let declared = evaluated.declare(Some(&root), None);
    let (declaration, _) = declared.map_err(Refusal::Manifest)?;
    let sealed = evaluated.seal(machine, Some(&root), None, declaration);
    let (mut declaration, stale) = sealed.await?;
    declaration.resources.clear();
    for component in declaration.components.values_mut() {
        for host in locket.hosts.keys() {
            component.sealed.remove(&declaration::credential(host));
        }
    }
    for line in stale.write()? {
        writeln!(machine.terminal.err(), "{line}")?;
    }
    let Signed { envelope, body } = Signed::draft(&declaration, None);
    let envelope = envelope.sign(None, &root.child(&locket.name));
    let signed = Signed { envelope, body };
    let credential = locket.credential(&root, host);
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
    let (at, state) = match configured.platform {
        Platform::Aarch64Darwin => (
            Credential::<Host>::DARWIN_PATH,
            "/Library/Application Support/locket/state",
        ),
        _ => (Credential::<Host>::PATH, "/var/lib/locket"),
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
        if !changes(&running, &deployed, &evaluated.inputs()).is_empty() {
            let text = format!(
                "the files differ from what this machine runs, and {host} begins with them until \
                 another host answers it"
            );
            writeln!(machine.terminal.err(), "{}", Line::note(text))?;
        }
    }
    Ok(Exit::Converged)
}

/// Returns the declaration that this machine runs, if its `locketd` answers with one of this release.
pub(crate) async fn running(machine: &Machine) -> Option<Declaration> {
    let declared = machine.locketd().declared(None).await.ok()?;
    declared.last()?.read().ok()
}

pub(crate) fn secret(
    machine: &Machine,
    locket: &Name,
    of: &schema::Path,
    name: &str,
) -> Result<Exit> {
    let Some(component) = &of.component else {
        bail!("`{of}` names no component, as `{of}/nixos` does");
    };
    let host = read(machine)?.child(locket).child(&of.host);
    let secret = host.component(component).password(name);
    let mut out = machine.terminal.out();
    writeln!(out, "{}", *secret)?;
    out.flush()?;
    Ok(Exit::Converged)
}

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

pub(crate) async fn import(machine: &Machine) -> Result<Exit> {
    let path = &machine.key.clone()?;
    if held(machine)?.is_some() {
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

const ROW: usize = 6;

/// Returns `words` in numbered lines, in a string that never grows, so that no copy of them is left
/// behind.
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
