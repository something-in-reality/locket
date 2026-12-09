//! [`Files`]: the locket's directory, its `locket.toml` and its sealed secrets.
//!
//! A component's secret `secret` is the file `secrets/<component>/<secret>.secret` of the
//! locket's directory ([`secret`]): its value sealed under the locket's seed, with the file's path
//! as associated data. [`seal`] writes it. A derived secret has no file: its value is the one the
//! locket's seed derives by the component's name and the secret's ([`Seed::secret`]). Each deploy
//! opens or derives each secret with the key and seals it to each host it reaches
//! ([`Files::sealed`]), as the kernel of that host opens it ([`kernel::setting::seal`]); sealing is
//! deterministic, so a secret unchanged is sealed the same.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use identity::{Format as _, Host, Locket, Root, Sealed, Seed};
use locket::Name;
use locket::declaration::HostId;
use manifest::Manifest;

/// The directory of the locket's sealed secrets.
pub const SECRETS: &str = "secrets";

/// The suffix of a sealed secret's file.
const SUFFIX: &str = ".secret";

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
        let manifest = text.parse::<Manifest>().map_err(crate::Refusal::Manifest)?;
        Ok(Files {
            directory: directory.to_owned(),
            manifest,
        })
    }

    /// Returns the locket's seed, which `root` derives by the locket's name.
    pub fn locket(&self, root: &Seed<Root>) -> Seed<Locket> {
        root.child(&self.manifest.name)
    }

    /// Returns each component's secrets sealed to each host they reach: those whose files the
    /// directory holds, and each derived secret.
    ///
    /// # Errors
    ///
    /// Returns an error where a secret's file does not read or open under the key, or holds no
    /// text.
    pub fn sealed(&self, root: &Seed<Root>) -> Result<manifest::Sealed> {
        let locket = self.locket(root);
        let mut sealed = manifest::Sealed::new();
        for (component, stated) in &self.manifest.components {
            let mut seal = |secret: &manifest::Secret, value: &str| {
                let hosts = stated.sealed_to(secret).iter().map(|host| {
                    let seed: Seed<Host> = locket.child(host);
                    let bytes = kernel::setting::seal(&seed, component, &secret.name, value);
                    (host.clone(), bytes)
                });
                let key = (component.clone(), secret.name.clone());
                sealed.insert(key, hosts.collect());
            };
            for filed in &stated.secrets {
                let path = secret(component.as_str(), &filed.name);
                if let Some(value) = self.open(&locket, &path)? {
                    seal(filed, &value);
                }
            }
            for derived in &stated.derived {
                seal(derived, &locket.secret(component, &derived.name));
            }
        }
        Ok(sealed)
    }

    /// Returns the value of the secret whose file is `path` of the directory, opened under
    /// `locket`; `None` where there is no such file.
    fn open(&self, locket: &Seed<Locket>, path: &Path) -> Result<Option<String>> {
        let file = self.directory.join(path);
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
            .open(&[associated(path).as_bytes()], &sealed)
            .with_context(failed)?;
        let value = String::from_utf8(opened.to_vec()).ok();
        value
            .map(Some)
            .with_context(|| format!("the secret `{}` is no text", path.display()))
    }
}

/// Returns the path, in the locket's directory, of the file of the secret `secret` of the
/// component `component`.
pub fn secret(component: &str, secret: &str) -> PathBuf {
    Path::new(SECRETS)
        .join(component)
        .join(format!("{secret}{SUFFIX}"))
}

/// Returns the associated data a secret's file is sealed with: its path, `/`-separated.
fn associated(path: &Path) -> String {
    let parts: Vec<String> = path
        .iter()
        .map(|part| part.to_string_lossy().into_owned())
        .collect();
    parts.join("/")
}

/// Seals `value` as the secret `secret` of the component `component` of the locket in `files`,
/// under `root`: writes its file, in place of one there.
///
/// # Errors
///
/// Returns an error where `locket.toml` places no such component or states no such secret of
/// it, `value` is no text, or the file does not write.
pub fn seal(
    root: &Seed<Root>,
    files: &Files,
    component: &Name,
    name: &str,
    value: &[u8],
) -> Result<()> {
    let Some(placed) = files.manifest.components.get(component) else {
        bail!("`{component}` is no component of `{}`", Manifest::FILE);
    };
    if !placed.secrets.iter().any(|secret| secret.name == name) {
        bail!("`{component}` states no secret `{name}`");
    }
    if std::str::from_utf8(value).is_err() {
        bail!("the secret is no text");
    }
    let path = secret(component.as_str(), name);
    let sealed = files
        .locket(root)
        .seal(&[associated(&path).as_bytes()], value);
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
    use super::*;

    const LOCKET: &str = r#"
        name = "home"
        stores = ["exeter"]

        [hosts.exeter]
        platform = "x86_64-linux"

        [hosts.york]
        platform = "x86_64-linux"

        [components.resend]
        hosts = ["exeter"]
        secrets = ["token"]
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

    // A secret sealed into the locket's directory is sealed again at each deploy to each host of
    // its component, the same each time, and opens on that host alone.
    #[test]
    fn a_sealed_secret_reaches_each_host_of_its_component_alone() {
        let (_directory, files) = files();
        let root = Seed::<Root>::generate();
        assert_eq!(
            files.sealed(&root).expect("no secret yet"),
            manifest::Sealed::new()
        );
        seal(&root, &files, &name("resend"), "token", b"re_123").expect("sealed");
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
        let exeter: Seed<Host> = files.locket(&root).child(&name("exeter"));
        let opened = exeter.open(
            &[b"resend".as_slice(), b"token".as_slice()],
            &Sealed::decode(&hosts["exeter"]).expect("sealed"),
        );
        assert_eq!(*opened.expect("it opens"), b"re_123");
        let york: Seed<Host> = files.locket(&root).child(&name("york"));
        assert!(
            york.open(
                &[b"resend".as_slice(), b"token".as_slice()],
                &Sealed::decode(&hosts["exeter"]).expect("sealed")
            )
            .is_err()
        );
        assert!(
            files.sealed(&Seed::<Root>::generate()).is_err(),
            "another key opens nothing"
        );
    }

    // A secret no component states is refused.
    #[test]
    fn a_secret_no_component_states_is_refused() {
        let (_directory, files) = files();
        let root = Seed::<Root>::generate();
        assert!(seal(&root, &files, &name("resend"), "other", b"x").is_err());
        assert!(seal(&root, &files, &name("site"), "token", b"x").is_err());
    }

    // A secret that states one of its component's two hosts is sealed to that host alone. A
    // derived secret has no file and is sealed like any: the value the locket derives, the same at
    // each deploy, opening on each host of its component.
    #[test]
    fn a_secret_reaches_the_hosts_it_states_and_a_derived_one_is_sealed_without_a_file() {
        let directory = tempfile::tempdir().expect("a directory");
        let text = LOCKET.replace(
            "hosts = [\"exeter\"]\n        secrets = [\"token\"]",
            "hosts = [\"exeter\", \"york\"]\n        \
             secrets = [{ name = \"token\", hosts = [\"exeter\"] }]\n        \
             derived = [\"password\"]",
        );
        std::fs::write(directory.path().join(Manifest::FILE), text).expect("locket.toml");
        let files = Files::read(directory.path()).expect("the locket");
        let root = Seed::<Root>::generate();
        assert!(seal(&root, &files, &name("resend"), "password", b"x").is_err());
        seal(&root, &files, &name("resend"), "token", b"re_123").expect("sealed");
        let sealed = files.sealed(&root).expect("the secrets");
        assert_eq!(sealed, files.sealed(&root).expect("the secrets again"));
        let token = &sealed[&(name("resend"), "token".to_owned())];
        assert_eq!(token.keys().collect::<Vec<_>>(), ["exeter"]);
        let password = &sealed[&(name("resend"), "password".to_owned())];
        assert_eq!(password.keys().collect::<Vec<_>>(), ["exeter", "york"]);
        let locket = files.locket(&root);
        let york: Seed<Host> = locket.child(&name("york"));
        let opened = york.open(
            &[b"resend".as_slice(), b"password".as_slice()],
            &Sealed::decode(&password["york"]).expect("sealed"),
        );
        let derived = locket.secret(&name("resend"), "password");
        assert_eq!(*opened.expect("it opens"), derived.as_bytes());
    }
}
