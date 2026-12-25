use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use identity::{Locket, Root, Seed};
use manifest::{Files, SecretFile};
use schema::declaration::Declaration;
use schema::key::Open;
use schema::{Name, Path as Reader};
use seal::{Recipients, Sealed, recipient};
use tokio::io::AsyncWriteExt as _;
use zeroize::Zeroizing;

use crate::change::{Evaluated, listed};
use crate::line::{Line, Mark};
use crate::{Exit, Machine, Refusal, key};

/// What a person says of the locket that a command is for: its directory, and its name there.
#[derive(Debug)]
pub(crate) struct Within<'a> {
    pub(crate) directory: Option<&'a Path>,
    pub(crate) locket: Option<Name>,
}

/// A locket's directory, and its name where the person says it.
#[derive(Debug)]
pub(crate) struct Directory {
    pub(crate) path: PathBuf,
    locket: Option<Name>,
}

impl Within<'_> {
    /// Returns the nearest directory that has the file of a locket.
    pub(crate) fn find(self, machine: &Machine) -> Result<Directory> {
        let working = machine
            .working
            .join(self.directory.unwrap_or(Path::new("")));
        let working = std::path::absolute(&working)
            .with_context(|| format!("failed to find `{}`", working.display()))?;
        let mut searched = match self.directory {
            Some(_) => working.ancestors().take(1),
            None => working.ancestors().take(usize::MAX),
        };
        let found = searched.find(|directory| has_locket(directory));
        Ok(Directory {
            path: found.ok_or(Refusal::Unfound)?.to_owned(),
            locket: self.locket,
        })
    }
}

impl Directory {
    /// Returns the attribute of the directory's flake that is the locket, as this platform builds it: with its
    /// leading dot and its platform, since nix forgets the first evaluation of a shorter one, which it has to
    /// search for.
    pub(crate) fn attribute(&self) -> String {
        let directory = self.path.display();
        let system = match std::env::consts::OS {
            "macos" => "darwin",
            system => system,
        };
        let built = format!(
            "{directory}#.legacyPackages.{}-{system}",
            std::env::consts::ARCH
        );
        match &self.locket {
            Some(locket) => format!("{built}.lockets.{locket}"),
            None => format!("{built}.printed"),
        }
    }
}

/// Refuses `path`, where the command would write `what`, if it is in the locket's `directory`: nix copies
/// that to its store, which every user of the machine reads.
pub(crate) fn outside(directory: &Path, path: &Path, what: &'static str) -> Result<()> {
    let path = std::path::absolute(path)
        .with_context(|| format!("failed to find `{}`", path.display()))?;
    // What is not there yet comes to be in the nearest directory that is.
    let there = path.ancestors().find_map(|it| it.canonicalize().ok());
    let directory = directory
        .canonicalize()
        .with_context(|| format!("failed to find `{}`", directory.display()))?;
    match there.is_some_and(|there| there.starts_with(&directory)) {
        true => Err(Refusal::Inside {
            what,
            path,
            directory,
        }
        .into()),
        false => Ok(()),
    }
}

fn has_locket(directory: &Path) -> bool {
    let chain = std::fs::read_dir(directory.join(Files::CHAIN));
    let mut chain = chain.into_iter().flatten().flatten();
    directory.join(Files::LOCKET).is_file()
        || chain.any(|entry| entry.path().extension().is_some_and(|it| it == "nix"))
}

/// Reads each file whose name ends in `.secret`, but for those in a hidden directory beside the locket's
/// file, such as `.git`.
pub(crate) fn read(directory: &Path, locket: manifest::Locket) -> Result<Files> {
    let mut sealed = BTreeMap::new();
    let mut unread = vec![String::new()];
    while let Some(relative) = unread.pop() {
        let path = directory.join(&relative);
        let failed = || format!("failed to read `{}`", path.display());
        for entry in std::fs::read_dir(&path).with_context(failed)? {
            let entry = entry.with_context(failed)?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let below = match relative.as_str() {
                "" => name.to_string(),
                _ => format!("{relative}/{name}"),
            };
            if entry.file_type().with_context(failed)?.is_dir() {
                if !(relative.is_empty() && name.starts_with('.')) {
                    unread.push(below);
                }
            } else if name.ends_with(SecretFile::SUFFIX) {
                let value = open(directory, Path::new(&below))?;
                sealed.insert(below, value);
            }
        }
    }
    Ok(Files::new(locket, sealed).map_err(Refusal::Manifest)?)
}

fn open(directory: &Path, path: &Path) -> Result<Sealed> {
    let bytes = std::fs::read(directory.join(path));
    let bytes = bytes.with_context(|| format!("failed to read `{}`", path.display()))?;
    let sealed = Sealed::try_from(bytes);
    Ok(sealed.map_err(|error| Refusal::Unsealed(path.to_owned(), error))?)
}

/// What opens the sealed files of a locket.
pub(crate) struct Opener<'a> {
    machine: &'a Machine,
    locket: Name,
    /// The locket's own seed, or `None` where this machine's `locketd` opens them.
    seed: Option<Seed<Locket>>,
}

impl Opener<'_> {
    pub(crate) fn new(machine: &Machine, locket: Name) -> Result<Opener<'_>> {
        let seed = key::held(machine)?.map(|root| root.child(&locket));
        let own = machine.host_file()?.filter(|own| own.locket != locket);
        match own {
            Some(own) if seed.is_none() => Err(Refusal::Elsewhere(own.locket, locket).into()),
            _ => Ok(Opener {
                machine,
                locket,
                seed,
            }),
        }
    }

    /// Returns what `sealed`, the file at `path`, holds.
    pub(crate) async fn open(&self, path: String, sealed: &Sealed) -> Result<Zeroizing<Vec<u8>>> {
        let opened = match &self.seed {
            Some(seed) => (sealed.open(seed))
                .map_err(|error| schema::Error::Reject(schema::Report::new(&error).to_string())),
            None => {
                let sealed = sealed.as_bytes().to_vec();
                let answer = self.machine.locketd().call(None, Open { sealed }).await;
                answer.map(|answer| Zeroizing::new(answer.value))
            }
        };
        Ok(opened.map_err(|error| Refusal::Unopened(path, self.locket.clone(), error))?)
    }
}

/// The hosts of a locket as one seals to them.
struct Hosts {
    recipients: Recipients,
    /// Each host with a user.
    used: BTreeSet<Reader>,
}

impl Hosts {
    /// Returns the hosts that `files` have, by the locket's key, or else those of the declaration that this
    /// machine runs.
    async fn read(
        machine: &Machine,
        files: &manifest::Locket,
        seed: Option<&Seed<Locket>>,
    ) -> Result<Hosts> {
        if let Some(seed) = seed {
            let hosts = files.hosts.keys();
            let hosts = hosts.map(|name| (name.clone(), recipient(&seed.child(name))));
            let used = files
                .hosts
                .iter()
                .filter(|(_, host)| !host.users.is_empty());
            return Ok(Hosts {
                recipients: Recipients {
                    locket: recipient(seed),
                    hosts: hosts.collect(),
                },
                used: used.map(|(name, _)| Reader::from(name.clone())).collect(),
            });
        }
        let declared = machine.locketd().declared(None).await;
        let newest = declared.map_err(Refusal::Locketd)?.pop();
        let newest = newest.ok_or(Refusal::Undeclared)?;
        let running = newest.read().map_err(|_| {
            let serial = newest.envelope.serial;
            Refusal::Keyless(format!("another release of locket made deploy {serial}"))
        })?;
        let used = running
            .hosts
            .iter()
            .filter(|(_, host)| !host.users.is_empty());
        Ok(Hosts {
            recipients: recipients(&running)?,
            used: used.map(|(name, _)| Reader::from(name.clone())).collect(),
        })
    }
}

pub(crate) fn recipients(declaration: &Declaration) -> Result<Recipients> {
    let hosts = declaration.hosts.iter();
    let hosts = hosts.map(|(name, host)| (name, &host.recipient));
    Ok(Recipients::read(&declaration.recipient, hosts)?)
}

/// Seals as `file` a password that nobody chooses, if `random`, or else what the person types without
/// echo, or all of standard input. The readers of a file that is there stay the same, and those of a new
/// one are the hosts with a user.
pub(crate) async fn seal(
    machine: &Machine,
    within: Within<'_>,
    file: &SecretFile,
    random: bool,
) -> Result<Exit> {
    let directory = within.find(machine)?;
    let locket = machine.nix().locket(&directory).await;
    let locket = locket.map_err(Refusal::Nix)?;
    let opener = Opener::new(machine, locket.name.clone())?;
    let Hosts { recipients, used } = Hosts::read(machine, &locket, opener.seed.as_ref()).await?;
    let value = if random {
        let password = Seed::<Root>::generate().password("random");
        Zeroizing::new(password.as_bytes().to_vec())
    } else {
        let typed = machine.line(format!("secret for {file}: "), false).await?;
        match typed {
            Some(line) => Zeroizing::new(line.as_bytes().to_vec()),
            None => machine.input().await?,
        }
    };
    let before = open(&directory.path, Path::new(&file.to_string())).ok();
    let before = before.iter().flat_map(Sealed::readers);
    let kept = before.filter(|reader| recipients.hosts.contains_key(&reader.host));
    let kept: BTreeSet<Reader> = kept.cloned().collect();
    let readers = if kept.is_empty() { used } else { kept };
    let sealed = (machine.seal)(&recipients, &value, &readers)?;
    write(&directory.path.join(file.to_string()), sealed.as_bytes())?;
    writeln!(machine.terminal.err(), "{}", said(file))?;
    Ok(Exit::Converged)
}

/// Seals again each file that does not name the readers it is to have, as a deploy does.
pub(crate) async fn seal_again(machine: &Machine, within: Within<'_>) -> Result<Exit> {
    let mut evaluated = Evaluated::read(machine, within).await?;
    let root = key::held(machine)?;
    let running = match &root {
        Some(_) => None,
        None => key::running(machine).await,
    };
    let running = running.filter(|running| running.locket == evaluated.files.locket.name);
    let (root, running) = (root.as_ref(), running.as_ref());
    let declared = evaluated.declare(root, running);
    let (declaration, _) = declared.map_err(|error| match error {
        manifest::Error::Keyless(what) => Refusal::Keyless(what),
        error => Refusal::Manifest(error),
    })?;
    let (_, stale) = evaluated.seal(machine, root, running, declaration).await?;
    for line in stale.write()? {
        writeln!(machine.terminal.err(), "{line}")?;
    }
    Ok(Exit::Converged)
}

fn said(file: &SecretFile) -> Line {
    Line::status("Sealed", file.to_string())
}

/// The sealed files that did not name the readers they are to have, sealed again.
#[derive(Debug, Default)]
pub(crate) struct Stale {
    pub(crate) directory: PathBuf,
    pub(crate) files: Vec<Again>,
}

/// A file sealed again.
#[derive(Debug)]
pub(crate) struct Again {
    pub(crate) file: SecretFile,
    /// The readers that it named.
    pub(crate) from: BTreeSet<Reader>,
    pub(crate) sealed: Sealed,
}

impl Stale {
    /// Returns a line for each reader that a file gains or loses, and a note for each file that a host
    /// could open and no longer does.
    pub(crate) fn lines(&self) -> Vec<Line> {
        let changes = self.files.iter().flat_map(|Again { file, from, sealed }| {
            let changes = listed("reader", from, sealed.readers()).into_iter();
            changes.map(move |change| Line::change(Mark::Change, format!("{file}: {change}")))
        });
        let known = self
            .files
            .iter()
            .filter_map(|Again { file, from, sealed }| {
                let has: BTreeSet<&Name> = sealed.readers().iter().map(|it| &it.host).collect();
                let had: BTreeSet<&Name> = from.iter().map(|reader| &reader.host).collect();
                let lost: Vec<String> = had.difference(&has).map(ToString::to_string).collect();
                let lost = (!lost.is_empty()).then(|| lost.join(" and "))?;
                Some(Line::note(format!(
                    "{lost} may know what `{file}` holds, until its value is another"
                )))
            });
        changes.chain(known).collect()
    }

    /// Writes the files, and returns a line for each.
    pub(crate) fn write(&self) -> Result<Vec<Line>> {
        let written = self.files.iter().map(|Again { file, sealed, .. }| {
            write(&self.directory.join(file.to_string()), sealed.as_bytes())?;
            Ok(said(file))
        });
        written.collect()
    }
}

pub(crate) async fn print(
    machine: &Machine,
    within: Within<'_>,
    file: &SecretFile,
) -> Result<Exit> {
    let directory = within.find(machine)?;
    let locket = machine.nix().locket(&directory).await;
    let opener = Opener::new(machine, locket.map_err(Refusal::Nix)?.name)?;
    let path = file.to_string();
    let sealed = open(&directory.path, Path::new(&path))?;
    let value = opener.open(path, &sealed).await?;
    let mut output = machine.terminal.attach()?.output;
    output.write_all(&value).await?;
    output.flush().await?;
    Ok(Exit::Converged)
}

/// Writes the whole file `path`, which only its owner reads.
fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let commit = || -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = atomic_write_file::AtomicWriteFile::open(path)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        file.write_all(bytes)?;
        file.commit()
    };
    commit().with_context(|| format!("failed to write `{}`", path.display()))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use manifest::Locket;
    use seal::{Recipients, recipient};

    use super::{outside, read};
    use crate::Refusal;

    #[test]
    fn what_would_be_in_the_lockets_directory_is_refused_however_its_path_is_written() {
        let above = tempfile::tempdir().expect("a temporary directory");
        let above = above.path();
        let locket = above.join("locket");
        std::fs::create_dir_all(locket.join("modules")).expect("directories");
        std::os::unix::fs::symlink(&locket, above.join("link")).expect("a link");
        let inside = |path: &str| {
            let refused = outside(&locket, &above.join(path), "a key");
            let refused = refused.map_err(|error| error.downcast::<Refusal>());
            matches!(refused, Err(Ok(Refusal::Inside { .. })))
        };
        let paths = [
            "locket",
            "locket/first",
            "locket/not/there/yet",
            "locket/../locket/first",
            "link/first",
            "first",
            "locket-first",
            "locket/../first",
            "not/there/yet",
        ];
        let refused: Vec<&str> = paths.into_iter().filter(|path| inside(path)).collect();
        assert_eq!(refused, &paths[..5]);
    }

    #[test]
    fn a_sealed_file_is_one_named_secret_but_for_those_beside_the_file_in_a_hidden_directory() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let recipients = Recipients {
            locket: recipient(&schema::test::root(0).child(&schema::test::LOCKET)),
            hosts: BTreeMap::new(),
        };
        let paths = [
            "accounts/cloudflare/token.secret",
            "modules/mail/home/.config/password.secret",
            "modules/mail/home/.config/password",
            ".git/objects/password.secret",
        ];
        for path in paths {
            let sealed = recipients.seal(b"hunter2", &BTreeSet::new());
            let sealed = sealed.expect("no reader lacks a recipient");
            let path = directory.path().join(path);
            super::write(&path, sealed.as_bytes()).expect("the file is written");
        }
        let locket = Locket {
            name: schema::test::LOCKET,
            storage: None,
            relay: None,
            builder: None,
            database: None,
            proxy: None,
            hosts: BTreeMap::new(),
            accounts: BTreeMap::new(),
        };
        let files = read(directory.path(), locket).expect("the files are read");
        let mut read: Vec<String> = files.sealed.keys().map(ToString::to_string).collect();
        read.sort();
        assert_eq!(read, &paths[..2]);
    }
}
