//! [`Accounts`]: the owner's accounts in `accounts/`, as the declaration holds them.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use identity::{Name, Root, Seed};
use nix::FileSystemObject;
use secrecy::SecretString;

use crate::error::{Error, Result};
use crate::google_cloud::{Port, Project, Protocol};
use crate::host::Machine;
use crate::locket::Locket;
use crate::requirements::Requirements;
use crate::secret::{Secret, TOKEN};
use crate::tree;

/// The directory of the owner's accounts, at the declaration's root.
pub const ACCOUNTS: &str = "accounts";

/// The directory of the Cloudflare accounts, under [`ACCOUNTS`].
pub(crate) const CLOUDFLARE: &str = "cloudflare";

/// The directory of the Google Cloud accounts, under [`ACCOUNTS`].
pub(crate) const GOOGLE_CLOUD: &str = "google-cloud";

/// Returns the Google Cloud projects `directory` declares, each
/// `accounts/google-cloud/<project>.toml` by its stem, with the number its file states.
///
/// # Errors
///
/// - [`Error::Toml`] if a project's file is not a project's ([`Project`]).
/// - [`Error::Declared`] if a project's file is not UTF-8.
pub(crate) fn projects(directory: &FileSystemObject) -> Result<BTreeMap<String, u64>> {
    let dir = Path::new(ACCOUNTS).join(GOOGLE_CLOUD);
    let Some(FileSystemObject::Directory(entries)) = tree::within(directory, &dir) else {
        return Ok(BTreeMap::new());
    };
    let files = entries.iter().filter_map(|(name, object)| {
        let FileSystemObject::Regular { contents, .. } = object else {
            return None;
        };
        let project = name.to_str()?.strip_suffix(".toml")?;
        (!project.is_empty()).then_some((project, contents))
    });
    files
        .map(|(project, contents)| {
            let path = dir.join(format!("{project}.toml"));
            let text = std::str::from_utf8(contents)
                .map_err(|_| Error::declared(format!("invalid `{}`: not UTF-8", path.display())))?;
            let file: Project =
                toml::from_str(text).map_err(|source| Error::Toml { path, source })?;
            Ok((project.to_owned(), file.number))
        })
        .collect()
}

/// Returns the refusal of `host` running in `project`, which `accounts/` does not declare.
#[must_use]
pub fn unknown_project(project: &str, host: &Name) -> Error {
    Error::declared_with_help(
        format!("unknown project `{project}` of host `{host}`"),
        format!("declare it as `{ACCOUNTS}/{GOOGLE_CLOUD}/{project}.toml`"),
    )
}

/// Returns the accounts of `provider` that `directory` declares: the stem of each
/// `accounts/<provider>/<account>.toml`.
pub(crate) fn declared(directory: &FileSystemObject, provider: &str) -> BTreeSet<String> {
    let dir = Path::new(ACCOUNTS).join(provider);
    let Some(FileSystemObject::Directory(entries)) = tree::within(directory, &dir) else {
        return BTreeSet::new();
    };
    entries
        .iter()
        .filter(|(_, object)| matches!(object, FileSystemObject::Regular { .. }))
        .filter_map(|(name, _)| name.to_str()?.strip_suffix(".toml"))
        .filter(|stem| !stem.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The accounts a declaration holds: each account's file, parsed as TOML, by its provider's
/// directory name and its own, and the declaration's tree, which holds each provider's sealed
/// token.
#[derive(Debug)]
pub struct Accounts {
    directory: FileSystemObject,
    files: BTreeMap<(String, String), toml::Table>,
}

impl Accounts {
    /// Returns each account's file, by its provider's directory name and the account's name.
    #[must_use]
    pub fn files(&self) -> &BTreeMap<(String, String), toml::Table> {
        &self.files
    }

    /// Opens `provider`'s token, `accounts/<provider>/token.secret`, under `root`: its text less
    /// the whitespace around it, as a file sealed from standard input ends in a newline.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] if the token is not sealed or is not UTF-8 text, and the errors of
    /// [`unseal`](crate::unseal).
    pub fn token(&self, root: &Seed<Root>, provider: impl fmt::Display) -> Result<SecretString> {
        let secret = Secret::token(provider);
        let opened = secret.open(root, &self.directory)?;
        let text = std::str::from_utf8(&opened)
            .map_err(|_| Error::declared(format!("invalid token `{secret}`: not UTF-8 text")))?;
        Ok(SecretString::from(text.trim().to_owned()))
    }
}

/// Reads the accounts `accounts/` declares in the declaration `infrastructure`, less what its
/// ignore files exclude.
///
/// Each provider's directory holds its token, `token.secret`, and its accounts, each one file,
/// `<account>.toml`, whose name is lower-case DNS labels joined by dots. A declaration without
/// `accounts/` declares no account.
///
/// # Errors
///
/// - [`Error::Io`] or [`Error::Ignore`] if the declaration cannot be read.
/// - [`Error::Toml`] if an account's file is not TOML.
/// - [`Error::Declared`] if `accounts/` holds what its layout does not name.
pub fn accounts(infrastructure: impl AsRef<Path>) -> Result<Accounts> {
    let directory = tree::directory(infrastructure.as_ref())?;
    let dir = Path::new(ACCOUNTS);
    let refused = |path: &Path| {
        Error::declared(format!(
            "unexpected `{}`: expected `{ACCOUNTS}/<provider>/{TOKEN}` and \
             `{ACCOUNTS}/<provider>/<account>.toml`",
            path.display()
        ))
    };
    let mut files = BTreeMap::new();
    if let Some(object) = tree::within(&directory, dir) {
        let FileSystemObject::Directory(providers) = object else {
            return Err(refused(dir));
        };
        for (provider, object) in providers {
            let path = dir.join(provider);
            let (Some(provider), FileSystemObject::Directory(entries)) =
                (provider.to_str(), object)
            else {
                return Err(refused(&path));
            };
            for (name, object) in entries {
                let path = path.join(name);
                let name = name.to_str().ok_or_else(|| refused(&path))?;
                match object {
                    FileSystemObject::Regular { .. } if name == TOKEN => {}
                    FileSystemObject::Regular { contents, .. } => {
                        let account = name
                            .strip_suffix(".toml")
                            .filter(|stem| !stem.is_empty())
                            .ok_or_else(|| refused(&path))?;
                        if !account
                            .split('.')
                            .all(|label| label.parse::<Name>().is_ok())
                        {
                            return Err(Error::declared(format!(
                                "invalid account `{account}` of {provider}: must be lower-case \
                                 DNS labels joined by dots"
                            )));
                        }
                        let text = std::str::from_utf8(contents).map_err(|_| refused(&path))?;
                        let table = text.parse().map_err(|source| Error::Toml {
                            path: path.clone(),
                            source,
                        })?;
                        files.insert((provider.to_owned(), account.to_owned()), table);
                    }
                    FileSystemObject::Directory(_) => {
                        return Err(Error::declared(format!(
                            "unexpected directory `{}`: an account is one file, `{}.toml`",
                            path.display(),
                            path.display()
                        )));
                    }
                    FileSystemObject::Symlink { .. } => return Err(refused(&path)),
                }
            }
        }
    }
    Ok(Accounts { directory, files })
}

/// Refuses, in `locket` with a gateway, a name a host other than the gateway's answers to, and a
/// port another cloud host's firewall opens but its endpoint's: the gateway is the locket's
/// public edge. A locket with no gateway is not refused.
///
/// # Errors
///
/// [`Error::Declared`] naming the host and the name or port, with the role's definition.
pub fn public(locket: &Locket, requirements: &BTreeMap<Name, Requirements>) -> Result<()> {
    let Some(gateway) = locket.gateway() else {
        return Ok(());
    };
    let endpoint = Port::new(Protocol::Udp, protocol::Relay::PORT);
    let role = crate::Role::Gateway;
    let refused =
        |what: String| Error::declared_with_help(what, format!("`{role}` {}", role.definition()));
    for host in locket.hosts().filter(|host| host.name() != gateway.name()) {
        let Some(required) = requirements.get(host.name()) else {
            continue;
        };
        let name = host.name();
        if let Some(domain) = required.names.first() {
            let gateway = gateway.name();
            return Err(refused(format!(
                "name `{domain}` on host `{name}`, not the gateway `{gateway}`"
            )));
        }
        let cloud = matches!(host.machine(), Machine::Cloud(_));
        if let Some(port) = required
            .ports
            .iter()
            .find(|port| cloud && **port != endpoint)
        {
            return Err(refused(format!(
                "public port `{port}` on host `{name}`, not the gateway"
            )));
        }
    }
    Ok(())
}
