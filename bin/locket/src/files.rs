//! The locket's directory: where it is ([`directory`]), its files as [`manifest::Files`] ([`read`]),
//! `locket seal` and `locket read`.
//!
//! A sealed file ([`SecretFile`]) holds its value sealed under the files' key ([`FilesKey`]), with its
//! path in the directory as associated data. Every host of the locket has that key, so a file is sealed
//! and opened by this machine's `locketd` where the machine doesn't have the locket's key. A deploy
//! opens none.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use identity::{FilesKey, Format as _, Sealed};
use manifest::{Files, SecretFile};
use schema::Request;
use schema::key::{Open, Reseal, Seal};
use tokio::io::AsyncWriteExt as _;
use zeroize::Zeroizing;

use crate::line::Line;
use crate::{Exit, Machine, Refusal, key};

/// Returns the directory of the locket's files: `given`, relative to the machine's working directory,
/// or else the nearest of that and its ancestors that has a `locket.nix`.
///
/// # Errors
///
/// Returns [`Refusal::Unfound`] if there is none, and an error if the working directory has no path.
pub(crate) fn directory(machine: &Machine, given: Option<&Path>) -> Result<PathBuf> {
    let working = machine.working.join(given.unwrap_or(Path::new("")));
    let working = std::path::absolute(&working)
        .with_context(|| format!("failed to find `{}`", working.display()))?;
    let mut searched = match given {
        Some(_) => working.ancestors().take(1),
        None => working.ancestors().take(usize::MAX),
    };
    let found = searched.find(|directory| directory.join(Files::LOCKET).is_file());
    Ok(found.ok_or(Refusal::Unfound)?.to_owned())
}

/// Reads the sealed files of the locket's directory `directory`, whose files nix evaluated as `locket`:
/// each whose name ends in `.secret`. A hidden directory, such as `.git`, is not read, and a symbolic
/// link to a directory is not followed.
///
/// # Errors
///
/// Returns an error if a file cannot be read or holds no sealed value, and [`Refusal::Manifest`] for one
/// at a path where none belongs.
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
                if !name.starts_with('.') {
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

/// Returns the sealed value in the file at `path` in the locket's directory `directory`.
fn open(directory: &Path, path: &Path) -> Result<Sealed> {
    let failed = || format!("failed to read `{}`", path.display());
    let bytes = std::fs::read(directory.join(path)).with_context(failed)?;
    Sealed::decode(&bytes).with_context(failed)
}

/// Returns `path`, a path in the locket's directory, `/`-separated: what the file there is sealed for.
///
/// # Errors
///
/// Returns an error if `path` is not a relative path of plain names.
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

/// Seals the secret `file` in the locket's directory that `within` finds, and says so: what is typed at the
/// terminal without echo, or otherwise all of standard input; or, with `from`, what is sealed at that
/// path, which is then removed, as a file opens only at the path it was sealed for.
///
/// # Errors
///
/// Returns an error if the value cannot be read, if this machine has neither the locket's key nor a
/// `locketd` that answers, and if the file cannot be written.
pub(crate) async fn seal(
    machine: &Machine,
    within: Option<&Path>,
    file: &SecretFile,
    from: Option<&Path>,
) -> Result<Exit> {
    let directory = &directory(machine, within)?;
    let path = file.to_string();
    let key = key::held(machine)?.map(|root| root.files_key());
    let (sealed, said) = if let Some(from) = from {
        let old = named(from)?;
        if old == path {
            bail!("`--from` is the same file as `{file}`");
        }
        let sealed = open(directory, from)?;
        let sealed = match &key {
            Some(key) => moved(key, &old, &sealed, &path)?,
            None => {
                let (source, sealed) = (old.clone(), sealed.encode());
                let request = Reseal {
                    path,
                    source,
                    sealed,
                };
                sealed_by_locketd(machine, request).await?
            }
        };
        (sealed, format!("{file} from {old}"))
    } else {
        let typed = machine.line(format!("secret for {file}: "), false).await?;
        let value = match typed {
            Some(line) => Zeroizing::new(line.as_bytes().to_vec()),
            None => machine.input().await?,
        };
        let sealed = match &key {
            Some(key) => key.seal(&path, &value),
            None => {
                let value = value.to_vec();
                sealed_by_locketd(machine, Seal { path, value }).await?
            }
        };
        (sealed, file.to_string())
    };
    write(&directory.join(file.to_string()), &sealed.encode())?;
    if let Some(from) = from {
        let old = directory.join(from);
        std::fs::remove_file(&old)
            .with_context(|| format!("failed to remove `{}`", old.display()))?;
    }
    writeln!(machine.terminal.err(), "{}", Line::status("Sealed", said))?;
    Ok(Exit::Converged)
}

/// Writes what the secret `file` in the locket's directory that `within` finds holds to standard output,
/// byte for byte.
///
/// # Errors
///
/// Returns [`Refusal::Unopened`] if the file does not open, or this machine has neither the locket's key
/// nor a `locketd` that answers, and an error if the file cannot be read or the value written.
pub(crate) async fn print(
    machine: &Machine,
    within: Option<&Path>,
    file: &SecretFile,
) -> Result<Exit> {
    let path = file.to_string();
    let sealed = open(&directory(machine, within)?, Path::new(&path))?;
    let opened = match key::held(machine)? {
        Some(root) => (root.files_key().open(&path, &sealed)).map_err(schema::Error::from),
        None => {
            let (path, sealed) = (path.clone(), sealed.encode());
            let answer = machine.locketd().call(None, Open { path, sealed }).await;
            answer.map(|answer| Zeroizing::new(answer.value))
        }
    };
    let value = opened.map_err(|error| Refusal::Unopened(path, error))?;
    let mut output = machine.terminal.attach()?.output;
    output.write_all(&value).await?;
    output.flush().await?;
    Ok(Exit::Converged)
}

/// Returns the sealed file with which the `locketd` of `machine` answers `request`.
///
/// # Errors
///
/// Returns an error if it does not answer, or refuses.
async fn sealed_by_locketd<R>(machine: &Machine, request: R) -> Result<Sealed>
where
    R: Request<Response = Vec<u8>>,
{
    let answer = machine.locketd().call(None, request).await;
    let answer = answer.map_err(|error| {
        anyhow!(error).context("failed to seal it with this machine's `locketd`")
    })?;
    Ok(Sealed::decode(&answer.value)?)
}

/// Returns what `sealed`, the file at `from`, holds, sealed as the file at `to`.
///
/// # Errors
///
/// Returns an error if `sealed` does not open under `key` for `from`.
fn moved(key: &FilesKey, from: &str, sealed: &Sealed, to: &str) -> Result<Sealed> {
    let opened = key.open(from, sealed);
    let opened = opened.with_context(|| format!("failed to open secret `{from}`"))?;
    Ok(key.seal(to, &opened))
}

/// Writes `bytes` whole as the file `path`, which only its owner reads.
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
    use std::path::Path;

    use super::{named, read};

    #[test]
    fn a_sealed_file_is_one_named_secret_outside_hidden_directories() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let key = schema::test::root(0).files_key();
        let paths = [
            "accounts/cloudflare/token.secret",
            "modules/mail/server/secrets/password.secret",
            "modules/mail/server/secrets/.gitkeep",
            ".git/objects/password.secret",
        ];
        for path in paths {
            use identity::Format as _;

            let sealed = key.seal(path, b"hunter2").encode();
            super::write(&directory.path().join(path), &sealed).expect("the file is written");
        }
        let files = read(directory.path(), manifest::test::locket()).expect("the files are read");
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
