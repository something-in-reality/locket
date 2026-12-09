//! The values of `locket:deploy/deploy`, as the command sends and reads them.
//!
//! `evaluate` returns what nix states of the locket's files: each host's system, as a
//! [`Derivation`], what its modules require of the accounts and each [`Secret`] it reads; each
//! WebAssembly component's derivation, its [`World`] and its `component.toml`; and each [`Note`]
//! of the evaluation. A component of the release has no derivation: it is never built by a
//! deploy. `build` copies each derivation's closure to the cache and publishes it. Each type here
//! is laid out as its WIT type is, so its postcard is the value the kernel carries; a
//! `list<tuple<string, T>>` is a map.
//!
//! A secret a host reads is stated by the module that reads it, for a service or for a user, and
//! held by a file of the locket's directory ([`SecretFile`]), sealed under the locket's key with
//! its path as associated data.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Component as PathComponent, Path};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::declaration::World;
use crate::nix::Derivation;
use crate::provider::{Bucket, Ports, Record};
use crate::{Error, Name, Result};

/// What nix states of the locket's files: `evaluated`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evaluated {
    /// Each host with modules, by name.
    pub hosts: BTreeMap<Name, Host>,
    /// Each WebAssembly component `locket.toml` places, by name.
    pub components: BTreeMap<Name, Component>,
    /// What a person reads of the files, which changes nothing.
    pub notes: Vec<Note>,
}

/// A host locket switches, as its modules evaluate: `host`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    /// The derivation of its system.
    pub system: Derivation,
    /// What its modules require.
    pub requirements: Requirements,
}

/// What a host's modules require beside its machine: of the accounts, and of the locket's
/// secrets: `requirements`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Requirements {
    /// The DNS names that resolve to the host's addresses.
    pub names: Vec<String>,
    /// The DNS records it needs beside those.
    pub records: Vec<Record>,
    /// The buckets it writes, by the component that provides each.
    pub buckets: BTreeMap<String, Vec<Bucket>>,
    /// The ports its firewall admits from anywhere.
    pub ports: Ports,
    /// The secrets its services and its users read.
    pub secrets: Vec<Secret>,
}

/// A secret a host reads: `secret`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Secret {
    /// Its name.
    pub name: SecretName,
    /// The user who reads it; `None` for one the host's services read.
    pub user: Option<UserName>,
    /// The file of the locket's directory that holds it.
    pub file: SecretFile,
}

impl Secret {
    /// Returns where its host places it: a service's at its name, a user's at `<user>/<name>`.
    ///
    /// # Examples
    ///
    /// ```
    /// use schema::deploy::Secret;
    ///
    /// let resend = Secret {
    ///     name: "resend-key".parse()?,
    ///     user: None,
    ///     file: "modules/mail-server/stalwart/secrets/resend-key.secret".parse()?,
    /// };
    /// assert_eq!(resend.place(), "resend-key");
    /// let token = Secret {
    ///     name: "git-token".parse()?,
    ///     user: Some("dyl".parse()?),
    ///     file: "users/dyl/secrets/git-token.secret".parse()?,
    /// };
    /// assert_eq!(token.place(), "dyl/git-token");
    /// # Ok::<(), schema::Error>(())
    /// ```
    #[must_use]
    pub fn place(&self) -> String {
        match &self.user {
            Some(user) => format!("{user}/{}", self.name),
            None => self.name.to_string(),
        }
    }
}

/// What a person reads of an evaluation of the files, which changes nothing: `note`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Note {
    /// A user of a host reads a secret `locket.secrets` names, and no file the host reads holds
    /// it.
    Unsealed {
        /// The host.
        host: Name,
        /// The user.
        user: UserName,
        /// The secret.
        secret: SecretName,
    },
    /// No host reads the secret this file holds.
    Unread(SecretFile),
}

impl fmt::Display for Note {
    /// Writes the note as a person reads it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Note::Unsealed { host, user, secret } => {
                let file = SecretFile::User {
                    user: user.clone(),
                    name: secret.clone(),
                };
                write!(
                    f,
                    "user `{user}` of `{host}` has no secret `{secret}`, which `locket.secrets` \
                     names: seal `{file}`"
                )
            }
            Note::Unread(file) => write!(f, "no host reads the secret `{file}`"),
        }
    }
}

/// A WebAssembly component, as the flake that provides it states it: `component`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Component {
    /// The derivation whose output holds its `component.wasm`; `None` for a component of the
    /// release, which the `locket` command is installed with.
    pub derivation: Option<Derivation>,
    /// Its world, as its `world.wit` and `deps/` resolve.
    pub world: World,
    /// The text of its `component.toml`, which `manifest::Requirements` parses.
    pub requirements: String,
}

/// A secret's name: lowercase letters, digits, dots, dashes and underscores, beginning with a
/// letter or a digit. It is its file's stem and the name its host places it by.
///
/// # Examples
///
/// ```
/// use schema::deploy::SecretName;
///
/// let name: SecretName = "resend-key".parse()?;
/// assert_eq!(name.as_str(), "resend-key");
/// assert!("../resend-key".parse::<SecretName>().is_err());
/// assert!(".resend-key".parse::<SecretName>().is_err());
/// # Ok::<(), schema::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct SecretName(String);

impl SecretName {
    /// Returns the name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for SecretName {
    type Err = Error;

    /// Parses a secret's name.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the text is not a secret's name.
    fn from_str(text: &str) -> Result<SecretName> {
        let first = text
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        let rest = text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b));
        if first && rest {
            Ok(SecretName(text.to_owned()))
        } else {
            Err(Error::Reject(format!(
                "invalid secret name `{text}`: expected lowercase letters, digits, dots, dashes \
                 and underscores, from a letter or a digit"
            )))
        }
    }
}

impl fmt::Display for SecretName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// A user of a host: lowercase letters, digits, underscores and dashes, beginning with a letter or
/// an underscore, at most 32 characters, as `useradd` takes one.
///
/// # Examples
///
/// ```
/// use schema::deploy::UserName;
///
/// assert_eq!("dyl".parse::<UserName>()?.as_str(), "dyl");
/// assert!("_build".parse::<UserName>().is_ok());
/// assert!("Dyl".parse::<UserName>().is_err());
/// # Ok::<(), schema::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct UserName(String);

impl UserName {
    /// Returns the name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for UserName {
    type Err = Error;

    /// Parses a user's name.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the text is not a user's name.
    fn from_str(text: &str) -> Result<UserName> {
        let first = text
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b == b'_');
        let rest = text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b));
        if first && rest && text.len() <= 32 {
            Ok(UserName(text.to_owned()))
        } else {
            Err(Error::Reject(format!(
                "invalid user name `{text}`: expected lowercase letters, digits, underscores and \
                 dashes, from a letter or an underscore, at most 32 characters"
            )))
        }
    }
}

impl fmt::Display for UserName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// The file of a locket's directory that holds a secret, sealed under the locket's key with the
/// file's path in the directory as associated data.
///
/// # Examples
///
/// ```
/// use schema::deploy::SecretFile;
///
/// let file: SecretFile = "modules/mail-server/stalwart/secrets/resend-key.secret".parse()?;
/// assert_eq!(file.name().as_str(), "resend-key");
/// assert_eq!(file.to_string(), "modules/mail-server/stalwart/secrets/resend-key.secret");
/// assert!("users/dyl/home/.netrc.secret".parse::<SecretFile>().is_err());
/// # Ok::<(), schema::Error>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub enum SecretFile {
    /// `modules/<module>/<part>/secrets/<name>.secret`: a module's, held by one of its parts,
    /// which a host that takes the module reads.
    Module {
        /// The module.
        module: Name,
        /// The part that holds it.
        part: Name,
        /// The secret.
        name: SecretName,
    },
    /// `users/<user>/secrets/<name>.secret`: a user's, which a host of the user reads.
    User {
        /// The user.
        user: UserName,
        /// The secret.
        name: SecretName,
    },
    /// `secrets/<component>/<name>.secret`: a component's, sealed to each host of the component.
    Component {
        /// The component.
        component: Name,
        /// The secret.
        name: SecretName,
    },
}

impl SecretFile {
    /// The suffix of a sealed file.
    pub const SUFFIX: &'static str = ".secret";

    /// The directory of the secrets of a part, of a user and of the locket's components.
    pub const SECRETS: &'static str = "secrets";

    /// Returns the secret's name.
    #[must_use]
    pub fn name(&self) -> &SecretName {
        match self {
            SecretFile::Module { name, .. }
            | SecretFile::User { name, .. }
            | SecretFile::Component { name, .. } => name,
        }
    }
}

impl TryFrom<&Path> for SecretFile {
    type Error = Error;

    /// Parses the path of a secret's file in the locket's directory.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the path is none of a part's, a user's or a component's
    /// sealed file.
    fn try_from(path: &Path) -> Result<SecretFile> {
        let refused = || {
            Error::Reject(format!(
                "invalid secret `{}`: expected `modules/<module>/<part>/secrets/<name>.secret`, \
                 `users/<user>/secrets/<name>.secret` or `secrets/<component>/<name>.secret`",
                path.display()
            ))
        };
        let names: Vec<&str> = path
            .components()
            .map(|component| match component {
                PathComponent::Normal(name) => name.to_str(),
                _ => None,
            })
            .collect::<Option<_>>()
            .ok_or_else(refused)?;
        let named = |file: &str| -> Option<SecretName> {
            file.strip_suffix(SecretFile::SUFFIX)?.parse().ok()
        };
        let parsed = match names[..] {
            ["modules", module, part, SecretFile::SECRETS, file] => Some(SecretFile::Module {
                module: module.parse().map_err(|_| refused())?,
                part: part.parse().map_err(|_| refused())?,
                name: named(file).ok_or_else(refused)?,
            }),
            ["users", user, SecretFile::SECRETS, file] => Some(SecretFile::User {
                user: user.parse().map_err(|_| refused())?,
                name: named(file).ok_or_else(refused)?,
            }),
            [SecretFile::SECRETS, component, file] => Some(SecretFile::Component {
                component: component.parse().map_err(|_| refused())?,
                name: named(file).ok_or_else(refused)?,
            }),
            _ => None,
        };
        parsed.ok_or_else(refused)
    }
}

impl FromStr for SecretFile {
    type Err = Error;

    /// Parses the path of a secret's file, as [`SecretFile::try_from`] does.
    fn from_str(text: &str) -> Result<SecretFile> {
        SecretFile::try_from(Path::new(text))
    }
}

impl fmt::Display for SecretFile {
    /// Writes the file's path in the locket's directory, `/`-separated.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (secrets, suffix) = (SecretFile::SECRETS, SecretFile::SUFFIX);
        match self {
            SecretFile::Module { module, part, name } => {
                write!(f, "modules/{module}/{part}/{secrets}/{name}{suffix}")
            }
            SecretFile::User { user, name } => write!(f, "users/{user}/{secrets}/{name}{suffix}"),
            SecretFile::Component { component, name } => {
                write!(f, "{secrets}/{component}/{name}{suffix}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::declaration::Platform;
    use crate::nix::StorePath;

    // A component crosses as the postcard of its WIT record: its derivation's case, path and
    // platform, its world's imports and exports, then its `component.toml`.
    #[test]
    fn a_component_is_laid_out_as_its_wit_record() {
        let component = Component {
            derivation: Some(Derivation {
                path: StorePath("/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-site.drv".into()),
                platform: Platform::X86_64Linux,
            }),
            world: World {
                imports: vec!["a:b/c@1.0.0".into()],
                exports: Vec::new(),
            },
            requirements: "memory = \"1 MiB\"".into(),
        };
        let mut expected = vec![1];
        expected.extend(crate::encode(
            "/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-site.drv",
        ));
        expected.push(1);
        expected.extend(crate::encode(&component.world.imports));
        expected.extend(crate::encode(&component.world.exports));
        expected.extend(crate::encode(&component.requirements));
        assert_eq!(crate::encode(&component), expected);
    }

    // A secret crosses as the postcard of its WIT record: its name, its user's case and name, then
    // its file.
    #[test]
    fn a_secret_is_laid_out_as_its_wit_record() {
        let file: SecretFile = "users/dyl/secrets/git-token.secret"
            .parse()
            .expect("a file");
        let secret = Secret {
            name: "git-token".parse().expect("a name"),
            user: Some("dyl".parse().expect("a user")),
            file,
        };
        let mut expected = crate::encode("git-token");
        expected.push(1);
        expected.extend(crate::encode("dyl"));
        expected.extend(crate::encode("users/dyl/secrets/git-token.secret"));
        assert_eq!(crate::encode(&secret), expected);
    }

    // A secret's file is a part's, a user's or a component's, in its `secrets/`; any other path is
    // refused.
    #[test]
    fn a_secret_s_file_is_a_part_s_a_user_s_or_a_component_s() {
        for path in [
            "modules/mail-server/stalwart/secrets/resend-key.secret",
            "modules/mail/smtp/secrets/mail.password_2.secret",
            "users/dyl/secrets/git-token.secret",
            "users/_build/secrets/key.secret",
            "secrets/cloudflare/token.secret",
        ] {
            let file: SecretFile = path.parse().expect(path);
            assert_eq!(file.to_string(), path);
        }
        for path in [
            "secrets/token.secret",
            "users/dyl/home/.netrc.secret",
            "modules/mail/secrets/relay-key.secret",
            "modules/mail/stalwart/secrets/relay-key",
            "modules/mail/stalwart/secrets/.secret",
            "modules/mail/stalwart/secrets/Relay.secret",
            "modules/a_b/stalwart/secrets/relay-key.secret",
            "users/Dyl/secrets/git-token.secret",
            "/users/dyl/secrets/git-token.secret",
            "./users/dyl/secrets/git-token.secret",
            "users/dyl/../dyl/secrets/git-token.secret",
            "accounts/cloudflare/token.secret",
        ] {
            assert!(
                matches!(path.parse::<SecretFile>(), Err(Error::Reject(_))),
                "{path}"
            );
        }
    }
}
