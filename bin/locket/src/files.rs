//! [`Directory`]: the locket's directory, its files as [`manifest::Files`], and its sealed files.
//!
//! A sealed file ([`SecretFile`]) holds its value sealed under the key with the file's path in the
//! directory as associated data; [`write`] writes it, and [`Directory::open`] opens it. A chain's
//! lockets share `modules/`, `users/` and `accounts/`, so a sealed file is the key's, not one
//! locket's. Each deploy opens each sealed file a host reads and seals it to that host alone as
//! the setting of the component that places it ([`Directory::sealed`]); a host's kernel opens it
//! as [`Setting::seal`] sealed it. Sealing is deterministic, so a secret unchanged is sealed the
//! same.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Component as PathComponent, Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use identity::{Format as _, Host, Locket, Root, Sealed, Seed};
use manifest::{Files, Read, Secret, SecretFile};
use schema::Name;
use schema::declaration::Setting;
use zeroize::Zeroizing;

use crate::line::Line;
use crate::operator::Within;
use crate::{Exit, Machine, Refusal, key};

/// The locket's directory, and its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Directory {
    /// The directory.
    pub(crate) path: PathBuf,
    /// Its files.
    pub(crate) files: Files,
}

/// The sealed settings of a declaration: by component and setting, the bytes sealed to each host.
pub(crate) type SealedSettings = BTreeMap<(Name, String), BTreeMap<Name, Vec<u8>>>;

impl Directory {
    /// Returns the nearest of `path` and the directories above it that holds a locket's files,
    /// `locket.toml` or `chain/`; `None` where none does.
    #[must_use]
    pub(crate) fn nearest(path: &Path) -> Option<&Path> {
        path.ancestors().find(|directory| {
            directory.join(Files::LOCKET).is_file() || directory.join(Files::CHAIN).is_dir()
        })
    }

    /// Reads the locket in `path`, whose lockets' files nix read as `lockets`: the text of each
    /// `accounts/<vendor>/<account>.toml`, and the path of each sealed file under `modules/`,
    /// `users/` and `accounts/`.
    ///
    /// # Errors
    ///
    /// Returns an error where a file or a directory does not read, and [`Refusal::Manifest`]
    /// where `manifest` refuses the files.
    pub(crate) fn read(path: &Path, lockets: &BTreeMap<String, Read>) -> Result<Directory> {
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
        let files = Files::parse(lockets, toml, sealed.iter().map(String::as_str))
            .map_err(Refusal::Manifest)?;
        Ok(Directory {
            path: path.to_owned(),
            files,
        })
    }

    /// Returns the value of the sealed file `file`, opened under `root`.
    ///
    /// # Errors
    ///
    /// Returns an error where the file does not read, does not open under the key, or holds no
    /// text.
    pub(crate) fn open(&self, root: &Seed<Root>, file: &SecretFile) -> Result<Zeroizing<String>> {
        let path = PathBuf::from(file.to_string());
        let opened = unseal(root, &self.path, &path)?
            .with_context(|| format!("secret `{file}` not found"))?;
        let value = String::from_utf8(opened.to_vec()).ok().map(Zeroizing::new);
        value.with_context(|| format!("secret `{file}` is not valid UTF-8"))
    }

    /// Returns each vendor's token, opened under `root`: `accounts/<vendor>/token.secret` of
    /// each vendor whose accounts the files state.
    ///
    /// # Errors
    ///
    /// As [`Directory::open`].
    pub(crate) fn tokens(&self, root: &Seed<Root>) -> Result<BTreeMap<Name, String>> {
        let mut tokens = BTreeMap::new();
        for vendor in self.files.accounts.keys() {
            let file = SecretFile::Token {
                vendor: vendor.clone(),
            };
            if self.files.sealed.contains(&file) {
                tokens.insert(vendor.clone(), self.open(root, &file)?.to_string());
            }
        }
        Ok(tokens)
    }

    /// Returns `secrets`, each sealed file a host reads, opened under `root` and sealed to its
    /// host of the locket whose seed is `locket`, as the setting of the component that places it.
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

/// Returns each entry of the directory at `path` by its name, in order; none where there is no
/// directory.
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

/// Returns the value sealed in the file at `path` of the locket's directory `directory`, opened
/// under `root` with `path`, `/`-separated, as its associated data; `None` where there is no
/// such file.
///
/// # Errors
///
/// Returns an error where `path` is not a relative path inside the directory, or the file does
/// not read, holds no sealed value or does not open under the key.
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

/// Returns the associated data a file of the locket's directory at `path` is sealed with: its
/// path, `/`-separated.
///
/// # Errors
///
/// Returns an error where `path` is not a relative path of plain names.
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

/// Seals `value` under `root` as the sealed file `file` of the locket's directory `directory`:
/// writes the file, in place of one there.
///
/// # Errors
///
/// Returns an error where `value` is no text, or the file does not write.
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

/// Seals the secret `file` in the directory `within` names, under the key of `machine`: the value
/// sealed at `from`, which is removed, or else the value typed at its terminal without echo, or
/// else its standard input to its end. Writes what was sealed to its terminal.
///
/// # Errors
///
/// Returns the errors of the key, of reading the value, and of [`write`] and [`moved`].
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

/// Seals the value sealed at `from`, a path of the locket's directory `directory`, as the sealed
/// file `file`, under `root`, and removes `from`'s file: a secret's path is its associated data,
/// so a secret that moves is sealed again.
///
/// # Errors
///
/// Returns an error where `from` is `file`'s own path or no path inside the directory, its file
/// is absent or does not open under the key, or a file does not write or remove.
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
