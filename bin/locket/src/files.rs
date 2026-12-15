//! [`Directory`], the locket's directory, with its files as [`manifest::Files`] and its sealed
//! files.
//!
//! A sealed file ([`SecretFile`]) contains its value sealed under the key, with the file's path in
//! the directory as associated data. [`write`] writes a sealed file, and [`Directory::open`] opens
//! it. The lockets of a chain share `modules/`, `users/` and `accounts/`, so a sealed file belongs
//! to the key, not to one locket. Each deploy opens every sealed file that a host reads and
//! reseals it to that host only, as the setting of the component that uses it
//! ([`Directory::sealed`]). The host's kernel opens it in the way [`Setting::seal`] sealed it.
//! Sealing is deterministic, so an unchanged secret produces the same sealed bytes.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Component as PathComponent, Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use identity::{Format as _, Host, Locket, Root, Sealed, Seed};
use manifest::{Files, Secret, SecretFile};
use schema::Name;
use schema::declaration::Setting;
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

/// The sealed settings of a declaration: for each component and setting, the bytes sealed to
/// each host.
pub(crate) type SealedSettings = BTreeMap<(Name, String), BTreeMap<Name, Vec<u8>>>;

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
    /// text of each `accounts/<vendor>/<account>.toml` and the path of each sealed file under
    /// `modules/`, `users/` and `accounts/`; and the locket named `locket` in them, or the only
    /// one they declare if `locket` is `None`.
    ///
    /// # Errors
    ///
    /// Returns an error if a file or directory cannot be read, and [`Refusal::Manifest`] if
    /// `manifest` rejects the files or they do not declare such a locket.
    pub(crate) fn read(
        path: &Path,
        lockets: BTreeMap<Name, manifest::Locket>,
        locket: Option<&Name>,
    ) -> Result<Directory> {
        let mut toml = Vec::new();
        let mut sealed = Vec::new();
        for (vendor, directory) in entries(&path.join(Files::ACCOUNTS))? {
            for (name, file) in entries(&directory)? {
                let relative = format!("{}/{vendor}/{name}", Files::ACCOUNTS);
                if name.ends_with(".toml") {
                    toml.push((relative, text(&file)?));
                } else if name.ends_with(SecretFile::SUFFIX) {
                    sealed.push(relative);
                }
            }
        }
        for (module, directory) in entries(&path.join("modules"))? {
            for (part, directory) in entries(&directory)? {
                let secrets = directory.join(SecretFile::SECRETS);
                for (name, _) in entries(&secrets)? {
                    let relative =
                        format!("modules/{module}/{part}/{}/{name}", SecretFile::SECRETS);
                    sealed.push(relative);
                }
            }
        }
        for (user, directory) in entries(&path.join("users"))? {
            for (name, _) in entries(&directory.join(SecretFile::SECRETS))? {
                sealed.push(format!("users/{user}/{}/{name}", SecretFile::SECRETS));
            }
        }
        let toml = toml
            .iter()
            .map(|(path, text)| (path.as_str(), text.as_str()));
        let files = Files::new(lockets, toml, sealed.iter().map(String::as_str))
            .map_err(Refusal::Manifest)?;
        let locket = files.locket(locket).map_err(Refusal::Manifest)?.clone();
        Ok(Directory {
            path: path.to_owned(),
            files,
            locket,
        })
    }

    /// Returns the locket's seed, derived from `root` by the locket's name.
    #[must_use]
    pub(crate) fn seed(&self, root: &Seed<Root>) -> Seed<Locket> {
        root.child(&self.locket.name)
    }

    /// Returns the value of the sealed file `file`, opened under `root`.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read, does not open under the key, or does not
    /// contain UTF-8 text.
    pub(crate) fn open(&self, root: &Seed<Root>, file: &SecretFile) -> Result<Zeroizing<String>> {
        let path = PathBuf::from(file.to_string());
        let opened = unseal(root, &self.path, &path)?
            .with_context(|| format!("secret `{file}` not found"))?;
        let value = String::from_utf8(opened.to_vec()).ok().map(Zeroizing::new);
        value.with_context(|| format!("secret `{file}` is not valid UTF-8"))
    }

    /// Returns each vendor's token, opened under `root`, from `accounts/<vendor>/token.secret`
    /// for each vendor whose accounts the files configure.
    ///
    /// # Errors
    ///
    /// As [`Directory::open`].
    pub(crate) fn tokens(&self, root: &Seed<Root>) -> Result<BTreeMap<Name, String>> {
        let mut tokens = BTreeMap::new();
        for account in &self.files.accounts {
            let vendor = &account.vendor;
            let file = SecretFile::Token {
                vendor: vendor.clone(),
            };
            if !tokens.contains_key(vendor) && self.files.sealed.contains(&file) {
                tokens.insert(vendor.clone(), self.open(root, &file)?.to_string());
            }
        }
        Ok(tokens)
    }

    /// Returns `secrets`, the sealed files that hosts read, each opened under `root` and resealed
    /// to its host in the locket whose seed is `locket`, as the setting of the component that
    /// uses it.
    ///
    /// # Errors
    ///
    /// As [`Directory::open`].
    pub(crate) fn sealed(
        &self,
        root: &Seed<Root>,
        locket: &Seed<Locket>,
        secrets: &[Secret],
    ) -> Result<SealedSettings> {
        let mut sealed = SealedSettings::new();
        for secret in secrets {
            let value = self.open(root, &secret.file)?;
            let host: Seed<Host> = locket.child(&secret.host);
            let bytes = Setting::seal(&host, &secret.component, &secret.setting, &value);
            let key = (secret.component.clone(), secret.setting.clone());
            sealed
                .entry(key)
                .or_default()
                .insert(secret.host.clone(), bytes);
        }
        Ok(sealed)
    }
}

/// Returns the text of the file at `path`.
fn text(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).with_context(|| format!("failed to read `{}`", path.display()))
}

/// Returns each entry of the directory at `path` with its name, sorted. Returns no entries if
/// there is no directory.
fn entries(path: &Path) -> Result<Vec<(String, PathBuf)>> {
    let listed = match std::fs::read_dir(path) {
        Ok(listed) => listed,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(Vec::new());
        }
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read `{}`", path.display()));
        }
    };
    let mut entries = Vec::new();
    for entry in listed {
        let entry = entry.with_context(|| format!("failed to read `{}`", path.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        entries.push((name, entry.path()));
    }
    entries.sort();
    Ok(entries)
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
/// Returns an error if `path` is not a relative path made of plain names.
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
/// Returns an error if `value` is not UTF-8 text, or if the file cannot be written.
pub(crate) fn write(
    root: &Seed<Root>,
    directory: &Path,
    file: &SecretFile,
    value: &[u8],
) -> Result<()> {
    if std::str::from_utf8(value).is_err() {
        bail!("secret is not valid UTF-8");
    }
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

/// Seals the secret `file` in the directory named by `within`, under the key of `machine`. The
/// value is the one sealed at `from` (which is then removed); otherwise the value typed at the
/// terminal without echo; otherwise all of standard input. Writes the sealed file's name to the
/// terminal.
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
    let directory = &within.directory()?;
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
    use std::path::PathBuf;

    use manifest::SecretFile;

    use super::{moved, unseal, write};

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
}
