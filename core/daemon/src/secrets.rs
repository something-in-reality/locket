//! [`Opened`]: the secrets a host reads, opened with the host's credential into a new directory
//! beside one link, which the link then names, as agenix and sops-nix swap theirs ([`open`]). On
//! NixOS `locket-secrets.service` opens them (`locket-daemon secrets`) into a directory on a
//! ramfs below `/run`; on a Mac the daemon opens them at its start.
//!
//! Below the directory, a service's secret sits at its name, sealed or derived from the seed, a
//! signing key as an unencrypted PKCS#8 v1 PEM private key (RFC 8410), owned by root and read by
//! root alone, whose service manager hands it to the services that read it. A user's sits at
//! `<user>/<name>`, in a directory of the user's own, owned by the user and read by the user
//! alone. Each unit's `Credential<Unit>`, which the host derives from its own, sits at
//! `units/<unit>`, read by root alone, which systemd loads into the unit's service as the
//! credential `locket`. A token ([`identity::token`]) signed with the host's P-256 key of its name
//! sits at its name, given to its group and read by the opener and the group, valid for
//! [`LIFETIME`](identity::token::LIFETIME) from its opening, so the opener runs again within it.

use std::collections::BTreeMap;
use std::fs::Permissions;
use std::io::Write as _;
use std::ops::Deref;
use std::os::unix::fs::{PermissionsExt as _, fchown};
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use ed25519_dalek::pkcs8::spki::der::pem::LineEnding;
use ed25519_dalek::pkcs8::{EncodePrivateKey as _, KeypairBytes};
use identity::{Credential, Host, Id, Name, Sealed, Seed, UserName, file};
use serde::{Deserialize, Serialize};

/// The mode of an opened secret: read by its owner.
const MODE: u32 = 0o400;

/// The mode of an opened token: read by its owner and its group.
const TOKEN: u32 = 0o440;

/// The mode of a user's directory: listed and searched by the user alone.
const USER: u32 = 0o500;

/// The mode of the units' directory: root's alone.
const UNITS: u32 = 0o700;

/// The mode of a user's directory while it is removed.
const REMOVED: u32 = 0o700;

/// The mode of a generation's directory: searched by every user, so each reaches their own.
const SEARCHED: u32 = 0o755;

/// The prefix of a generation's directory, which tells it apart from the link beside it.
const GENERATION: &str = ".tmp";

/// The secrets a host opens, as the class's secrets module states them (`locket.opened`): each
/// service's by name, each user's by user and name, and each unit, whose credential is placed
/// naming the store hosts ([`stores`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Opened {
    /// The secrets the host's services read, by name.
    #[serde(default)]
    pub services: BTreeMap<String, Secret>,
    /// The sealed secrets each user reads, each rekeyed for the host, by name.
    #[serde(default)]
    pub users: BTreeMap<UserName, BTreeMap<String, RekeyedSecret>>,
    /// The host's units, each of whose credential is placed at `units/<unit>`.
    #[serde(default)]
    pub units: Vec<Name>,
    /// The store hosts' ids the host's system names, its membership's, the first leading the log.
    #[serde(default)]
    pub stores: Vec<Id<Host>>,
}

/// Returns `credential` naming the store hosts `opened` names, then those it named and they do
/// not: the store hosts the host dials for the log, and each unit's credential names.
#[must_use]
pub fn stores(credential: Credential<Host>, opened: &Opened) -> Credential<Host> {
    let mut stores = opened.stores.clone();
    let named = credential.stores().iter();
    stores.extend(
        named
            .filter(|store| !opened.stores.contains(store))
            .copied()
            .collect::<Vec<_>>(),
    );
    credential.with_stores(stores)
}

/// A secret a service reads: sealed and rekeyed for the host, or derived from the host's seed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Secret {
    /// A sealed secret, rekeyed for the host.
    Sealed(RekeyedSecret),
    /// 32 bytes the host derives from its seed ([`Seed::derived_secret`]).
    Derived,
    /// An Ed25519 signing key the host derives from its seed ([`Seed::ed25519_key`]).
    Ed25519,
    /// A P-256 ECDSA signing key the host derives from its seed ([`Seed::p256_key`]).
    P256,
    /// A token signed with the P-256 key the host derives by the secret's name.
    Token(Token),
}

/// A token's claims beside the issuer's, and the group that reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Token {
    /// The subject.
    pub subject: String,
    /// The audience.
    pub audience: String,
    /// The group the token's file is given to.
    pub group: String,
}

/// A secret sealed for one host, with the associated data that opens it: the secret's source,
/// then where the host places it, a service's `<name>` or a user's `<user>/<name>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct RekeyedSecret {
    /// The sealed bytes.
    pub sealed: Sealed,
    /// The source, then the placement.
    pub associated_data: [String; 2],
}

/// Reads the secrets the TOML file at `path` names, as the opener's unit states them.
///
/// # Errors
///
/// The file failing to read or parse.
pub fn read(path: &Path) -> Result<Opened> {
    let text = fs_err::read_to_string(path)?;
    toml::from_str(&text)
        .with_context(|| format!("failed to read the secrets `{}`", path.display()))
}

/// Opens `opened` with `credential` into a new directory below `<link>.d`, as the module's
/// documentation lays them out, points `link` at it, and removes every other generation there.
/// A generation that fails to fill is removed.
///
/// # Errors
///
/// A secret that fails to open or names another placement in its associated data, a name that is
/// no file name, a user missing from the host or this process may not give a file to, and the
/// directories or the link failing to write.
pub fn open(opened: &Opened, credential: &Credential<Host>, link: &Path) -> Result<()> {
    let generations = link.with_extension("d");
    fs_err::create_dir_all(&generations)?;
    let directory = tempfile::Builder::new()
        .prefix(GENERATION)
        .permissions(Permissions::from_mode(SEARCHED))
        .tempdir_in(&generations)?
        .keep();
    if let Err(error) = fill(opened, credential, &directory) {
        remove(&directory)?;
        return Err(error);
    }
    // Beside the link, so the rename stays within the link's filesystem: the generations may be
    // a mount of their own.
    let swapped = link.with_extension("link");
    file::optional(fs_err::remove_file(&swapped))?;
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

/// Writes `plaintext` at `path` with [`MODE`], given to `owner` when named.
fn write(path: &Path, plaintext: &[u8], owner: Option<(u32, u32)>) -> Result<()> {
    let (uid, gid) = owner.unzip();
    written(path, MODE, plaintext, uid, gid)
}

/// Writes `plaintext` at `path` with `mode`, given to the user `uid` and the group `gid` where
/// named.
fn written(
    path: &Path,
    mode: u32,
    plaintext: &[u8],
    uid: Option<u32>,
    gid: Option<u32>,
) -> Result<()> {
    file::write(path, mode, |opened| {
        opened.write_all(plaintext)?;
        fchown(&*opened, uid, gid)
    })
    .with_context(|| format!("failed to write `{}`", path.display()))
}

/// Opens `opened` with `credential` into `directory`: a service's at its name, a user's at
/// `<user>/<name>` in a directory given to the user, and each unit's credential at
/// `units/<unit>`.
fn fill(opened: &Opened, credential: &Credential<Host>, directory: &Path) -> Result<()> {
    let seed = credential.seed();
    for (name, secret) in &opened.services {
        let path = directory.join(file_name(name)?);
        match secret {
            Secret::Sealed(secret) => write(&path, &open_one(secret, seed, name)?, None)?,
            Secret::Derived => write(&path, seed.derived_secret(name).as_bytes(), None)?,
            Secret::Ed25519 => {
                let key = KeypairBytes {
                    secret_key: seed.ed25519_key(name).to_bytes(),
                    public_key: None,
                };
                let pem = key
                    .to_pkcs8_pem(LineEnding::LF)
                    .with_context(|| format!("failed to encode signing key `{name}`"))?;
                write(&path, pem.as_bytes(), None)?;
            }
            Secret::P256 => {
                let key = p256::SecretKey::from(seed.p256_key(name));
                let pem = key
                    .to_pkcs8_pem(LineEnding::LF)
                    .with_context(|| format!("failed to encode signing key `{name}`"))?;
                write(&path, pem.as_bytes(), None)?;
            }
            Secret::Token(token) => {
                let group = uzers::get_group_by_name(&token.group)
                    .with_context(|| format!("group `{}` not found on the host", token.group))?;
                let issued = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .context("the clock is before the Unix epoch")?
                    .as_secs();
                let key = seed.p256_key(name);
                let signed = identity::token::token(&key, &token.subject, &token.audience, issued);
                written(&path, TOKEN, signed.as_bytes(), None, Some(group.gid()))?;
            }
        }
    }
    for (user, secrets) in &opened.users {
        let owner = owner(user)?;
        let own = directory.join(user.as_str());
        fs_err::create_dir(&own)?;
        for (name, secret) in secrets {
            let plaintext = open_one(secret, seed, &format!("{user}/{name}"))?;
            write(&own.join(file_name(name)?), &plaintext, Some(owner))?;
        }
        std::os::unix::fs::chown(&own, Some(owner.0), Some(owner.1))
            .with_context(|| format!("failed to give `{}` to `{user}`", own.display()))?;
        fs_err::set_permissions(&own, Permissions::from_mode(USER))?;
    }
    if !opened.units.is_empty() {
        let units = directory.join("units");
        fs_err::create_dir(&units)?;
        fs_err::set_permissions(&units, Permissions::from_mode(UNITS))?;
        for unit in &opened.units {
            let placed = credential.unit(unit).to_bytes();
            write(&units.join(unit.as_str()), &placed, None)?;
        }
    }
    Ok(())
}

/// Returns `name` as the name of a file in a generation.
///
/// # Errors
///
/// `name` empty, holding a `/`, or starting with a `.`.
fn file_name(name: &str) -> Result<&str> {
    if name.is_empty() || name.contains('/') || name.starts_with('.') {
        bail!("invalid secret name `{name}`");
    }
    Ok(name)
}

/// Opens `secret` with `seed`, once its associated data places it at `placement`.
fn open_one(
    secret: &RekeyedSecret,
    seed: &Seed<Host>,
    placement: &str,
) -> Result<impl Deref<Target = Vec<u8>> + use<>> {
    let [source, placed] = &secret.associated_data;
    if placed != placement {
        bail!("secret `{source}` is sealed for `{placed}`, not `{placement}`");
    }
    let associated = secret.associated_data.each_ref().map(String::as_bytes);
    seed.open(&associated, &secret.sealed)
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
    use std::os::unix::fs::MetadataExt as _;

    use ed25519_dalek::pkcs8::DecodePrivateKey;
    use identity::{Names, Root, Unit};

    use super::*;

    /// The credential of a host `laptop`.
    fn laptop() -> Credential<Host> {
        let names = Names {
            locket: "dev".parse().expect("a name"),
            host: "laptop".parse().expect("a name"),
        };
        Credential::new(&Seed::<Root>::generate(), names, &[], None)
    }

    /// The secret `name`, placed at `placement`, holding `plaintext` sealed under `seed`.
    fn secret(
        seed: &Seed<Host>,
        name: &str,
        placement: &str,
        plaintext: &[u8],
    ) -> (String, RekeyedSecret) {
        let associated_data = [
            format!("modules/mail/stalwart/secrets/{name}.secret"),
            placement.to_owned(),
        ];
        let secret = RekeyedSecret {
            sealed: seed.seal(&associated_data.each_ref().map(String::as_bytes), plaintext),
            associated_data,
        };
        (name.to_owned(), secret)
    }

    /// Returns `(name, secret)` as a service reads it, sealed.
    fn sealed((name, secret): (String, RekeyedSecret)) -> (String, Secret) {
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
    /// signing key `dkim`, this process's user's `git-token`, and the unit `runner`.
    fn opened(seed: &Seed<Host>) -> Opened {
        let user = user();
        Opened {
            services: BTreeMap::from([
                sealed(secret(seed, "relay-key", "relay-key", b"first")),
                ("admin-password".to_owned(), Secret::Derived),
                ("dkim".to_owned(), Secret::Ed25519),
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
            units: vec!["runner".parse().expect("a name")],
            stores: Vec::new(),
        }
    }

    /// Returns the permission bits of `path`.
    fn mode(path: &Path) -> u32 {
        let metadata = fs_err::metadata(path).expect("the file");
        metadata.permissions().mode() & 0o777
    }

    // A token is signed with the host's P-256 key of its name, for its subject and audience, and
    // given to its group, which reads it.
    #[test]
    fn a_token_is_signed_by_the_key_of_its_name_and_read_by_its_group() {
        use std::os::unix::fs::MetadataExt as _;

        let dir = tempfile::tempdir().expect("a directory");
        let link = dir.path().join("secrets");
        let credential = laptop();
        let group =
            uzers::get_group_by_gid(uzers::get_current_gid()).expect("this process's group");
        let token = Token {
            subject: String::from("laptop-backup"),
            audience: String::from("//iam.googleapis.com/projects/1/providers/laptop-backup"),
            group: group.name().to_str().expect("a UTF-8 name").to_owned(),
        };
        let opened = Opened {
            services: BTreeMap::from([(String::from("backup"), Secret::Token(token))]),
            ..Opened::default()
        };
        open(&opened, &credential, &link).expect("the secrets");
        let path = link.join("backup");
        assert_eq!(mode(&path), TOKEN);
        assert_eq!(
            fs_err::metadata(&path).expect("the token").gid(),
            group.gid()
        );
        let signed = fs_err::read_to_string(&path).expect("the token");
        let (message, signature) = signed.rsplit_once('.').expect("a signed token");
        let signature =
            base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, signature)
                .expect("base64url");
        let signature = p256::ecdsa::Signature::from_slice(&signature).expect("a signature");
        let key = credential.seed().p256_key("backup");
        p256::ecdsa::signature::Verifier::verify(
            key.verifying_key(),
            message.as_bytes(),
            &signature,
        )
        .expect("signed by the key of its name");
    }

    // A process opens the secrets as its own user, as a Mac's does: a service's at its name, a
    // derived one as the seed derives it, a user's in the user's own directory, each read by its
    // owner alone, and a unit's credential as the host derives it. Opening again swaps the link
    // to a new generation and removes the one before; a secret no longer named is then gone from
    // the link.
    #[test]
    fn secrets_open_through_the_link_and_the_generation_before_is_removed() {
        let dir = tempfile::tempdir().expect("a directory");
        let link = dir.path().join("secrets");
        let credential = laptop();
        let seed = credential.seed();
        open(&opened(seed), &credential, &link).expect("the secrets");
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
        let decoded: ed25519_dalek::SigningKey =
            DecodePrivateKey::from_pkcs8_pem(&dkim).expect("a PKCS#8 key");
        assert_eq!(decoded.to_bytes(), seed.ed25519_key("dkim").to_bytes());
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
        let runner = link.join("units/runner");
        let placed = Credential::<Unit>::read(&runner).expect("the unit's credential");
        let derived = credential.unit(&"runner".parse().expect("a name"));
        assert_eq!(placed.to_bytes(), derived.to_bytes());
        assert_eq!(mode(&runner), MODE);
        assert_eq!(mode(&link.join("units")), UNITS);
        let first = fs_err::read_link(&link).expect("the link");

        let fewer = Opened {
            services: BTreeMap::from([sealed(secret(seed, "relay-key", "relay-key", b"first"))]),
            ..Opened::default()
        };
        open(&fewer, &credential, &link).expect("the secrets again");
        let second = fs_err::read_link(&link).expect("the link");
        assert_ne!(first, second);
        assert!(!first.exists(), "the generation before is removed");
        assert_eq!(fs_err::read(&key).expect("a secret"), b"first");
        assert!(!token.exists());
        assert!(!password.exists());
        assert!(!runner.exists());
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
        let credential = laptop();
        let seed = credential.seed();
        let moved = Opened {
            services: BTreeMap::from([sealed(secret(seed, "relay-key", "api-token", b"key"))]),
            ..Opened::default()
        };
        open(&moved, &credential, &link).expect_err("a secret placed elsewhere");
        let left = fs_err::read_dir(&generations).expect("the generations");
        assert_eq!(left.count(), 0);

        fs_err::os::unix::fs::symlink(dir.path().join("gone"), link.with_extension("link"))
            .expect("a dangling link");
        open(&opened(seed), &credential, &link).expect("the secrets");
        assert_eq!(
            fs_err::read(link.join("relay-key")).expect("a secret"),
            b"first"
        );
    }

    // The opener's file is `locket.opened` as TOML, its kinds as the module spells them; any
    // other key is refused.
    #[test]
    fn opened_reads_the_modules_spelling() {
        let text = r#"
            units = ["builder"]
            [services]
            admin-password = "derived"
            dkim = "ed25519"
            [services.relay-key.sealed]
            sealed = "AC+qmxZuL7jEiiWx1L5vUbfvt5CeMWSH49BXkh2/d1t7bxiaRF0Av/GCR9iNccS06Q=="
            associated-data = ["modules/mail/relay/secrets/relay-key.secret", "relay-key"]
        "#;
        let opened: Opened = toml::from_str(text).expect("the opener's file");
        assert_eq!(opened.units, ["builder".parse::<Name>().expect("a name")]);
        assert_eq!(opened.services["dkim"], Secret::Ed25519);
        assert!(matches!(opened.services["relay-key"], Secret::Sealed(_)));
        assert!(toml::from_str::<Opened>("group = \"locket\"\n").is_err());
    }
}
