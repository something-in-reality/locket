use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use identity::{FilesKey, Format as _, Root, Sealed, Seed};
use manifest::{Files, SecretFile};
use schema::Name;
use schema::declaration::{Declaration, Secret};
use schema::key::{Open, Seal};
use tokio::io::AsyncWriteExt as _;
use zeroize::Zeroizing;

use crate::line::Line;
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
    /// Returns the attribute of the directory's flake that is the locket.
    pub(crate) fn attribute(&self) -> String {
        let directory = self.path.display();
        match &self.locket {
            Some(locket) => format!("{directory}#.lockets.{locket}"),
            None => format!("{directory}#.locket"),
        }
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
    let mut unread = vec![PathBuf::new()];
    while let Some(relative) = unread.pop() {
        let path = directory.join(&relative);
        let failed = || format!("failed to read `{}`", path.display());
        for entry in std::fs::read_dir(&path).with_context(failed)? {
            let entry = entry.with_context(failed)?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if entry.file_type().with_context(failed)?.is_dir() {
                if !(relative.as_os_str().is_empty() && name.starts_with('.')) {
                    unread.push(relative.join(&*name));
                }
            } else if name.ends_with(SecretFile::SUFFIX) {
                let file = relative.join(&*name);
                let value = open(directory, &file)?;
                sealed.insert(named(&file)?, value);
            }
        }
    }
    Ok(Files::new(locket, sealed).map_err(Refusal::Manifest)?)
}

fn open(directory: &Path, path: &Path) -> Result<Sealed> {
    let failed = || format!("failed to read `{}`", path.display());
    let bytes = std::fs::read(directory.join(path)).with_context(failed)?;
    Sealed::decode(&bytes).with_context(failed)
}

/// Returns `path`, `/`-separated, which is what the file there is sealed for.
fn named(path: &Path) -> Result<String> {
    let names = path.components().map(|component| match component {
        Component::Normal(name) => name.to_str(),
        _ => None,
    });
    let names: Option<Vec<&str>> = names.collect();
    let names = names.filter(|names| !names.is_empty());
    let names = names.with_context(|| {
        let path = path.display();
        format!("`{path}` is not a relative path in the locket's directory")
    })?;
    Ok(names.join("/"))
}

/// What a person seals.
pub(crate) enum Value {
    /// What they type without echo, or all of standard input.
    Typed,
    /// What is sealed at this path, which is then removed.
    At(PathBuf),
    /// A password that nobody chooses.
    Random,
}

/// What opens the sealed files of a locket.
struct Opener<'a> {
    machine: &'a Machine,
    locket: Name,
    /// The key of its files, or `None` where this machine's `locketd` has it.
    key: Option<FilesKey>,
}

/// Returns the locket's directory, and what opens its files.
async fn opener<'a>(machine: &'a Machine, within: Within<'_>) -> Result<(PathBuf, Opener<'a>)> {
    let directory = within.find(machine)?;
    let locket = machine.nix().locket(&directory).await;
    let locket = locket.map_err(Refusal::Nix)?.name;
    Ok((directory.path, Opener::new(machine, locket)?))
}

/// Seals `value` as `file`.
pub(crate) async fn seal(
    machine: &Machine,
    within: Within<'_>,
    file: &SecretFile,
    value: Value,
) -> Result<Exit> {
    let (directory, opener) = opener(machine, within).await?;
    let path = file.to_string();
    let mut said = path.clone();
    let mut old = None;
    let value = match value {
        Value::Random => {
            let password = Seed::<Root>::generate().password("random");
            Zeroizing::new(password.as_bytes().to_vec())
        }
        Value::Typed => {
            let typed = machine.line(format!("secret for {file}: "), false).await?;
            match typed {
                Some(line) => Zeroizing::new(line.as_bytes().to_vec()),
                None => machine.input().await?,
            }
        }
        Value::At(from) => {
            let source = named(&from)?;
            if source == path {
                bail!("`--from` is the same file as `{file}`");
            }
            said = format!("{file} from {source}");
            let sealed = open(&directory, &from)?;
            old = Some(directory.join(from));
            opener.open(source, &sealed).await?
        }
    };
    let sealed = match &opener.key {
        Some(key) => key.seal(&path, &value),
        None => {
            let value = value.to_vec();
            let answer = machine.locketd().call(None, Seal { path, value }).await;
            let answer = answer.map_err(|error| {
                anyhow!(error).context("failed to seal it with this machine's `locketd`")
            })?;
            Sealed::decode(&answer.value)?
        }
    };
    write(&directory.join(file.to_string()), &sealed.encode())?;
    if let Some(old) = old {
        std::fs::remove_file(&old)
            .with_context(|| format!("failed to remove `{}`", old.display()))?;
    }
    writeln!(machine.terminal.err(), "{}", Line::status("Sealed", said))?;
    Ok(Exit::Converged)
}

impl Opener<'_> {
    fn new(machine: &Machine, locket: Name) -> Result<Opener<'_>> {
        let key = key::held(machine)?.map(|root| root.child(&locket).files_key());
        let own = machine.host_file()?.filter(|own| own.locket != locket);
        match own {
            Some(own) if key.is_none() => Err(Refusal::Foreign(own.locket, locket).into()),
            _ => Ok(Opener {
                machine,
                locket,
                key,
            }),
        }
    }

    /// Returns the value of the file that was sealed as `path`.
    async fn open(&self, path: String, sealed: &Sealed) -> Result<Zeroizing<Vec<u8>>> {
        let opened = match &self.key {
            Some(key) => key.open(&path, sealed).map_err(schema::Error::from),
            None => {
                let (path, sealed) = (path.clone(), sealed.encode());
                let locketd = self.machine.locketd();
                let answer = locketd.call(None, Open { path, sealed }).await;
                answer.map(|answer| Zeroizing::new(answer.value))
            }
        };
        Ok(opened.map_err(|error| Refusal::Unopened(path, self.locket.clone(), error))?)
    }
}

/// Opens each sealed file of `declaration`, as its hosts will.
pub(crate) async fn check(machine: &Machine, declaration: &Declaration) -> Result<()> {
    let opener = Opener::new(machine, declaration.locket.clone())?;
    let items = declaration
        .components
        .values()
        .flat_map(|it| it.sealed.values());
    let secrets = items.flat_map(|item| item.0.values());
    let files: BTreeMap<_, _> = secrets
        .filter_map(|secret| match secret {
            Secret::File { path, sealed } => Some((path, sealed)),
            _ => None,
        })
        .collect();
    for (path, sealed) in files {
        opener.open(path.clone(), &Sealed::decode(sealed)?).await?;
    }
    Ok(())
}

pub(crate) async fn print(
    machine: &Machine,
    within: Within<'_>,
    file: &SecretFile,
) -> Result<Exit> {
    let (directory, opener) = opener(machine, within).await?;
    let path = file.to_string();
    let sealed = open(&directory, Path::new(&path))?;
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
    use std::collections::BTreeMap;
    use std::path::Path;

    use manifest::Locket;

    use super::{named, read};

    #[test]
    fn a_sealed_file_is_one_named_secret_but_for_those_beside_the_file_in_a_hidden_directory() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let key = schema::test::root(0)
            .child(&schema::test::LOCKET)
            .files_key();
        let paths = [
            "accounts/cloudflare/token.secret",
            "modules/mail/home/.config/password.secret",
            "modules/mail/home/.config/password",
            ".git/objects/password.secret",
        ];
        for path in paths {
            use identity::Format as _;

            let sealed = key.seal(path, b"hunter2").encode();
            super::write(&directory.path().join(path), &sealed).expect("the file is written");
        }
        let locket = Locket {
            name: schema::test::LOCKET,
            storage: None,
            relay: None,
            builder: None,
            database: None,
            proxy: None,
            hosts: BTreeMap::new(),
            apps: BTreeMap::new(),
            accounts: BTreeMap::new(),
        };
        let files = read(directory.path(), locket).expect("the files are read");
        let mut read: Vec<String> = files.sealed.keys().map(ToString::to_string).collect();
        read.sort();
        assert_eq!(read, &paths[..2]);
    }

    #[test]
    fn a_path_outside_the_directory_names_no_file() {
        assert!(named(Path::new("../key.secret")).is_err());
        assert!(named(Path::new("/etc/key.secret")).is_err());
        assert_eq!(named(Path::new("./a/b.secret")).ok(), None);
    }
}
