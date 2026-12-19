//! [`Directory`], the locket's directory, with its files as [`manifest::Files`] and its sealed
//! files.
//!
//! A sealed file ([`SecretFile`]) contains its value sealed under the key, with the file's path in
//! the directory as associated data. [`write`] writes a sealed file, and [`Directory::open`] opens
//! it. The lockets of a chain share `modules/`, `users/` and `accounts/`, so a sealed file belongs
//! to the key, not to one locket. Each deploy opens every sealed file that a host reads, and the
//! manifest seals it to that host only, as an item of the system component that places it on the
//! host ([`manifest::Manifest::declare`]).

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Component as PathComponent, Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use identity::{Format as _, Root, Sealed, Seed};
use manifest::{Files, SecretFile};
use schema::Name;
use zeroize::Zeroizing;

use crate::line::Line;
use crate::operator::Within;
use crate::{Exit, Machine, Refusal, key};

/// The locket's directory, its files, and the locket of them that the command acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Directory {
    /// The path of the directory.
    pub(crate) path: PathBuf,
    /// The files in the directory.
    pub(crate) files: Files,
    /// The locket.
    pub(crate) locket: manifest::Locket,
}

impl Directory {
    /// Returns the nearest of `path` and its ancestors that contains a locket's files
    /// (`locket.nix` or `chain/`), or `None` if none does.
    #[must_use]
    pub(crate) fn nearest(path: &Path) -> Option<&Path> {
        path.ancestors().find(|directory| {
            directory.join(Files::LOCKET).is_file() || directory.join(Files::CHAIN).is_dir()
        })
    }

    /// Reads the locket's directory `path`, whose lockets nix has evaluated as `lockets`: the
    /// path of each file in it whose name ends in `.secret`; and the locket named `locket` in
    /// them, or the only one they declare if `locket` is `None`.
    ///
    /// # Errors
    ///
    /// Returns an error if a file or directory cannot be read, and [`Refusal::Manifest`] if
    /// `manifest` rejects the files, a sealed file is at a path where none belongs, or the files
    /// do not declare such a locket.
    pub(crate) fn read(
        path: &Path,
        lockets: BTreeMap<Name, manifest::Locket>,
        locket: Option<&Name>,
    ) -> Result<Directory> {
        let sealed = sealed(path)?;
        let files =
            Files::new(lockets, sealed.iter().map(String::as_str)).map_err(Refusal::Manifest)?;
        let locket = files.locket(locket).map_err(Refusal::Manifest)?.clone();
        Ok(Directory {
            path: path.to_owned(),
            files,
            locket,
        })
    }

    /// Returns the bytes of the sealed file `file`, opened under `root`.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read or does not open under the key.
    pub(crate) fn open(&self, root: &Seed<Root>, file: &SecretFile) -> Result<Zeroizing<Vec<u8>>> {
        let path = PathBuf::from(file.to_string());
        unseal(root, &self.path, &path)?.with_context(|| format!("secret `{file}` not found"))
    }

    /// Returns each vendor's token, opened under `root`, from `accounts/<vendor>/token.secret`
    /// for each vendor whose accounts the locket configures.
    ///
    /// # Errors
    ///
    /// As [`Directory::open`], and an error if a token is not UTF-8 text.
    pub(crate) fn tokens(&self, root: &Seed<Root>) -> Result<BTreeMap<Name, String>> {
        let mut tokens = BTreeMap::new();
        for account in manifest::accounts(&self.locket) {
            let vendor = &account.vendor;
            let file = SecretFile::Token {
                vendor: vendor.clone(),
            };
            if !tokens.contains_key(vendor) && self.files.sealed.contains(&file) {
                let token = String::from_utf8(self.open(root, &file)?.to_vec());
                let token = token.with_context(|| format!("secret `{file}` is not valid UTF-8"))?;
                tokens.insert(vendor.clone(), token);
            }
        }
        Ok(tokens)
    }
}

/// Returns the path of each file in the directory `directory` whose name ends in `.secret`, at
/// any depth, relative to `directory` and `/`-separated. A hidden directory, such as `.git`, is
/// not read, and a symbolic link to a directory is not followed.
///
/// # Errors
///
/// Returns an error if a directory cannot be read.
fn sealed(directory: &Path) -> Result<Vec<String>> {
    let mut sealed = Vec::new();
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
                sealed.push(relative.join(&*name).to_string_lossy().into_owned());
            }
        }
    }
    Ok(sealed)
}

/// Returns the value sealed in the file at `path` in the locket's directory `directory`, opened
/// under `root` with `path` (`/`-separated) as the associated data. Returns `None` if there is
/// no such file.
///
/// # Errors
///
/// Returns an error if `path` is not a relative path inside the directory, or if the file cannot
/// be read, does not contain a sealed value, or does not open under the key.
fn unseal(root: &Seed<Root>, directory: &Path, path: &Path) -> Result<Option<Zeroizing<Vec<u8>>>> {
    let file = directory.join(path);
    let bytes = match std::fs::read(&file) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read `{}`", file.display()));
        }
    };
    let failed = || format!("failed to open secret `{}`", path.display());
    let sealed = Sealed::decode(&bytes).with_context(failed)?;
    let opened = root
        .open(&[associated(path)?.as_bytes()], &sealed)
        .with_context(failed)?;
    Ok(Some(opened))
}

/// Returns the associated data that the file at `path` in the locket's directory is sealed with,
/// which is its path, `/`-separated.
///
/// # Errors
///
/// Returns an error if `path` is not a relative path of plain names.
fn associated(path: &Path) -> Result<String> {
    let names: Option<Vec<&str>> = path
        .components()
        .map(|component| match component {
            PathComponent::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    match names {
        Some(names) if !names.is_empty() => Ok(names.join("/")),
        _ => bail!(
            "`{}` is not a relative path in the locket's directory",
            path.display()
        ),
    }
}

/// Seals `value` under `root` and writes it as the sealed file `file` in the locket's directory
/// `directory`, replacing any existing file.
///
/// # Errors
///
/// Returns an error if the file cannot be written.
pub(crate) fn write(
    root: &Seed<Root>,
    directory: &Path,
    file: &SecretFile,
    value: &[u8],
) -> Result<()> {
    let path = file.to_string();
    let sealed = root.seal(&[path.as_bytes()], value);
    let file = directory.join(&path);
    let parent = file.parent().unwrap_or(directory);
    std::fs::create_dir_all(parent)
        .with_context(|| format!("failed to create `{}`", parent.display()))?;
    let commit = || -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt as _;

        let mut out = atomic_write_file::AtomicWriteFile::open(&file)?;
        out.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        out.write_all(&sealed.encode())?;
        out.commit()
    };
    commit().with_context(|| format!("failed to write `{}`", file.display()))?;
    Ok(())
}

/// Seals the secret `file` in the locket's directory that `within` finds, under the key of
/// `machine`. The value is the one sealed at `from` (which is then removed); otherwise the value
/// typed at the terminal without echo; otherwise all of standard input. Writes the sealed file's
/// name to the terminal.
///
/// # Errors
///
/// Returns an error if reading the key or the value fails, or if [`write`] or [`moved`] fails.
pub(crate) async fn seal(
    machine: &Machine,
    within: &Within,
    file: &SecretFile,
    from: Option<&Path>,
) -> Result<Exit> {
    let directory = &within.files()?;
    let root = key::read(machine)?;
    let sealed = match from {
        Some(from) => {
            moved(&root, directory, from, file)?;
            Line::status("Sealed", format!("{file} from {}", from.display()))
        }
        None => {
            let prompt = format!("secret for {file}: ");
            let value = match machine.line(prompt, false).await {
                Ok(Some(line)) => Ok(Zeroizing::new(line.as_bytes().to_vec())),
                Ok(None) => machine.input().await,
                Err(error) => Err(error),
            }
            .context("failed to read the secret")?;
            write(&root, directory, file, &value)?;
            Line::status("Sealed", file.to_string())
        }
    };
    writeln!(machine.terminal.err(), "{sealed}")?;
    Ok(Exit::Converged)
}

/// Reseals the value sealed at `from`, a path in the locket's directory `directory`, as the
/// sealed file `file` under `root`, and removes the file at `from`. A secret's path is its
/// associated data, so a secret must be resealed when it moves.
///
/// # Errors
///
/// Returns an error if `from` is the path of `file` or is not a path inside the directory, if
/// the file at `from` is missing or does not open under the key, or if a file cannot be written
/// or removed.
fn moved(root: &Seed<Root>, directory: &Path, from: &Path, file: &SecretFile) -> Result<()> {
    if associated(from)? == file.to_string() {
        bail!("`--from` is the same file as `{file}`");
    }
    let opened = unseal(root, directory, from)?
        .with_context(|| format!("secret `{}` not found", from.display()))?;
    write(root, directory, file, &opened)?;
    let old = directory.join(from);
    std::fs::remove_file(&old).with_context(|| format!("failed to remove `{}`", old.display()))
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    use manifest::SecretFile;
    use schema::test::LOCKET;

    use super::{Directory, moved, unseal, write};
    use crate::Refusal;

    /// Returns the locket's directory `directory`, with an empty file at each of `paths`, read
    /// with the canonical locket.
    fn read(directory: &Path, paths: &[&str]) -> anyhow::Result<Directory> {
        for path in paths {
            let file = directory.join(path);
            let parent = file.parent().expect("a file has a directory");
            std::fs::create_dir_all(parent).expect("the directory is created");
            std::fs::write(file, b"").expect("the file is written");
        }
        let lockets = BTreeMap::from([(LOCKET, manifest::test::locket())]);
        Directory::read(directory, lockets, None)
    }

    #[test]
    fn a_sealed_file_is_a_file_named_secret_and_no_other_file_in_secrets() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let paths = [
            "accounts/cloudflare/token.secret",
            "modules/mail/server/secrets/.gitkeep",
            "modules/mail/server/secrets/password.secret",
            "users/alice/secrets/README",
            ".git/objects/password.secret",
        ];
        let read = read(directory.path(), &paths).expect("the directory is read");
        let sealed: BTreeSet<SecretFile> = [paths[0], paths[2]]
            .map(|path| path.parse().expect("a sealed file's path"))
            .into();
        assert_eq!(read.files.sealed, sealed);
    }

    #[test]
    fn a_sealed_file_where_none_belongs_is_refused() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let read = read(directory.path(), &["modules/mail/password.secret"]);
        let refusal = read
            .err()
            .and_then(|error| error.downcast::<Refusal>().ok());
        assert_matches!(refusal, Some(Refusal::Manifest(manifest::Error::Parse(_))));
    }

    #[test]
    fn a_sealed_file_opens_only_at_its_path() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let directory = directory.path();
        let root = schema::test::root(0);
        let paths = [
            "users/alice/secrets/a.secret",
            "users/alice/secrets/b.secret",
        ];
        let [a, b]: [SecretFile; 2] = paths.map(|path| path.parse().expect("a sealed file's path"));
        let [at_a, at_b] = paths.map(PathBuf::from);
        let opened = |path| {
            let opened = unseal(&root, directory, path);
            opened.map(|value| value.map(|value| value.to_vec()))
        };
        write(&root, directory, &a, b"hunter2").expect("sealed");
        std::fs::copy(directory.join(&at_a), directory.join(&at_b)).expect("copied");
        assert!(opened(&at_b).is_err());
        moved(&root, directory, &at_a, &b).expect("moved");
        assert_eq!(opened(&at_b).ok(), Some(Some(b"hunter2".to_vec())));
        assert_eq!(opened(&at_a).ok(), Some(None));
    }

    #[test]
    fn a_sealed_file_opens_as_its_bytes_whether_or_not_they_are_text() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let root = schema::test::root(0);
        let file: SecretFile = "users/alice/secrets/key.secret".parse().expect("a path");
        let bytes = [0xff, 0x00, 0xfe];
        write(&root, directory.path(), &file, &bytes).expect("sealed");
        let read = read(directory.path(), &[]).expect("the directory");
        let opened = read.open(&root, &file).map(|opened| opened.to_vec());
        assert_eq!(opened.ok(), Some(bytes.to_vec()));
    }
}
