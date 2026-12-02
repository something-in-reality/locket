//! The host's secrets: its named secrets and the managed files that hold a secret, each rekeyed
//! for the host, opened with the host's seed into a new directory beside one link, which the link
//! then names, as agenix and sops-nix swap theirs. On NixOS `locket-secrets.service` opens them
//! (`Secrets`) into a directory on a ramfs below `/run`; on a Mac the process opens them at its
//! start, in its state directory.
//!
//! Below the directory, a named secret sits at `<name>`, owned by the opening process's user and
//! readable by it alone: on NixOS root, whose service manager hands it to the units that read it.
//! A managed file sits at `home/<owner>/<path>`, owned by its owner and the owner's group and
//! readable by its owner alone; each `home/<owner>` directory is its owner's, mode 0500, so no
//! other user lists the names below it; `lib.compose` links the path below the owner's home to it
//! through the link, so every such path names an opened secret while they are opened again.

use std::collections::BTreeMap;
use std::fs::Permissions;
use std::io::Write as _;
use std::os::unix::fs::{PermissionsExt as _, chown, fchown};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use identity::{Host, Seed};
use protocol::process::{Content, File, RekeyedSecret, SecretName};
#[cfg(target_os = "linux")]
use serde::Deserialize;

/// The mode of an opened secret: read by its owner.
const MODE: u32 = 0o400;

/// The mode of an owner's directory: read and searched by its owner.
const OWNER: u32 = 0o500;

/// The mode of an owner's directory while its generation is removed: its owner's alone.
const REMOVED: u32 = 0o700;

/// The mode of a generation's directory and of its `home/`: searched by every user, so each
/// reaches its own directory below.
const SEARCHED: u32 = 0o755;

/// The prefix of a generation's directory, which tells it apart from the link beside it.
const GENERATION: &str = ".tmp";

/// `locket secrets`, which `locket-secrets.service` runs on a NixOS host: the file of the
/// host's secrets, and the link to open them below.
#[cfg(target_os = "linux")]
#[derive(Debug, clap::Args)]
pub struct Secrets {
    /// The host's secrets, as TOML: `files`, the managed files that hold a secret, and `secrets`,
    /// the named secrets
    #[arg(long)]
    pub config: PathBuf,
    /// The link to the directory the secrets are opened into, which each managed file's
    /// destination links through
    #[arg(long)]
    pub secrets: PathBuf,
}

/// The file [`Secrets::config`] names.
#[cfg(target_os = "linux")]
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct Config {
    /// The managed files that hold a secret.
    files: Vec<File>,
    /// The named secrets.
    secrets: BTreeMap<SecretName, RekeyedSecret>,
}

#[cfg(target_os = "linux")]
impl Secrets {
    /// Opens each secret the file `config` names with `seed` below the link `secrets` ([`open`]).
    ///
    /// # Errors
    ///
    /// The file failing to read or parse, and what [`open`] returns.
    pub(crate) fn place(&self, seed: &Seed<Host>) -> Result<()> {
        let text = fs_err::read_to_string(&self.config)?;
        let Config { files, secrets } = toml::from_str(&text)
            .with_context(|| format!("failed to read the secrets `{}`", self.config.display()))?;
        open(&files, &secrets, seed, &self.secrets)
    }
}

/// Opens each of `secrets` and each secret among `files` with `seed` into a new directory below
/// `<link>.d`, points `link` at it, and removes every other generation there. Each owner's
/// directory is given its owner and mode once its secrets are written, so a process that is not
/// root opens its own user's.
///
/// # Errors
///
/// A secret that fails to open, an owner the host lacks or this process may not give a file to,
/// and the directories or the link failing to write.
pub(crate) fn open(
    files: &[File],
    secrets: &BTreeMap<SecretName, RekeyedSecret>,
    seed: &Seed<Host>,
    link: &Path,
) -> Result<()> {
    let generations = link.with_extension("d");
    fs_err::create_dir_all(&generations)?;
    let directory = tempfile::Builder::new()
        .prefix(GENERATION)
        .permissions(Permissions::from_mode(SEARCHED))
        .tempdir_in(&generations)?
        .keep();
    let directory = directory.as_path();
    for (name, secret) in secrets {
        let plaintext = secret
            .open(seed)
            .with_context(|| format!("failed to open secret `{name}`"))?;
        let path = directory.join(name.as_str());
        identity::file::write(&path, MODE, |opened| opened.write_all(&plaintext))
            .with_context(|| format!("failed to write `{}`", path.display()))?;
    }
    let home = directory.join(SecretName::HOME);
    fs_err::create_dir(&home)?;
    fs_err::set_permissions(&home, Permissions::from_mode(SEARCHED))?;
    let mut owners: BTreeMap<PathBuf, (u32, u32)> = BTreeMap::new();
    for file in files {
        let Content::Secret(secret) = &file.content else {
            continue;
        };
        let plaintext = secret
            .open(seed)
            .with_context(|| format!("failed to open the secret of {file}"))?;
        let owner = uzers::get_user_by_name(file.owner.as_str())
            .with_context(|| format!("user `{}` not found on the host", file.owner))?;
        let (uid, gid) = (owner.uid(), owner.primary_group_id());
        let owned = home.join(file.owner.as_str());
        let path = file.path.below(&owned);
        fs_err::create_dir_all(path.parent().unwrap_or(&owned))?;
        identity::file::write(&path, MODE, |opened| {
            opened.write_all(&plaintext)?;
            fchown(&*opened, Some(uid), Some(gid))
        })
        .with_context(|| format!("failed to write `{}`", path.display()))?;
        owners.insert(owned, (uid, gid));
    }
    for (owned, (uid, gid)) in owners {
        chown(&owned, Some(uid), Some(gid))
            .with_context(|| format!("failed to give `{}` its owner", owned.display()))?;
        fs_err::set_permissions(&owned, Permissions::from_mode(OWNER))?;
    }
    let swapped = generations.join(".link");
    if swapped.exists() {
        fs_err::remove_file(&swapped)?;
    }
    fs_err::os::unix::fs::symlink(directory, &swapped)?;
    fs_err::rename(&swapped, link)?;
    for entry in fs_err::read_dir(&generations)? {
        let entry = entry?;
        let generation = entry.file_name().to_string_lossy().starts_with(GENERATION);
        if generation && entry.path() != directory {
            remove(&entry.path())?;
        }
    }
    Ok(())
}

/// Removes the generation `generation`, each owner's directory below its `home/` made writable by
/// its owner first, so a process that is not root removes its own user's.
fn remove(generation: &Path) -> Result<()> {
    let home = generation.join(SecretName::HOME);
    if home.is_dir() {
        for owned in fs_err::read_dir(&home)? {
            let owned = owned?.path();
            if owned.is_dir() {
                fs_err::set_permissions(&owned, Permissions::from_mode(REMOVED))?;
            }
        }
    }
    fs_err::remove_dir_all(generation)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use identity::Root;

    use super::*;

    /// The seed of a host `laptop`.
    fn laptop() -> Seed<Host> {
        Seed::<Root>::generate()
            .child(&"dev".parse().expect("a name"))
            .child(&"laptop".parse().expect("a name"))
    }

    /// The name of this process's user.
    fn user() -> String {
        let user = uzers::get_user_by_uid(uzers::get_current_uid()).expect("this process's user");
        user.name().to_str().expect("a UTF-8 name").to_owned()
    }

    /// A secret of `owner` at `path` below its home, holding `plaintext` sealed under `seed`.
    fn secret(seed: &Seed<Host>, owner: &str, path: &str, plaintext: &[u8]) -> File {
        let associated_data = [
            "users/owner/home/token.secret".to_owned(),
            format!("~/{path}"),
        ];
        File {
            owner: owner.parse().expect("a user name"),
            path: path.to_owned().try_into().expect("a path"),
            content: Content::Secret(RekeyedSecret {
                sealed: seed.seal(&associated_data.each_ref().map(String::as_bytes), plaintext),
                associated_data,
            }),
        }
    }

    /// The named secret `name`, holding `plaintext` sealed under `seed`.
    fn named(seed: &Seed<Host>, name: &str, plaintext: &[u8]) -> (SecretName, RekeyedSecret) {
        let associated_data = [
            format!("modules/mail/secrets/{name}.secret"),
            name.to_owned(),
        ];
        let secret = RekeyedSecret {
            sealed: seed.seal(&associated_data.each_ref().map(String::as_bytes), plaintext),
            associated_data,
        };
        (name.parse().expect("a secret's name"), secret)
    }

    /// Returns the permission bits of `path`.
    fn mode(path: &Path) -> u32 {
        let metadata = fs_err::metadata(path).expect("the file");
        metadata.permissions().mode() & 0o777
    }

    // A process opens the secrets as its own user, as a Mac's does: each named secret at its name
    // through the link, and each managed file at `home/<owner>/<path>`, readable by its owner
    // alone, below the owner's directory of mode 0500. Opening again swaps the link to a new
    // generation and removes the one before, whose owner's directory the process may not write;
    // a secret no longer named is then gone from the link.
    #[test]
    fn secrets_open_through_the_link_and_the_generation_before_is_removed() {
        let dir = tempfile::tempdir().expect("a directory");
        let link = dir.path().join("secrets");
        let (seed, owner) = (laptop(), user());
        let files = [
            secret(&seed, &owner, ".token", b"first"),
            secret(&seed, &owner, ".config/git/credentials", b"second"),
        ];
        let secrets = BTreeMap::from([named(&seed, "relay-key", b"third")]);
        open(&files, &secrets, &seed, &link).expect("the secrets");
        let owned = link.join("home").join(&owner);
        assert_eq!(
            fs_err::read(owned.join(".token")).expect("a secret"),
            b"first"
        );
        let credentials = owned.join(".config/git/credentials");
        assert_eq!(fs_err::read(&credentials).expect("a secret"), b"second");
        assert_eq!(mode(&credentials), MODE);
        assert_eq!(mode(&owned), OWNER);
        let key = link.join("relay-key");
        assert_eq!(fs_err::read(&key).expect("a named secret"), b"third");
        assert_eq!(mode(&key), MODE);
        let first = fs_err::read_link(&link).expect("the link");

        open(&files[..1], &BTreeMap::new(), &seed, &link).expect("the secrets again");
        let second = fs_err::read_link(&link).expect("the link");
        assert_ne!(first, second);
        assert!(!first.exists(), "the generation before is removed");
        assert_eq!(
            fs_err::read(owned.join(".token")).expect("a secret"),
            b"first"
        );
        assert!(!credentials.exists());
        assert!(!key.exists());
        let generations = fs_err::read_dir(link.with_extension("d")).expect("the generations");
        assert_eq!(generations.count(), 1);
    }

    // `locket secrets` opens the secrets its file names below its link, and refuses a file of
    // any other shape.
    #[cfg(target_os = "linux")]
    #[test]
    fn secrets_open_the_files_their_file_names() {
        let dir = tempfile::tempdir().expect("a directory");
        let (seed, owner) = (laptop(), user());
        let secrets = Secrets {
            config: dir.path().join("secrets.toml"),
            secrets: dir.path().join("secrets"),
        };
        let config = Config {
            files: vec![secret(&seed, &owner, ".token", b"first")],
            secrets: BTreeMap::from([named(&seed, "relay-key", b"second")]),
        };
        let text = toml::to_string(&config).expect("the file as TOML");
        fs_err::write(&secrets.config, text).expect("the file");
        secrets.place(&seed).expect("the secrets");
        let token = secrets.secrets.join("home").join(&owner).join(".token");
        assert_eq!(fs_err::read(token).expect("a secret"), b"first");
        let key = secrets.secrets.join("relay-key");
        assert_eq!(fs_err::read(key).expect("a named secret"), b"second");

        fs_err::write(&secrets.config, "files = []\nsecrets = {}\nusers = []\n").expect("the file");
        assert!(secrets.place(&seed).is_err());
    }
}
