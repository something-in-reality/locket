//! [`Secret`], a secret sealed under the key at its source; [`Readable`], the secrets a host may
//! read; and [`RekeyedSecret`], one of them sealed for the host.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

use identity::{Format as _, Host, Name, Root, Sealed, Seed, UserName};
use nix::FileSystemObject;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::accounts::ACCOUNTS;

use crate::error::{Error, Result};
use crate::tree::{self, Import, ModuleName};

/// The directory of a part's or a user's own secrets, `secrets/<name>.secret`, beside its
/// `home/`.
pub const SECRETS: &str = "secrets";

/// The suffix that marks a sealed file.
pub(crate) const SUFFIX: &str = ".secret";

/// The grammar of a secret's source, as an error names it.
pub(crate) const GRAMMAR: &str = "a module's own secret, held by one of its parts, \
     `modules/<module>/<part>/secrets/<name>.secret`, a user's, \
     `users/<user>/secrets/<name>.secret`, or a sealed file of `accounts/`, \
     `accounts/<path>/<name>.secret`";

/// Returns a sealed file's stem: `name` less `.secret`, if `name` ends in `.secret` after at
/// least one character.
pub(crate) fn sealed_stem(name: &str) -> Option<&str> {
    name.strip_suffix(SUFFIX).filter(|stem| !stem.is_empty())
}

/// A secret: the declaration-relative path of a sealed file, a module's own, which one of its
/// parts holds, `modules/<module>/<part>/secrets/<name>.secret`, a user's,
/// `users/<user>/secrets/<name>.secret`, or one of `accounts/`, `accounts/<path>/<name>.secret`.
///
/// The file holds the secret sealed under the root seed with the path as associated data. A host
/// opens a module's or a user's once its configuration names it ([`Readable`]); a file of
/// `accounts/` is opened for the operator alone ([`Accounts::open`](crate::Accounts::open)).
///
/// # Examples
///
/// ```
/// use identity::{Root, Seed};
/// use declaration::Secret;
///
/// let workdir = tempfile::tempdir()?;
/// let secret: Secret = "users/dyl/secrets/netrc.secret".parse()?;
/// secret.write(&Seed::<Root>::generate(), workdir.path(), b"machine example.com")?;
/// assert!(workdir.path().join("users/dyl/secrets/netrc.secret").is_file());
/// assert!("users/dyl/home/.netrc.secret".parse::<Secret>().is_err());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Secret(String);

impl Secret {
    /// Seals `plaintext` under `root` into the secret's file below `workdir`, the declaration.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file or its directories cannot be written.
    pub fn write(
        &self,
        root: &Seed<Root>,
        workdir: impl AsRef<Path>,
        plaintext: &[u8],
    ) -> Result<()> {
        let sealed = root.seal(&[self.0.as_bytes()], plaintext);
        let path = workdir.as_ref().join(&self.0);
        identity::file::write(path, 0o644, |file| file.write_all(&sealed.encode()))?;
        Ok(())
    }

    /// Returns the folder that owns the secret, `modules/<module>` or `users/<user>`, and the
    /// name a host reads it by; `None` for a file of `accounts/`, which no host reads.
    fn owned(&self) -> Option<(PathBuf, SecretName)> {
        let names = names(Path::new(&self.0))?;
        let (root, folder, file) = own(&names)?;
        let name = sealed_stem(file)?.parse().ok()?;
        Some((Path::new(<&str>::from(root)).join(folder), name))
    }

    /// Returns the name a host reads the secret by; `None` for a file of `accounts/`.
    #[must_use]
    pub fn name(&self) -> Option<SecretName> {
        self.owned().map(|(_, name)| name)
    }

    /// Opens the secret's file within `infrastructure`, the declaration's tree, under `root`, as
    /// [`Secret::read`] does.
    pub(crate) fn open(
        &self,
        root: &Seed<Root>,
        infrastructure: &FileSystemObject,
    ) -> Result<Zeroizing<Vec<u8>>> {
        let path = Path::new(&self.0);
        let Some(FileSystemObject::Regular { contents, .. }) = tree::within(infrastructure, path)
        else {
            return Err(Error::NoSecret {
                secret: self.0.clone(),
            });
        };
        self.unseal(root, contents)
    }

    /// Opens the secret's file below `workdir`, the declaration's directory on disk, under
    /// `root`, as [`unseal`] does.
    ///
    /// # Errors
    ///
    /// Each error of [`unseal`].
    pub fn read(&self, root: &Seed<Root>, workdir: impl AsRef<Path>) -> Result<Zeroizing<Vec<u8>>> {
        unseal(root, workdir, Path::new(&self.0))
    }

    /// Opens `contents`, the secret's sealed file, under `root`, as [`open`] does.
    pub(crate) fn unseal(&self, root: &Seed<Root>, contents: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        open(root, &self.0, contents)
    }
}

/// Opens the sealed file at `source` below `workdir`, the locket's directory, under `root`:
/// `source` is any path inside the locket, and its `/`-joined names are the associated data the
/// file was sealed with. A [`Secret`]'s file is one; a file sealed at a path that is no longer a
/// secret's opens too, so it can be sealed again at one.
///
/// # Errors
///
/// [`Error::Value`] if `source` leaves the locket's directory, [`Error::Io`] if the file cannot
/// be read, [`Error::Sealed`] if it holds no sealed value, and [`Error::Unopened`] if `root`
/// does not open it.
pub fn unseal(
    root: &Seed<Root>,
    workdir: impl AsRef<Path>,
    source: &Path,
) -> Result<Zeroizing<Vec<u8>>> {
    let names = names(source).ok_or_else(|| {
        Error::value(
            "a path inside the locket's directory",
            source.display().to_string(),
        )
    })?;
    let source = names.join("/");
    let contents = fs_err::read(workdir.as_ref().join(&source))?;
    open(root, &source, &contents)
}

/// Returns the root, the folder and the file's name of `names`, the components of a module's
/// or a user's own secret: `modules/<module>/<part>/secrets/<file>`, whose part is neither
/// `home` nor `secrets`, or `users/<user>/secrets/<file>`.
fn own<'a>(names: &[&'a str]) -> Option<(tree::Root, &'a str, &'a str)> {
    match *names {
        [root, module, part, SECRETS, file]
            if root.parse().ok() == Some(tree::Root::Modules)
                && ![tree::HOME, SECRETS].contains(&part) =>
        {
            Some((tree::Root::Modules, module, file))
        }
        [root, user, SECRETS, file] if root.parse().ok() == Some(tree::Root::Users) => {
            Some((tree::Root::Users, user, file))
        }
        _ => None,
    }
}

/// Returns the names of `path`'s components, or `None` if one is not a plain UTF-8 name: a
/// root, a prefix, `.` or `..`.
fn names(path: &Path) -> Option<Vec<&str>> {
    path.components()
        .map(|component| match component {
            Component::Normal(name) => name.to_str(),
            Component::Prefix(_)
            | Component::RootDir
            | Component::CurDir
            | Component::ParentDir => None,
        })
        .collect()
}

/// Opens `contents`, the file sealed at `source`, under `root`.
///
/// A file `root` does not open was sealed under another key; the error names `root`'s file.
fn open(root: &Seed<Root>, source: &str, contents: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let sealed = Sealed::decode(contents).map_err(|source_error| Error::Sealed {
        path: Path::new(source).to_owned(),
        source: source_error,
    })?;
    root.open(&[source.as_bytes()], &sealed)
        .map_err(|_| Error::Unopened {
            secret: source.to_owned(),
            key: root.path().map(Path::to_owned),
        })
}

/// Returns the secrets of the locket in `directory` that hosts may read: each sealed file that is
/// a module's or a user's own [`Secret`], one of each name per module across its parts.
///
/// # Errors
///
/// [`Error::NotSecret`] if a sealed file is no secret's, and [`Error::SecretTwice`] if two parts
/// of one module hold own secrets of one name.
pub(crate) fn secrets(directory: &FileSystemObject) -> Result<Vec<Secret>> {
    let mut secrets = Vec::new();
    let mut pending = vec![(PathBuf::new(), directory)];
    while let Some((path, object)) = pending.pop() {
        let FileSystemObject::Directory(entries) = object else {
            if !path.to_string_lossy().ends_with(SUFFIX) {
                continue;
            }
            let secret = Secret::try_from(path.as_path())
                .map_err(|_| Error::NotSecret { path: path.clone() })?;
            if secret.owned().is_some() {
                secrets.push(secret);
            }
            continue;
        };
        pending.extend(entries.iter().map(|(name, entry)| (path.join(name), entry)));
    }
    secrets.sort_by(|a, b| a.0.cmp(&b.0));
    let mut owned = BTreeMap::new();
    for secret in &secrets {
        let (folder, name) = secret
            .owned()
            .expect("a collected secret is a folder's own");
        if let Some(other) = owned.insert((folder.clone(), name.clone()), secret) {
            return Err(Error::SecretTwice {
                name: name.to_string(),
                folder: folder.clone(),
                first: other.to_string(),
                second: secret.to_string(),
            });
        }
    }
    Ok(secrets)
}

/// The secrets a host may read, by name: for its services, the own secrets of each module it
/// lists; for each user it lists, the user's own and the modules', the user's own first.
///
/// The host's configuration names which of them it reads; `lib.compose` keeps those alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Readable<T> {
    /// The secrets a service may read, by name.
    pub services: BTreeMap<SecretName, T>,
    /// The secrets each user may read, by user and name.
    pub users: BTreeMap<UserName, BTreeMap<SecretName, T>>,
}

impl<T> Default for Readable<T> {
    /// Returns no secret.
    fn default() -> Self {
        Readable {
            services: BTreeMap::new(),
            users: BTreeMap::new(),
        }
    }
}

impl<T> Readable<T> {
    /// Applies `f` to each secret and where the host places it below its secrets: a service's
    /// `<name>`, a user's `<user>/<name>`.
    ///
    /// # Errors
    ///
    /// The first error of `f`.
    pub(crate) fn try_map<U>(
        self,
        mut f: impl FnMut(T, String) -> Result<U>,
    ) -> Result<Readable<U>> {
        let services = self
            .services
            .into_iter()
            .map(|(name, secret)| Ok((name.clone(), f(secret, name.to_string())?)))
            .collect::<Result<_>>()?;
        let users = self
            .users
            .into_iter()
            .map(|(user, secrets)| {
                let secrets = secrets
                    .into_iter()
                    .map(|(name, secret)| Ok((name.clone(), f(secret, format!("{user}/{name}"))?)))
                    .collect::<Result<_>>()?;
                Ok((user, secrets))
            })
            .collect::<Result<_>>()?;
        Ok(Readable { services, users })
    }
}

/// Returns what `host`, which lists `imports`, may read of the locket's `secrets`.
///
/// # Errors
///
/// [`Error::HostSecretTwice`] if two modules the host lists hold own secrets of one name.
pub(crate) fn readable<'a>(
    host: &Name,
    secrets: &'a [Secret],
    imports: impl IntoIterator<Item = Import<'a>>,
) -> Result<Readable<&'a Secret>> {
    let own = |import: &Import<'_>| {
        let folder = import.path();
        secrets.iter().filter_map(move |secret| {
            let (owner, name) = secret.owned()?;
            (owner == folder).then_some((name, secret))
        })
    };
    let mut readable = Readable::default();
    for import in imports {
        match import {
            Import::Module(_) => {
                for (name, secret) in own(&import) {
                    if let Some(other) = readable.services.insert(name.clone(), secret) {
                        return Err(Error::HostSecretTwice {
                            name: name.to_string(),
                            host: host.clone(),
                            first: other.to_string(),
                            second: secret.to_string(),
                        });
                    }
                }
            }
            Import::User(user) => {
                readable.users.insert(user.clone(), own(&import).collect());
            }
        }
    }
    for secrets in readable.users.values_mut() {
        for (name, secret) in &readable.services {
            secrets.entry(name.clone()).or_insert(*secret);
        }
    }
    Ok(readable)
}

impl TryFrom<&Path> for Secret {
    type Error = Error;

    /// Parses a secret's source.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] if the path is not a secret's source.
    fn try_from(source: &Path) -> Result<Self> {
        let refused = || Error::value(GRAMMAR, source.display().to_string());
        let names = names(source).ok_or_else(refused)?;
        let valid = match names.as_slice() {
            [ACCOUNTS, folders @ .., file] => {
                !folders.is_empty()
                    && folders.iter().all(|folder| folder.parse::<Name>().is_ok())
                    && sealed_stem(file).is_some_and(|stem| stem.parse::<SecretName>().is_ok())
            }
            names => own(names).is_some_and(|(root, folder, file)| {
                let owner = match root {
                    tree::Root::Modules => ModuleName::try_from(folder.to_owned()).is_ok(),
                    tree::Root::Users => folder.parse::<UserName>().is_ok(),
                };
                owner && sealed_stem(file).is_some_and(|stem| stem.parse::<SecretName>().is_ok())
            }),
        };
        if valid {
            Ok(Secret(names.join("/")))
        } else {
            Err(refused())
        }
    }
}

impl FromStr for Secret {
    type Err = Error;

    /// Parses a secret's source, as [`Secret::try_from`] does.
    fn from_str(source: &str) -> Result<Self> {
        Secret::try_from(Path::new(source))
    }
}

impl fmt::Display for Secret {
    /// Writes the source path.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// A secret's name: the stem of its file `secrets/<name>.secret` of a part or a user, or the name
/// a host derives a secret by; lowercase letters, digits, dots, dashes and underscores, beginning
/// with a letter or a digit.
///
/// # Examples
///
/// ```
/// use declaration::SecretName;
///
/// let name: SecretName = "relay-key".parse()?;
/// assert_eq!(name.as_str(), "relay-key");
/// assert!("../relay-key".parse::<SecretName>().is_err());
/// assert!(".relay-key".parse::<SecretName>().is_err());
/// # Ok::<(), declaration::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SecretName(String);

impl SecretName {
    /// Returns the name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SecretName {
    type Error = Error;

    /// Parses a secret's name.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] if the text is not such a name.
    fn try_from(text: String) -> Result<Self> {
        let first = text
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        let rest = text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b));
        if first && rest {
            Ok(SecretName(text))
        } else {
            Err(Error::value(
                "a secret's name: lowercase letters, digits, dots, dashes and underscores, from \
                 a letter or a digit",
                text,
            ))
        }
    }
}

impl FromStr for SecretName {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        SecretName::try_from(text.to_owned())
    }
}

impl From<SecretName> for String {
    fn from(name: SecretName) -> Self {
        name.0
    }
}

impl fmt::Display for SecretName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// A secret rekeyed for one host: sealed under the host's seed, with the associated data that
/// opens it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct RekeyedSecret {
    /// The sealed bytes.
    pub sealed: Sealed,
    /// The associated data: the source, then where the host places it below its secrets: a
    /// service's `<name>`, a user's `<user>/<name>`.
    pub associated_data: [String; 2],
}

impl RekeyedSecret {
    /// Opens the secret with `seed`, the seed of the host it was sealed for.
    ///
    /// # Errors
    ///
    /// [`identity::Error`] if the secret fails authentication under `seed`.
    pub fn open(&self, seed: &Seed<Host>) -> identity::Result<Zeroizing<Vec<u8>>> {
        seed.open(
            &self.associated_data.each_ref().map(String::as_bytes),
            &self.sealed,
        )
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;
    use crate::error::render;

    // A secret sealed under another key is refused naming the key it was opened under, and the
    // refusal asks for the key it was sealed under, never for sealing it again.
    #[test]
    fn a_secret_of_another_key_names_the_key_it_fails_under() {
        let directory = tempfile::tempdir().expect("a directory");
        let seed = directory.path().join("seed");
        fs_err::write(&seed, "07".repeat(32)).expect("the seed");
        let root = Seed::<Root>::read(&seed).expect("the root seed");
        let secret: Secret = "accounts/cloudflare/token.secret"
            .parse()
            .expect("a secret");
        let infrastructure = directory.path().join("infrastructure");
        secret
            .write(&Seed::<Root>::generate(), &infrastructure, b"token")
            .expect("sealed under another seed");
        let tree = tree::directory(&infrastructure).expect("the tree");
        let refusal = secret.open(&root, &tree).expect_err("another seed");
        assert!(
            matches!(&refusal, Error::Unopened { key: Some(key), .. } if *key == seed),
            "{refusal:?}"
        );
        let refusal = render(&refusal).replace(&seed.display().to_string(), "<seed>");
        expect![[r#"
            failed to open secret `accounts/cloudflare/token.secret` with the key at `<seed>`
              help: set `LOCKET_KEY` to the key it was sealed under"#]]
        .assert_eq(&refusal);
    }

    // A secret is a module's part's or a user's own sealed file in its `secrets/`, which a host
    // reads by its name, or a sealed file of `accounts/`, which no host reads; any other path, a
    // module's own `secrets/` beside its parts among them, is refused.
    #[test]
    fn source_is_a_folders_own_secret_or_an_accounts_file() {
        for (source, name) in [
            (
                "modules/mail/stalwart/secrets/relay-key.secret",
                Some("relay-key"),
            ),
            ("users/dyl/secrets/git-token.secret", Some("git-token")),
            ("users/_build/secrets/key.secret", Some("key")),
            (
                "modules/mail/stalwart/secrets/mail.password_2.secret",
                Some("mail.password_2"),
            ),
            ("accounts/cloudflare/token.secret", None),
            ("accounts/cloudflare/012/key.secret", None),
        ] {
            let secret: Secret = source.parse().expect(source);
            assert_eq!(secret.to_string(), source);
            let read = secret.name();
            assert_eq!(read.as_ref().map(SecretName::as_str), name, "{source}");
        }
        for source in [
            "secrets/relay-key.secret",
            "users/dyl/home/.netrc.secret",
            "modules/default/home/.config/token.secret",
            "modules/default/ssh/home/.config/token.secret",
            "modules/mail/secrets/relay-key.secret",
            "modules/mail/home/secrets/relay-key.secret",
            "modules/mail/secrets/secrets/relay-key.secret",
            "modules/mail/stalwart/keys/secrets/relay-key.secret",
            "modules/mail/stalwart/secrets/keys/relay-key.secret",
            "modules/mail/stalwart/secrets/relay-key",
            "modules/mail/stalwart/secrets/.secret",
            "modules/mail/stalwart/secrets/Relay.secret",
            "modules/a_b/stalwart/secrets/relay-key.secret",
            "users/dyl/git/secrets/git-token.secret",
            "users/Dyl/secrets/git-token.secret",
            "chain/dev/secrets/relay-key.secret",
            "/users/dyl/secrets/git-token.secret",
            "./users/dyl/secrets/git-token.secret",
            "users/dyl/../dyl/secrets/git-token.secret",
            "accounts/cloudflare/token.toml",
            "accounts/Cloudflare/token.secret",
            "accounts/token.secret",
            "providers/cloudflare/token.secret",
            "services/google/token.secret",
        ] {
            let refusal = source.parse::<Secret>().expect_err(source);
            assert!(
                matches!(refusal, Error::Value { .. }),
                "{source}: {refusal}"
            );
        }
    }

    // What a host may read of the locket's secrets: a service each own secret of the modules
    // the host lists, held by any of their parts; each user it lists its own, and each of those
    // modules', its own first. A module or a user the host does not list gives it nothing; two
    // listed modules with own secrets of one name are refused, naming both.
    #[test]
    fn a_host_reads_its_modules_and_its_users_own_secrets() {
        let secrets: Vec<Secret> = [
            "modules/mail/stalwart/secrets/relay-key.secret",
            "modules/mail/smtp/secrets/password.secret",
            "modules/web/server/secrets/api-key.secret",
            "modules/other/relay/secrets/unlisted.secret",
            "users/dyl/secrets/git-token.secret",
            "users/dyl/secrets/password.secret",
            "users/sam/secrets/git-token.secret",
            "users/ann/secrets/unlisted.secret",
        ]
        .map(|source| source.parse().expect(source))
        .into();
        let module = |name: &str| ModuleName::try_from(name.to_owned()).expect("a module");
        let user = |name: &str| name.parse::<UserName>().expect("a user");
        let (mail, web, dyl, sam) = (module("mail"), module("web"), user("dyl"), user("sam"));
        let host: Name = "mail".parse().expect("a name");
        let imports = [
            Import::Module(&mail),
            Import::Module(&web),
            Import::User(&dyl),
            Import::User(&sam),
        ];
        let readable = readable(&host, &secrets, imports).expect("the secrets");
        let sources = |secrets: &BTreeMap<SecretName, &Secret>| {
            secrets
                .iter()
                .map(|(name, secret)| (name.to_string(), secret.to_string()))
                .collect::<Vec<_>>()
        };
        let pairs = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(name, source)| ((*name).to_owned(), (*source).to_owned()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            sources(&readable.services),
            pairs(&[
                ("api-key", "modules/web/server/secrets/api-key.secret"),
                ("password", "modules/mail/smtp/secrets/password.secret"),
                (
                    "relay-key",
                    "modules/mail/stalwart/secrets/relay-key.secret"
                ),
            ])
        );
        assert_eq!(
            sources(&readable.users[&dyl]),
            pairs(&[
                ("api-key", "modules/web/server/secrets/api-key.secret"),
                ("git-token", "users/dyl/secrets/git-token.secret"),
                ("password", "users/dyl/secrets/password.secret"),
                (
                    "relay-key",
                    "modules/mail/stalwart/secrets/relay-key.secret"
                ),
            ])
        );
        assert_eq!(
            sources(&readable.users[&sam]),
            pairs(&[
                ("api-key", "modules/web/server/secrets/api-key.secret"),
                ("git-token", "users/sam/secrets/git-token.secret"),
                ("password", "modules/mail/smtp/secrets/password.secret"),
                (
                    "relay-key",
                    "modules/mail/stalwart/secrets/relay-key.secret"
                ),
            ])
        );
        assert_eq!(readable.users.len(), 2);

        let other = module("other");
        let mut twice = secrets.clone();
        twice.push(
            "modules/other/relay/secrets/relay-key.secret"
                .parse()
                .expect("a secret"),
        );
        let imports = [Import::Module(&mail), Import::Module(&other)];
        let refusal = super::readable(&host, &twice, imports).expect_err("one name twice");
        assert!(
            matches!(&refusal, Error::HostSecretTwice { name, .. } if name == "relay-key"),
            "{refusal:?}"
        );
        expect!["duplicate secret `relay-key` on host `mail`: `modules/mail/stalwart/secrets/relay-key.secret` and `modules/other/relay/secrets/relay-key.secret`"].assert_eq(&render(&refusal));
    }

    // The secrets hosts may read are the tree's sealed files that are a folder's own; a
    // provider's token is none of them, a file not sealed is passed over, a sealed file that is
    // no secret is refused, and so are two parts of one module holding a secret of one name,
    // named both.
    #[test]
    fn secrets_are_the_trees_sealed_files_a_folder_owns() {
        let regular = || FileSystemObject::Regular {
            executable: false,
            contents: Vec::new(),
        };
        let directory = |entries: Vec<(&str, FileSystemObject)>| {
            FileSystemObject::Directory(
                entries
                    .into_iter()
                    .map(|(name, entry)| (name.into(), entry))
                    .collect(),
            )
        };
        let tree = |stray: Option<&'static str>| {
            let mut own = vec![("git-token.secret", regular()), ("notes.md", regular())];
            own.extend(stray.map(|stray| (stray, regular())));
            let dyl = directory(vec![("secrets", directory(own))]);
            let token = directory(vec![("token.secret", regular())]);
            directory(vec![
                ("users", directory(vec![("dyl", dyl)])),
                ("accounts", directory(vec![("cloudflare", token)])),
            ])
        };
        let found: Vec<_> = secrets(&tree(None))
            .expect("the secrets")
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(found, ["users/dyl/secrets/git-token.secret"]);
        let refusal = secrets(&tree(Some("Git.secret"))).expect_err("a stray sealed file");
        assert!(matches!(refusal, Error::NotSecret { .. }), "{refusal:?}");
        let mut rendered = format!("{}\n", render(&refusal));
        let part = || {
            let secrets = directory(vec![("relay-key.secret", regular())]);
            directory(vec![("default.nix", regular()), ("secrets", secrets)])
        };
        let mail = directory(vec![("smtp", part()), ("stalwart", part())]);
        let clash = directory(vec![("modules", directory(vec![("mail", mail)]))]);
        let refusal = secrets(&clash).expect_err("one name in two parts of one module");
        assert!(matches!(refusal, Error::SecretTwice { .. }), "{refusal:?}");
        rendered.push_str(&render(&refusal));
        expect![[r#"
            unsupported sealed file `users/dyl/secrets/Git.secret`
              help: a secret is a module's own secret, held by one of its parts, `modules/<module>/<part>/secrets/<name>.secret`, a user's, `users/<user>/secrets/<name>.secret`, or a sealed file of `accounts/`, `accounts/<path>/<name>.secret`
            duplicate secret `relay-key` of `modules/mail`: `modules/mail/smtp/secrets/relay-key.secret` and `modules/mail/stalwart/secrets/relay-key.secret`"#]].assert_eq(&rendered);
    }
}
