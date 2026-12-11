//! [`Directory`]: the locket's directory, its files as [`manifest::Files`], and its sealed files.
//!
//! A sealed file ([`SecretFile`]) holds its value sealed under the key with the file's path in the
//! directory as associated data; [`seal`] writes it, and [`Directory::open`] opens it. A chain's
//! lockets share `modules/`, `users/` and `accounts/`, so a sealed file is the key's, not one
//! locket's. Each deploy opens each sealed file a host reads and seals it to that host alone as
//! the setting of the component that places it ([`Directory::sealed`]); a host's kernel opens it
//! as [`Setting::seal`] sealed it. Sealing is deterministic, so a secret unchanged is sealed the
//! same.

use std::collections::BTreeMap;
use std::path::{Component as PathComponent, Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use identity::{Format as _, Host, Locket, Root, Sealed, Seed};
use manifest::{Files, Read, Secret, SecretFile};
use schema::Name;
use schema::declaration::Setting;
use zeroize::Zeroizing;

use crate::Refusal;

/// The locket's directory, and its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directory {
    /// The directory.
    pub path: PathBuf,
    /// Its files.
    pub files: Files,
}

/// The sealed settings of a declaration: by component and setting, the bytes sealed to each host.
pub(crate) type SealedSettings = BTreeMap<(Name, String), BTreeMap<Name, Vec<u8>>>;

impl Directory {
    /// Returns the nearest of `path` and the directories above it that holds a locket's files,
    /// `locket.toml` or `chain/`; `None` where none does.
    #[must_use]
    pub fn nearest(path: &Path) -> Option<&Path> {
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
    pub fn read(path: &Path, lockets: &BTreeMap<String, Read>) -> Result<Directory> {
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
    pub fn open(&self, root: &Seed<Root>, file: &SecretFile) -> Result<Zeroizing<String>> {
        let path = PathBuf::from(file.to_string());
        let opened = unseal(root, &self.path, &path)?
            .with_context(|| format!("the secret `{file}` is missing"))?;
        let value = String::from_utf8(opened.to_vec()).ok().map(Zeroizing::new);
        value.with_context(|| format!("the secret `{file}` is no text"))
    }

    /// Returns each vendor's token, opened under `root`: `accounts/<vendor>/token.secret` of
    /// each vendor whose accounts the files state.
    ///
    /// # Errors
    ///
    /// As [`Directory::open`].
    pub fn tokens(&self, root: &Seed<Root>) -> Result<BTreeMap<Name, String>> {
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
    pub fn sealed(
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
    let failed = || format!("failed to open the secret `{}`", path.display());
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
        _ => bail!("`{}` is no path in the locket's directory", path.display()),
    }
}

/// Seals `value` under `root` as the sealed file `file` of the locket's directory `directory`:
/// writes the file, in place of one there.
///
/// # Errors
///
/// Returns an error where `value` is no text, or the file does not write.
pub fn seal(root: &Seed<Root>, directory: &Path, file: &SecretFile, value: &[u8]) -> Result<()> {
    if std::str::from_utf8(value).is_err() {
        bail!("the secret is no text");
    }
    let path = file.to_string();
    let sealed = root.seal(&[path.as_bytes()], value);
    let file = directory.join(&path);
    let parent = file.parent().unwrap_or(directory);
    std::fs::create_dir_all(parent)
        .with_context(|| format!("failed to create `{}`", parent.display()))?;
    identity::file::write(&file, 0o600, |out| {
        std::io::Write::write_all(out, &sealed.encode())
    })
    .with_context(|| format!("failed to write `{}`", file.display()))?;
    Ok(())
}

/// Seals the value sealed at `from`, a path of the locket's directory `directory`, as the sealed
/// file `file`, under `root`, and removes `from`'s file: a secret's path is its associated data,
/// so a secret that moves is sealed again.
///
/// # Errors
///
/// Returns an error where `from` is `file`'s own path or no path inside the directory, its file
/// is absent or does not open under the key, or a file does not write or remove.
pub fn moved(root: &Seed<Root>, directory: &Path, from: &Path, file: &SecretFile) -> Result<()> {
    if associated(from)? == file.to_string() {
        bail!("the secret `{file}` is its own `--from`");
    }
    let opened = unseal(root, directory, from)?
        .with_context(|| format!("no secret at `{}`", from.display()))?;
    seal(root, directory, file, &opened)?;
    let old = directory.join(from);
    std::fs::remove_file(&old).with_context(|| format!("failed to remove `{}`", old.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCKET: &str = "[locket]\nname = \"home\"\n[hosts.exeter]\nplatform = \"x86_64-linux\"\n\
                          roles = [\"log\"]\nmodules = [\"mail\"]\nusers = [\"dyl\"]\n";

    /// Returns [`LOCKET`] as nix reads it.
    fn lockets() -> BTreeMap<String, Read> {
        let stated = serde_json::json!({
            "locket": { "name": "home" },
            "hosts": { "exeter": {
                "platform": "x86_64-linux",
                "roles": ["log"],
                "modules": ["mail"],
                "users": ["dyl"],
            } },
        });
        let read = Read {
            file: Files::LOCKET.to_owned(),
            stated,
        };
        BTreeMap::from([("home".to_owned(), read)])
    }

    fn directory() -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().to_owned();
        std::fs::write(path.join(Files::LOCKET), LOCKET).expect("locket.toml");
        (directory, path)
    }

    fn file(text: &str) -> SecretFile {
        text.parse().expect("a sealed file")
    }

    // A locket's files are found in the directory, or the nearest directory above it that holds
    // `locket.toml` or `chain/`.
    #[test]
    fn the_files_are_found_in_the_directory_or_the_nearest_above_it() {
        let (_directory, path) = directory();
        let below = path.join("modules/base");
        std::fs::create_dir_all(&below).expect("the directories");
        assert_eq!(Directory::nearest(&below), Some(path.as_path()));
        assert_eq!(Directory::nearest(&path), Some(path.as_path()));
        let chained = tempfile::tempdir().expect("a directory");
        std::fs::create_dir(chained.path().join(Files::CHAIN)).expect("chain/");
        assert_eq!(Directory::nearest(chained.path()), Some(chained.path()));
        let none = tempfile::tempdir().expect("a directory");
        assert_eq!(Directory::nearest(none.path()), None);
    }

    // The directory's files are its locket, its accounts and the path of each sealed file; a
    // sealed file at a path no sealed file is at is refused.
    #[test]
    fn the_directory_s_files_are_its_locket_accounts_and_sealed_files() {
        let (_directory, path) = directory();
        let root = Seed::<Root>::generate();
        let resend = file("modules/mail/stalwart/secrets/resend-key.secret");
        seal(&root, &path, &resend, b"re_123").expect("sealed");
        let token = file("accounts/cloudflare/token.secret");
        seal(&root, &path, &token, b"cf_456").expect("sealed");
        std::fs::write(path.join("accounts/cloudflare/example.org.toml"), "").expect("an account");
        let read = Directory::read(&path, &lockets()).expect("the directory");
        assert_eq!(
            read.files.sealed.iter().cloned().collect::<Vec<_>>(),
            [resend.clone(), token]
        );
        let cloudflare = &read.files.accounts[&Name::from_static("cloudflare")];
        assert_eq!(cloudflare.keys().collect::<Vec<_>>(), ["example.org"]);
        let tokens = read.tokens(&root).expect("the tokens");
        assert_eq!(tokens[&Name::from_static("cloudflare")], "cf_456");
        assert_eq!(*read.open(&root, &resend).expect("it opens"), "re_123");
        std::fs::write(path.join("accounts/cloudflare/key.secret"), "").expect("a file");
        let refused = Directory::read(&path, &lockets()).expect_err("no sealed file's path");
        assert!(
            matches!(
                refused.downcast_ref::<Refusal>(),
                Some(Refusal::Manifest(manifest::Error::Grammar(_)))
            ),
            "{refused:?}"
        );
    }

    // A sealed file a host reads is sealed to that host alone, as the setting of the component
    // that places it, the same each time; another key opens nothing.
    #[test]
    fn a_sealed_file_reaches_the_host_that_reads_it_alone() {
        let (_directory, path) = directory();
        let root = Seed::<Root>::generate();
        let netrc = file("users/dyl/secrets/netrc.secret");
        seal(&root, &path, &netrc, b"machine example.org").expect("sealed");
        let read = Directory::read(&path, &lockets()).expect("the directory");
        let locket = root.child(&Name::from_static("home"));
        let secrets = [Secret {
            host: Name::from_static("exeter"),
            file: netrc,
            component: Name::from_static("secrets"),
            setting: "dyl/netrc".into(),
        }];
        let sealed = read.sealed(&root, &locket, &secrets).expect("sealed");
        assert_eq!(
            sealed,
            read.sealed(&root, &locket, &secrets).expect("sealed again")
        );
        let to = &sealed[&(Name::from_static("secrets"), "dyl/netrc".to_owned())];
        assert_eq!(to.keys().collect::<Vec<_>>(), ["exeter"]);
        let open = |host: &str| {
            let seed: Seed<Host> = locket.child(&host.parse().expect("a name"));
            Setting::open(&seed, "secrets", "dyl/netrc", &to["exeter"]).ok()
        };
        assert_eq!(open("exeter").as_deref(), Some("machine example.org"));
        assert_eq!(open("york"), None);
        let other = Seed::<Root>::generate();
        assert!(read.sealed(&other, &locket, &secrets).is_err());
    }

    // A secret moved is sealed again at its new path: the new file opens to the same value, and
    // the old one is gone. A path outside the directory is refused, as is a secret's own path.
    #[test]
    fn a_moved_secret_is_sealed_at_its_new_path() {
        let (_directory, path) = directory();
        let root = Seed::<Root>::generate();
        let old = file("users/dyl/secrets/netrc.secret");
        seal(&root, &path, &old, b"machine example.org").expect("sealed");
        let new = file("modules/mail/stalwart/secrets/netrc.secret");
        let from = Path::new("users/dyl/secrets/netrc.secret");
        moved(&root, &path, from, &new).expect("moved");
        let read = Directory::read(&path, &lockets()).expect("the directory");
        assert_eq!(
            *read.open(&root, &new).expect("it opens"),
            "machine example.org"
        );
        assert!(!path.join(from).exists());
        let own = Path::new("modules/mail/stalwart/secrets/netrc.secret");
        assert!(moved(&root, &path, own, &new).is_err());
        assert!(moved(&root, &path, Path::new("../elsewhere.secret"), &old).is_err());
    }
}
