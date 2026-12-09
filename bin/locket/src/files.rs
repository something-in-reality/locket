//! [`Files`]: the locket's directory, its `locket.toml` and its sealed secrets.
//!
//! A secret's file ([`SecretFile`]) holds its value sealed under the locket's seed, with the
//! file's path in the directory as associated data; [`seal`] writes it. A component's secret is
//! `secrets/<component>/<secret>.secret`, which each deploy opens and seals to each host of the
//! component ([`Files::sealed`]). A secret a host's modules read is a part's or a user's file,
//! which each deploy opens and seals to that host alone as a setting of the host's opener
//! ([`Files::opened`]). A host's kernel opens a
//! sealed setting as [`kernel::setting::seal`] sealed it. Sealing is deterministic, so a secret
//! unchanged is sealed the same.

use std::collections::BTreeMap;
use std::path::{Component as PathComponent, Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use identity::{Format as _, Host, Locket, Root, Sealed, Seed};
use locket::Name;
use locket::declaration::HostId;
use locket::deploy::{Evaluated, SecretFile};
use manifest::{Manifest, Stated};
use zeroize::Zeroizing;

use crate::Refusal;

/// The locket's directory and its `locket.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Files {
    /// The directory.
    pub directory: PathBuf,
    /// Its `locket.toml`.
    pub manifest: Manifest,
}

impl Files {
    /// Reads the locket in `directory`.
    ///
    /// # Errors
    ///
    /// Returns an error where `locket.toml` does not read, and the [`manifest::Error`] that
    /// refuses it.
    pub fn read(directory: &Path) -> Result<Files> {
        let path = directory.join(Manifest::FILE);
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("failed to read `{}`", path.display()))?;
        let manifest = text.parse::<Manifest>().map_err(Refusal::Manifest)?;
        Ok(Files {
            directory: directory.to_owned(),
            manifest,
        })
    }

    /// Returns the locket's seed, which `root` derives by the locket's name.
    pub fn locket(&self, root: &Seed<Root>) -> Seed<Locket> {
        root.child(&self.manifest.name)
    }

    /// Returns each component's secrets whose files the directory holds, each sealed to each host
    /// of its component.
    ///
    /// # Errors
    ///
    /// Returns an error where a secret's file does not read or open under the key, or holds no
    /// text.
    pub fn sealed(&self, root: &Seed<Root>) -> Result<manifest::Sealed> {
        let locket = self.locket(root);
        let mut sealed = manifest::Sealed::new();
        for (component, stated) in &self.manifest.components {
            for secret in &stated.secrets {
                let file = SecretFile::Component {
                    component: component.clone(),
                    name: secret.clone(),
                };
                let Some(value) = self.open(&locket, &file)? else {
                    continue;
                };
                let hosts = stated.hosts.iter().map(|host| {
                    let seed: Seed<Host> = locket.child(host);
                    let bytes = kernel::setting::seal(&seed, component, secret.as_str(), &value);
                    (host.clone(), bytes)
                });
                sealed.insert((component.clone(), secret.to_string()), hosts.collect());
            }
        }
        Ok(sealed)
    }

    /// Returns each secret each host of `evaluated` reads, opened from its file and sealed to
    /// that host alone as the setting of the host's opener named by where the host places it.
    /// `stated` holds what each component states, whose worlds name each host's opener.
    ///
    /// # Errors
    ///
    /// Returns [`Refusal::Manifest`] for a host that reads secrets and runs no one opener
    /// ([`manifest::opener`]), and an error where a secret's file does not read or open under
    /// the key, holds no text, or is absent.
    pub fn opened(
        &self,
        root: &Seed<Root>,
        stated: &BTreeMap<Name, Stated>,
        evaluated: &Evaluated,
    ) -> Result<manifest::Sealed> {
        let locket = self.locket(root);
        let mut sealed = manifest::Sealed::new();
        for (host, evaluated) in &evaluated.hosts {
            let secrets = &evaluated.requirements.secrets;
            if secrets.is_empty() {
                continue;
            }
            let opener =
                manifest::opener(&self.manifest, stated, host).map_err(Refusal::Manifest)?;
            let seed: Seed<Host> = locket.child(host);
            for secret in secrets {
                let file = &secret.file;
                let value = self
                    .open(&locket, file)?
                    .with_context(|| format!("the secret `{file}` is missing"))?;
                let place = secret.place();
                let bytes = kernel::setting::seal(&seed, opener, &place, &value);
                let to = sealed.entry((opener.clone(), place)).or_default();
                to.insert(host.clone(), bytes);
            }
        }
        Ok(sealed)
    }

    /// Returns the value of the secret `file` of the directory, opened under `locket`; `None`
    /// where there is no such file.
    fn open(&self, locket: &Seed<Locket>, file: &SecretFile) -> Result<Option<Zeroizing<String>>> {
        let path = Path::new(&file.to_string()).to_owned();
        let Some(opened) = unseal(locket, &self.directory, &path)? else {
            return Ok(None);
        };
        let value = String::from_utf8(opened.to_vec()).ok().map(Zeroizing::new);
        value
            .map(Some)
            .with_context(|| format!("the secret `{file}` is no text"))
    }
}

/// Returns the value sealed in the file at `path` of the locket's directory `directory`, opened
/// under `locket` with `path`, `/`-separated, as its associated data; `None` where there is no
/// such file.
///
/// # Errors
///
/// Returns an error where `path` is not a relative path inside the directory, or the file does
/// not read, holds no sealed value or does not open under the key.
fn unseal(
    locket: &Seed<Locket>,
    directory: &Path,
    path: &Path,
) -> Result<Option<Zeroizing<Vec<u8>>>> {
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
    let opened = locket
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

/// Seals `value` under `root` as the secret `file` of the locket in `files`: writes the file, in
/// place of one there.
///
/// # Errors
///
/// Returns an error where `value` is no text, or the file does not write.
pub fn seal(root: &Seed<Root>, files: &Files, file: &SecretFile, value: &[u8]) -> Result<()> {
    if std::str::from_utf8(value).is_err() {
        bail!("the secret is no text");
    }
    let path = file.to_string();
    let sealed = files.locket(root).seal(&[path.as_bytes()], value);
    let file = files.directory.join(&path);
    let parent = file.parent().unwrap_or(&files.directory);
    std::fs::create_dir_all(parent)
        .with_context(|| format!("failed to create `{}`", parent.display()))?;
    identity::file::write(&file, 0o600, |out| {
        std::io::Write::write_all(out, &sealed.encode())
    })
    .with_context(|| format!("failed to write `{}`", file.display()))?;
    Ok(())
}

/// Seals the value sealed at `from`, a path of the locket's directory, as the secret `file` of
/// the locket in `files`, under `root`, and removes `from`'s file: a secret's path is its
/// associated data, so a secret that moves is sealed again.
///
/// # Errors
///
/// Returns an error where `from` is `file`'s own path or no path inside the directory, its file
/// is absent or does not open under the key, or a file does not write or remove.
pub fn moved(root: &Seed<Root>, files: &Files, from: &Path, file: &SecretFile) -> Result<()> {
    if associated(from)? == file.to_string() {
        bail!("the secret `{file}` is its own `--from`");
    }
    let opened = unseal(&files.locket(root), &files.directory, from)?
        .with_context(|| format!("no secret at `{}`", from.display()))?;
    seal(root, files, file, &opened)?;
    let old = files.directory.join(from);
    std::fs::remove_file(&old).with_context(|| format!("failed to remove `{}`", old.display()))
}

/// Returns each host's id, which `root` derives by the locket's name and the host's.
pub(crate) fn hosts(root: &Seed<Root>, files: &Files) -> BTreeMap<Name, HostId> {
    let locket = files.locket(root);
    let hosts = files.manifest.hosts.keys();
    hosts
        .map(|host| (host.clone(), locket.child(host).id().into()))
        .collect()
}

#[cfg(test)]
mod tests {
    use locket::declaration::{Platform, World};
    use locket::deploy::{Host as Evaluation, Requirements, Secret};
    use locket::interface::OPENER;
    use locket::nix::{Derivation, StorePath};

    use super::*;

    const LOCKET: &str = r#"
        name = "home"
        stores = ["exeter"]

        [hosts.exeter]
        platform = "x86_64-linux"
        modules = ["mail-server"]

        [hosts.york]
        platform = "x86_64-linux"

        [components.resend]
        hosts = ["exeter"]
        secrets = ["token"]

        [components.secrets]
        hosts = ["exeter", "york"]
    "#;

    fn files() -> (tempfile::TempDir, Files) {
        let directory = tempfile::tempdir().expect("a directory");
        std::fs::write(directory.path().join(Manifest::FILE), LOCKET).expect("locket.toml");
        let files = Files::read(directory.path()).expect("the locket");
        (directory, files)
    }

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    fn file(text: &str) -> SecretFile {
        text.parse().expect("a secret's file")
    }

    /// Returns the value `sealed` holds for `host`, as `host`'s kernel opens the setting `setting`
    /// of `component`.
    fn opened(
        files: &Files,
        root: &Seed<Root>,
        host: &str,
        (component, setting): (&str, &str),
        sealed: &[u8],
    ) -> Option<Vec<u8>> {
        let seed: Seed<Host> = files.locket(root).child(&name(host));
        let sealed = Sealed::decode(sealed).expect("sealed");
        let aad = [component.as_bytes(), setting.as_bytes()];
        seed.open(&aad, &sealed).ok().map(|value| value.to_vec())
    }

    // A component's secret sealed into the locket's directory is sealed again at each deploy to
    // each host of its component, the same each time, and opens on that host alone.
    #[test]
    fn a_component_s_secret_reaches_each_host_of_its_component_alone() {
        let (_directory, files) = files();
        let root = Seed::<Root>::generate();
        assert_eq!(
            files.sealed(&root).expect("no secret yet"),
            manifest::Sealed::new()
        );
        let token = file("secrets/resend/token.secret");
        seal(&root, &files, &token, b"re_123").expect("sealed");
        assert!(
            files
                .directory
                .join("secrets/resend/token.secret")
                .is_file()
        );
        let sealed = files.sealed(&root).expect("the secrets");
        assert_eq!(sealed, files.sealed(&root).expect("the secrets again"));
        let hosts = &sealed[&(name("resend"), "token".to_owned())];
        assert_eq!(hosts.keys().collect::<Vec<_>>(), ["exeter"]);
        let at = ("resend", "token");
        let exeter = opened(&files, &root, "exeter", at, &hosts["exeter"]);
        assert_eq!(exeter.as_deref(), Some(b"re_123".as_slice()));
        assert_eq!(opened(&files, &root, "york", at, &hosts["exeter"]), None);
        assert!(
            files.sealed(&Seed::<Root>::generate()).is_err(),
            "another key opens nothing"
        );
    }

    // Each secret a host reads is opened from its file and sealed to that host alone as a setting
    // of the host's opener, named by where the host places it.
    #[test]
    fn a_host_s_secrets_are_its_opener_s_settings_sealed_to_it_alone() {
        let (_directory, files) = files();
        let root = Seed::<Root>::generate();
        let resend = file("modules/mail-server/stalwart/secrets/resend-key.secret");
        seal(&root, &files, &resend, b"re_456").expect("sealed");
        let netrc = file("users/dyl/secrets/netrc.secret");
        seal(&root, &files, &netrc, b"machine example.org").expect("sealed");
        let secret = |name: &str, user: Option<&str>, file: SecretFile| Secret {
            name: name.parse().expect("a name"),
            user: user.map(|user| user.parse().expect("a user")),
            file,
        };
        let requirements = Requirements {
            secrets: vec![
                secret("resend-key", None, resend),
                secret("netrc", Some("dyl"), netrc),
            ],
            ..Requirements::default()
        };
        let system = Derivation {
            path: StorePath("/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-system.drv".into()),
            platform: Platform::X86_64Linux,
        };
        let evaluated = Evaluated {
            hosts: BTreeMap::from([(
                name("exeter"),
                Evaluation {
                    system,
                    requirements,
                },
            )]),
            ..Evaluated::default()
        };
        let world = World {
            imports: Vec::new(),
            exports: vec![OPENER.into()],
        };
        let requirements = "memory = \"1 MiB\"".parse().expect("a component's file");
        let stated = BTreeMap::from([(
            name("secrets"),
            Stated {
                world,
                requirements,
            },
        )]);
        let sealed = files
            .opened(&root, &stated, &evaluated)
            .expect("the secrets");
        assert_eq!(
            sealed,
            files
                .opened(&root, &stated, &evaluated)
                .expect("the secrets again")
        );
        let places: Vec<&str> = sealed.keys().map(|(_, place)| place.as_str()).collect();
        assert_eq!(places, ["dyl/netrc", "resend-key"]);
        let open = |place: &str, host: &str| {
            let to = &sealed[&(name("secrets"), place.to_owned())];
            assert_eq!(to.keys().collect::<Vec<_>>(), ["exeter"]);
            opened(&files, &root, host, ("secrets", place), &to["exeter"])
        };
        assert_eq!(
            open("resend-key", "exeter").as_deref(),
            Some(b"re_456".as_slice())
        );
        assert_eq!(
            open("dyl/netrc", "exeter").as_deref(),
            Some(b"machine example.org".as_slice())
        );
        assert_eq!(open("resend-key", "york"), None);
        let none = BTreeMap::new();
        let refused = files
            .opened(&root, &none, &evaluated)
            .expect_err("no opener");
        assert!(
            matches!(
                refused.downcast_ref::<Refusal>(),
                Some(Refusal::Manifest(manifest::Error::Unopened(_)))
            ),
            "{refused:?}"
        );
    }

    // A secret moved is sealed again at its new path from the key alone: the new file opens to
    // the same value, and the old one is gone. A path outside the directory is refused, as is a
    // secret's own path.
    #[test]
    fn a_moved_secret_is_sealed_at_its_new_path() {
        let (_directory, files) = files();
        let root = Seed::<Root>::generate();
        let old = file("users/dyl/secrets/netrc.secret");
        seal(&root, &files, &old, b"machine example.org").expect("sealed");
        let new = file("modules/mail-server/stalwart/secrets/netrc.secret");
        let from = Path::new("users/dyl/secrets/netrc.secret");
        moved(&root, &files, from, &new).expect("moved");
        let locket = files.locket(&root);
        assert_eq!(
            files
                .open(&locket, &new)
                .expect("it opens")
                .as_deref()
                .map(String::as_str),
            Some("machine example.org")
        );
        assert!(!files.directory.join(from).exists());
        let own = Path::new("modules/mail-server/stalwart/secrets/netrc.secret");
        assert!(moved(&root, &files, own, &new).is_err());
        assert!(moved(&root, &files, Path::new("../elsewhere.secret"), &old).is_err());
    }
}
