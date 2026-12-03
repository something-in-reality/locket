//! [`Process`], what a host's process reads of its closure.
//!
//! `build` renders it in the host's configuration, the host's module writes it as the process's
//! `--config`, and the process reads it back, so the type states the file once.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use identity::{Host, Id, Name, Sealed, Seed, UserName};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::error::Error;
use crate::topology::Role;

/// What a host's process reads of its host.
///
/// `FromStr` reads it from TOML; serde writes it as a table of the host's configuration.
///
/// # Examples
///
/// ```
/// use protocol::Role;
/// use protocol::process::Process;
///
/// let process: Process = "users = [\"dyl\"]\nroles = [\"log\"]".parse()?;
/// assert!(process.roles.contains(&Role::Log));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Process {
    /// The users the host carries, which ssh runs as.
    pub users: Vec<UserName>,
    /// The secrets the host reads, which `lib.compose` adds to what `build` renders.
    #[serde(default, skip_serializing_if = "Secrets::is_empty")]
    pub secrets: Secrets,
    /// The roles the host holds.
    pub roles: BTreeSet<Role>,
    /// On the host holding [`Role::Log`] alone, the log's seed sealed to it
    /// ([`identity::Seed::seal_log`]), whose key binds the endpoint the log is served on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<Sealed>,
    /// On the host holding the locket file's `gateway` role alone, what it serves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<Gateway>,
    /// The host's services the gateway reaches over TCP, `locket.listeners`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub listeners: Vec<Listener>,
    /// On a store host running in the project the locket's `bucket` names alone, the bucket that
    /// backs its blob store, `gs://<bucket>`, which `object::Bucket::open` opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<url::Url>,
    /// The apps the host runs, by name, which `lib.compose` reads of the host's `apps` with each
    /// app's component.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub apps: BTreeMap<Name, App>,
}

/// An app a host runs: its component, the domain it answers at, and the topics it is handed the
/// records of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    /// The app's WebAssembly component, `component.wasm` of the package its flake builds for the
    /// host's platform, in the host's closure.
    pub component: PathBuf,
    /// The domain the app answers HTTP at, through the gateway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// The topics the app is handed the records of, each another app's `<app>/<name>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<String>,
}

/// What the gateway's host serves: each app's `domain`, and each host's listeners.
///
/// The role lives in the locket's file alone and reaches its host through this, the host's
/// closure, so no record or wire carries it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gateway {
    /// Each host of the locket's id, by its name.
    #[serde(default)]
    pub hosts: BTreeMap<Name, Id<Host>>,
    /// The app served at each domain.
    #[serde(default)]
    pub routes: BTreeMap<String, Route>,
    /// Each host's listeners, by the host's name, which `lib.compose` reads of its system.
    #[serde(default)]
    pub listeners: BTreeMap<Name, Vec<Listener>>,
}

/// An app as the gateway reaches it: its name, and the hosts that run it, by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    /// The app's name, its file `apps/<app>.nix`.
    pub app: String,
    /// The hosts that run the app, in the order of their names.
    pub hosts: Vec<Name>,
}

/// A service the gateway reaches over TCP: at `name`, port `port` of the gateway, served at
/// `local` on the loopback address of its host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Listener {
    /// The name the service answers to, an address record of the gateway.
    pub name: String,
    /// The gateway's port.
    pub port: u16,
    /// The port on the host's loopback address.
    pub local: u16,
    /// Whether a connection opens with TLS, which the service terminates: the gateway routes
    /// it by the ClientHello's name, and any other connection by its port alone.
    #[serde(default)]
    pub implicit_tls: bool,
}

/// The secrets a host reads, each placed below one directory: a service's at `<name>`, read by
/// root, which hands it to the service; a user's at `<user>/<name>`, read by that user alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Secrets {
    /// The secrets the host's services read, by name.
    #[serde(default)]
    pub services: BTreeMap<SecretName, Secret>,
    /// The sealed secrets each user reads, each rekeyed for the host, by name.
    #[serde(default)]
    pub users: BTreeMap<UserName, BTreeMap<SecretName, RekeyedSecret>>,
}

impl Secrets {
    /// Returns whether the host reads no secret.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.services.is_empty() && self.users.is_empty()
    }

    /// Returns each sealed secret the host reads, its services' then its users'.
    pub fn sealed(&self) -> impl Iterator<Item = &RekeyedSecret> {
        let services = self.services.values().filter_map(|secret| match secret {
            Secret::Sealed(secret) => Some(secret),
            Secret::Derived | Secret::Ed25519 => None,
        });
        services.chain(self.users.values().flat_map(BTreeMap::values))
    }
}

/// A secret a host's services read, by where the host has it from.
///
/// serde writes a sealed secret as the table `{ sealed = <secret> }` and a derived one as its
/// kind, `"derived"` or `"ed25519"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Secret {
    /// A sealed secret, rekeyed for the host.
    Sealed(RekeyedSecret),
    /// 32 bytes the host derives from its seed ([`identity::Seed::derived_secret`]).
    Derived,
    /// An Ed25519 signing key the host derives from its seed ([`identity::Seed::ed25519_key`]).
    Ed25519,
}

/// The kind of a secret a host's services read, as `systemd.services.<unit>.secrets` states it.
///
/// serde writes it as `sealed`, `derived` or `ed25519`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SecretKind {
    /// A sealed file.
    Sealed,
    /// A secret derived from the host's seed.
    Derived,
    /// An Ed25519 signing key derived from the host's seed.
    Ed25519,
}

impl FromStr for Process {
    type Err = toml::de::Error;

    /// Parses the process's configuration as the host's module writes it.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        toml::from_str(text)
    }
}

/// A file a host manages in its owner's home, linked to the store copy of its source.
///
/// The system's account data resolves the home. `Display` writes `~<owner>/<path>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    /// The user that owns the file.
    pub owner: UserName,
    /// The path below the owner's home.
    pub path: RelativePath,
    /// The file of the declaration it links to the store copy of, by its declaration-relative
    /// path.
    pub source: String,
}

impl fmt::Display for File {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "~{}/{}", self.owner, self.path)
    }
}

/// A relative path of normal components, none empty, `.` or `..`, so it stays below any
/// directory it is joined to.
///
/// # Examples
///
/// ```
/// use std::path::Path;
///
/// use protocol::process::RelativePath;
///
/// let path = RelativePath::try_from(".config/token".to_owned())?;
/// assert_eq!(path.below(Path::new("/home/dyl")), Path::new("/home/dyl/.config/token"));
/// assert!(RelativePath::try_from("../etc/shadow".to_owned()).is_err());
/// # Ok::<(), protocol::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RelativePath(String);

impl RelativePath {
    /// Returns the path.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the path below `directory`.
    #[must_use]
    pub fn below(&self, directory: &Path) -> PathBuf {
        directory.join(&self.0)
    }
}

impl TryFrom<String> for RelativePath {
    type Error = Error;

    /// Parses a relative path.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] if the text is not such a path.
    fn try_from(text: String) -> Result<Self, Error> {
        let plain = |component: &str| !matches!(component, "" | "." | "..");
        if text.split('/').all(plain) {
            Ok(RelativePath(text))
        } else {
            Err(Error::Value {
                expected: "a relative path, without `.` or `..` components",
                found: text,
            })
        }
    }
}

impl From<RelativePath> for String {
    fn from(path: RelativePath) -> Self {
        path.0
    }
}

impl fmt::Display for RelativePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// A secret's name, the stem of its file `secrets/<name>.secret` of a part or a user, or the name a host
/// derives a secret by: lowercase letters, digits, dots, dashes and underscores, beginning with
/// a letter or a digit.
///
/// # Examples
///
/// ```
/// use protocol::process::SecretName;
///
/// let name: SecretName = "relay-key".parse()?;
/// assert_eq!(name.as_str(), "relay-key");
/// assert!("../relay-key".parse::<SecretName>().is_err());
/// assert!(".relay-key".parse::<SecretName>().is_err());
/// # Ok::<(), protocol::Error>(())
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
    fn try_from(text: String) -> Result<Self, Error> {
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
            Err(Error::Value {
                expected: "a secret's name: lowercase letters, digits, dots, dashes and \
                           underscores, from a letter or a digit",
                found: text,
            })
        }
    }
}

impl FromStr for SecretName {
    type Err = Error;

    /// Parses a secret's name, as [`SecretName::try_from`] does.
    fn from_str(text: &str) -> Result<Self, Error> {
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
    /// [`identity::Error::Open`] if the secret fails authentication under `seed`.
    pub fn open(&self, seed: &Seed<Host>) -> identity::Result<Zeroizing<Vec<u8>>> {
        seed.open(
            &self.associated_data.each_ref().map(String::as_bytes),
            &self.sealed,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(text: &str) -> RelativePath {
        RelativePath::try_from(text.to_owned()).expect("a relative path")
    }

    // A path holds normal components alone.
    #[test]
    fn relative_path_holds_plain_components() {
        assert_eq!(path(".config/token").as_str(), ".config/token");
        for text in [
            "",
            "/",
            "/etc/issue",
            "etc//issue",
            "etc/./issue",
            "../etc",
            "etc/",
        ] {
            let refusal = RelativePath::try_from(text.to_owned()).expect_err(text);
            assert!(matches!(refusal, Error::Value { .. }), "{text}: {refusal}");
        }
    }

    // The process reads what build renders, and refuses a field the type does not name and a
    // path that leaves its directory.
    #[test]
    fn process_reads_its_rendering_and_refuses_an_unknown_field() {
        let locket = Seed::<identity::Root>::generate().child(&"dev".parse().expect("a name"));
        let seed = locket.child(&"dev-3".parse().expect("a name"));
        let process = Process {
            users: vec!["dyl".parse::<UserName>().expect("a user name")],
            secrets: Secrets {
                services: BTreeMap::from([
                    (
                        "relay-key".parse().expect("a secret's name"),
                        Secret::Sealed(RekeyedSecret {
                            sealed: seed.seal(
                                &[
                                    b"modules/mail/stalwart/secrets/relay-key.secret",
                                    b"relay-key",
                                ],
                                b"key",
                            ),
                            associated_data: [
                                "modules/mail/stalwart/secrets/relay-key.secret".to_owned(),
                                "relay-key".to_owned(),
                            ],
                        }),
                    ),
                    (
                        "admin-password".parse().expect("a secret's name"),
                        Secret::Derived,
                    ),
                    ("dkim".parse().expect("a secret's name"), Secret::Ed25519),
                ]),
                users: BTreeMap::new(),
            },
            roles: BTreeSet::from([Role::Log, Role::Object, Role::Builder]),
            log: Some(locket.seal_log(&"dev-3".parse().expect("a name"))),
            gateway: Some(Gateway {
                hosts: BTreeMap::from([("dev-3".parse().expect("a name"), seed.id())]),
                routes: BTreeMap::from([(
                    "example.org".to_owned(),
                    Route {
                        app: "site".to_owned(),
                        hosts: vec!["dev-3".parse().expect("a name")],
                    },
                )]),
                listeners: BTreeMap::from([(
                    "dev-3".parse().expect("a name"),
                    vec![Listener {
                        name: "mail.example.org".to_owned(),
                        port: 993,
                        local: 1993,
                        implicit_tls: true,
                    }],
                )]),
            }),
            listeners: Vec::new(),
            bucket: Some("gs://project-dev".parse().expect("a URL")),
            apps: BTreeMap::from([(
                "site".parse().expect("a name"),
                App {
                    component: PathBuf::from("/nix/store/0000-app-site/component.wasm"),
                    domain: Some("example.org".to_owned()),
                    inputs: vec!["feed/items".to_owned()],
                },
            )]),
        };
        let rendered = toml::to_string(&process).expect("a table");
        assert!(
            rendered.contains("roles = [\"log\", \"object\", \"builder\"]"),
            "{rendered}"
        );
        assert!(rendered.contains("dkim = \"ed25519\""), "{rendered}");
        assert!(rendered.contains("implicit-tls = true"), "{rendered}");
        assert_eq!(rendered.parse::<Process>().expect("the rendering"), process);
        let log = process.log.as_ref().expect("the log's seed");
        assert_eq!(
            seed.open_log(log).expect("the log's seed").id(),
            locket.log().id()
        );
        for (from, to) in [
            ("users = ", "modules = []\nusers = "),
            (
                "[secrets.services.relay-key.sealed]",
                "[secrets.services.Relay.sealed]",
            ),
            ("dkim = \"ed25519\"", "dkim = \"ed448\""),
        ] {
            let edited = rendered.replacen(from, to, 1);
            assert_ne!(edited, rendered, "{from}");
            assert!(edited.parse::<Process>().is_err(), "{to}");
        }
        let base = toml::to_string(&Process::default()).expect("a table");
        assert_eq!(
            base.parse::<Process>().expect("the base system's"),
            Process::default()
        );
    }
}
