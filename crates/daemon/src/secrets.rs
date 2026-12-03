//! The secrets a host reads ([`protocol::process::Secrets`]), opened with the host's seed into a
//! new directory beside one link, which the link then names, as agenix and sops-nix swap theirs.
//! On NixOS `locket-secrets.service` opens them (`Secrets`) into a directory on a ramfs below
//! `/run`; on a Mac the process opens them at its start, in its state directory.
//!
//! Below the directory, a service's secret sits at its name, sealed or derived from the seed, a
//! signing key as an unencrypted PKCS#8 v1 PEM private key (RFC 8410), owned by root and read by
//! root alone, whose service manager hands it to the services that read
//! it. A user's sits at `<user>/<name>`, in a directory of the user's own, owned by the user and
//! read by the user alone.

use std::fs::Permissions;
use std::io::{self, Write as _};
use std::ops::Deref;
use std::os::unix::fs::{PermissionsExt as _, fchown};
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use ed25519_dalek::pkcs8::spki::der::pem::LineEnding;
use ed25519_dalek::pkcs8::{EncodePrivateKey as _, KeypairBytes};
use identity::{Host, Seed, UserName};
use protocol::process::{RekeyedSecret, Secret, Secrets as Read};
#[cfg(target_os = "linux")]
use serde::Deserialize;

/// The mode of an opened secret: read by its owner.
const MODE: u32 = 0o400;

/// The mode of a user's directory: listed and searched by the user alone.
const USER: u32 = 0o500;

/// The mode of a user's directory while it is removed.
const REMOVED: u32 = 0o700;

/// The mode of a generation's directory: searched by every user, so each reaches their own.
const SEARCHED: u32 = 0o755;

/// The prefix of a generation's directory, which tells it apart from the link beside it.
const GENERATION: &str = ".tmp";

/// `locket secrets`, which `locket-secrets.service` runs on a NixOS host: the file of the
/// secrets the host reads, and the link to open them below.
#[cfg(target_os = "linux")]
#[derive(Debug, clap::Args)]
pub struct Secrets {
    /// The secrets, as TOML: `secrets`, the host's process's
    #[arg(long)]
    pub config: PathBuf,
    /// The link to the directory the secrets are opened into
    #[arg(long)]
    pub secrets: PathBuf,
}

/// The file [`Secrets::config`] names.
#[cfg(target_os = "linux")]
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct Config {
    /// The secrets the host reads.
    secrets: Read,
}

#[cfg(target_os = "linux")]
impl Secrets {
    /// Opens the secrets the file `config` names with `seed` below the link `secrets` ([`open`]).
    ///
    /// # Errors
    ///
    /// The file failing to read or parse, and what [`open`] returns.
    pub(crate) fn place(&self, seed: &Seed<Host>) -> Result<()> {
        let text = fs_err::read_to_string(&self.config)?;
        let Config { secrets } = toml::from_str(&text)
            .with_context(|| format!("failed to read the secrets `{}`", self.config.display()))?;
        open(&secrets, seed, &self.secrets)
    }
}

/// Opens `secrets` with `seed` into a new directory below `<link>.d`, as the module's
/// documentation lays them out, points `link` at it, and removes every other generation there.
/// A generation that fails to fill is removed.
///
/// # Errors
///
/// A secret that fails to open or names another placement in its associated data, a user missing
/// from the host or this process may not give a file to, and the directories or the link failing
/// to write.
pub(crate) fn open(secrets: &Read, seed: &Seed<Host>, link: &Path) -> Result<()> {
    let generations = link.with_extension("d");
    fs_err::create_dir_all(&generations)?;
    let directory = tempfile::Builder::new()
        .prefix(GENERATION)
        .permissions(Permissions::from_mode(SEARCHED))
        .tempdir_in(&generations)?
        .keep();
    if let Err(error) = fill(secrets, seed, &directory) {
        remove(&directory)?;
        return Err(error);
    }
    // Beside the link, so the rename stays within the link's filesystem: the generations may be
    // a mount of their own.
    let swapped = link.with_extension("link");
    match fs_err::remove_file(&swapped) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    fs_err::os::unix::fs::symlink(&directory, &swapped)?;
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

/// Opens `secrets` with `seed` into `directory`: a service's at its name, a user's at
/// `<user>/<name>` in a directory given to the user.
fn fill(secrets: &Read, seed: &Seed<Host>, directory: &Path) -> Result<()> {
    let write = |path: &Path, plaintext: &[u8], owner: Option<(u32, u32)>| {
        identity::file::write(path, MODE, |opened| {
            opened.write_all(plaintext)?;
            match owner {
                Some((uid, gid)) => fchown(&*opened, Some(uid), Some(gid)),
                None => Ok(()),
            }
        })
        .with_context(|| format!("failed to write `{}`", path.display()))
    };
    for (name, secret) in &secrets.services {
        let path = directory.join(name.as_str());
        match secret {
            Secret::Sealed(secret) => write(&path, &opened(secret, seed, name.as_str())?, None)?,
            Secret::Derived => {
                let derived = seed.derived_secret(name.as_str());
                write(&path, derived.as_bytes(), None)?;
            }
            Secret::Ed25519 => {
                let key = KeypairBytes {
                    secret_key: seed.ed25519_key(name.as_str()).to_bytes(),
                    public_key: None,
                };
                let pem = key
                    .to_pkcs8_pem(LineEnding::LF)
                    .with_context(|| format!("failed to encode signing key `{name}`"))?;
                write(&path, pem.as_bytes(), None)?;
            }
            Secret::P256 => {
                let key = p256::SecretKey::from(seed.p256_key(name.as_str()));
                let pem = key
                    .to_pkcs8_pem(LineEnding::LF)
                    .with_context(|| format!("failed to encode signing key `{name}`"))?;
                write(&path, pem.as_bytes(), None)?;
            }
        }
    }
    for (user, secrets) in &secrets.users {
        let owner = owner(user)?;
        let own = directory.join(user.as_str());
        fs_err::create_dir(&own)?;
        for (name, secret) in secrets {
            let plaintext = opened(secret, seed, &format!("{user}/{name}"))?;
            write(&own.join(name.as_str()), &plaintext, Some(owner))?;
        }
        std::os::unix::fs::chown(&own, Some(owner.0), Some(owner.1))
            .with_context(|| format!("failed to give `{}` to `{user}`", own.display()))?;
        fs_err::set_permissions(&own, Permissions::from_mode(USER))?;
    }
    Ok(())
}

/// Opens `secret` with `seed`, once its associated data places it at `placement`.
fn opened(
    secret: &RekeyedSecret,
    seed: &Seed<Host>,
    placement: &str,
) -> Result<impl Deref<Target = Vec<u8>> + use<>> {
    let [source, placed] = &secret.associated_data;
    if placed != placement {
        bail!("secret `{source}` is sealed for `{placed}`, not `{placement}`");
    }
    secret
        .open(seed)
        .with_context(|| format!("failed to open secret `{source}` at `{placement}`"))
}

/// Returns the uid and primary gid of `user`.
fn owner(user: &UserName) -> Result<(u32, u32)> {
    let found = uzers::get_user_by_name(user.as_str())
        .with_context(|| format!("user `{user}` not found on the host"))?;
    Ok((found.uid(), found.primary_group_id()))
}

/// Removes the generation `directory`, first letting its owner write each user's directory in it,
/// which its owner may not otherwise empty.
fn remove(directory: &Path) -> Result<()> {
    for entry in fs_err::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            fs_err::set_permissions(entry.path(), Permissions::from_mode(REMOVED))?;
        }
    }
    fs_err::remove_dir_all(directory)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::os::unix::fs::MetadataExt as _;

    use identity::Root;
    use protocol::process::{RekeyedSecret, SecretName};

    use ed25519_dalek::pkcs8::DecodePrivateKey;

    use super::*;

    /// The seed of a host `laptop`.
    fn laptop() -> Seed<Host> {
        Seed::<Root>::generate()
            .child(&"dev".parse().expect("a name"))
            .child(&"laptop".parse().expect("a name"))
    }

    /// The secret `name`, placed at `placement`, holding `plaintext` sealed under `seed`.
    fn secret(
        seed: &Seed<Host>,
        name: &str,
        placement: &str,
        plaintext: &[u8],
    ) -> (SecretName, RekeyedSecret) {
        let associated_data = [
            format!("modules/mail/stalwart/secrets/{name}.secret"),
            placement.to_owned(),
        ];
        let secret = RekeyedSecret {
            sealed: seed.seal(&associated_data.each_ref().map(String::as_bytes), plaintext),
            associated_data,
        };
        (name.parse().expect("a secret's name"), secret)
    }

    /// Returns `(name, secret)` as a service reads it, sealed.
    fn sealed((name, secret): (SecretName, RekeyedSecret)) -> (SecretName, Secret) {
        (name, Secret::Sealed(secret))
    }

    /// This process's user.
    fn user() -> UserName {
        let name = uzers::get_current_username().expect("this process's user");
        name.to_str()
            .expect("a UTF-8 name")
            .parse()
            .expect("a user's name")
    }

    /// The secrets a host reads: a service's sealed `relay-key`, derived `admin-password` and
    /// signing key `dkim`, and this process's user's `git-token`.
    fn read(seed: &Seed<Host>) -> Read {
        let user = user();
        Read {
            services: BTreeMap::from([
                sealed(secret(seed, "relay-key", "relay-key", b"first")),
                (
                    "admin-password".parse().expect("a secret's name"),
                    Secret::Derived,
                ),
                ("dkim".parse().expect("a secret's name"), Secret::Ed25519),
            ]),
            users: BTreeMap::from([(
                user.clone(),
                BTreeMap::from([secret(
                    seed,
                    "git-token",
                    &format!("{user}/git-token"),
                    b"second",
                )]),
            )]),
        }
    }

    /// Returns the permission bits of `path`.
    fn mode(path: &Path) -> u32 {
        let metadata = fs_err::metadata(path).expect("the file");
        metadata.permissions().mode() & 0o777
    }

    // A process opens the secrets as its own user, as a Mac's does: a service's at its name, a
    // derived one as the seed derives it, and a user's in the user's own directory, each read by
    // its owner alone. Opening again swaps the link to a new generation and removes the one
    // before; a secret no longer named is then gone from the link.
    #[test]
    fn secrets_open_through_the_link_and_the_generation_before_is_removed() {
        let dir = tempfile::tempdir().expect("a directory");
        let link = dir.path().join("secrets");
        let seed = laptop();
        open(&read(&seed), &seed, &link).expect("the secrets");
        let key = link.join("relay-key");
        assert_eq!(fs_err::read(&key).expect("a secret"), b"first");
        assert_eq!(mode(&key), MODE);
        let password = link.join("admin-password");
        let derived = seed.derived_secret("admin-password");
        assert_eq!(
            fs_err::read(&password).expect("a secret"),
            derived.as_bytes()
        );
        assert_eq!(mode(&password), MODE);
        let dkim = fs_err::read_to_string(link.join("dkim")).expect("a signing key");
        let opened: ed25519_dalek::SigningKey =
            DecodePrivateKey::from_pkcs8_pem(&dkim).expect("a PKCS#8 key");
        assert_eq!(opened.to_bytes(), seed.ed25519_key("dkim").to_bytes());
        // Version 0 and no public key: 48 bytes, `MC4CAQAw` in base64.
        assert!(
            dkim.starts_with("-----BEGIN PRIVATE KEY-----\nMC4CAQAw"),
            "{dkim}"
        );
        let own = link.join(user().as_str());
        let token = own.join("git-token");
        assert_eq!(fs_err::read(&token).expect("a secret"), b"second");
        assert_eq!(mode(&token), MODE);
        assert_eq!(mode(&own), USER);
        assert_eq!(
            fs_err::metadata(&token).expect("the file").uid(),
            uzers::get_current_uid()
        );
        let first = fs_err::read_link(&link).expect("the link");

        let fewer = Read {
            services: BTreeMap::from([sealed(secret(&seed, "relay-key", "relay-key", b"first"))]),
            ..Read::default()
        };
        open(&fewer, &seed, &link).expect("the secrets again");
        let second = fs_err::read_link(&link).expect("the link");
        assert_ne!(first, second);
        assert!(!first.exists(), "the generation before is removed");
        assert_eq!(fs_err::read(&key).expect("a secret"), b"first");
        assert!(!token.exists());
        assert!(!password.exists());
        let generations = fs_err::read_dir(link.with_extension("d")).expect("the generations");
        assert_eq!(generations.count(), 1);
    }

    // A sealed secret whose associated data places it elsewhere is refused, and the generation
    // it failed to fill is removed; a `<link>.link` left dangling beside the link is replaced.
    #[test]
    fn a_secret_placed_elsewhere_is_refused_and_its_generation_removed() {
        let dir = tempfile::tempdir().expect("a directory");
        let link = dir.path().join("secrets");
        let generations = link.with_extension("d");
        let seed = laptop();
        let moved = Read {
            services: BTreeMap::from([sealed(secret(&seed, "relay-key", "api-token", b"key"))]),
            ..Read::default()
        };
        open(&moved, &seed, &link).expect_err("a secret placed elsewhere");
        let left = fs_err::read_dir(&generations).expect("the generations");
        assert_eq!(left.count(), 0);

        fs_err::os::unix::fs::symlink(dir.path().join("gone"), link.with_extension("link"))
            .expect("a dangling link");
        open(&read(&seed), &seed, &link).expect("the secrets");
        assert_eq!(
            fs_err::read(link.join("relay-key")).expect("a secret"),
            b"first"
        );
    }

    // `locket secrets` opens the secrets its file names below its link, and refuses a file of any
    // other shape.
    #[cfg(target_os = "linux")]
    #[test]
    fn secrets_open_the_secrets_their_file_names() {
        let dir = tempfile::tempdir().expect("a directory");
        let seed = laptop();
        let secrets = Secrets {
            config: dir.path().join("secrets.toml"),
            secrets: dir.path().join("secrets"),
        };
        let config = Config {
            secrets: read(&seed),
        };
        let text = toml::to_string(&config).expect("the file as TOML");
        fs_err::write(&secrets.config, text).expect("the file");
        secrets.place(&seed).expect("the secrets");
        let key = secrets.secrets.join("relay-key");
        assert_eq!(fs_err::read(&key).expect("a secret"), b"first");
        assert_eq!(mode(&key), MODE);
        let token = secrets.secrets.join(user().as_str()).join("git-token");
        assert_eq!(fs_err::read(&token).expect("a secret"), b"second");

        fs_err::write(&secrets.config, "secrets = {}\ngroup = \"locket\"\n").expect("the file");
        assert!(secrets.place(&seed).is_err());
    }
}
