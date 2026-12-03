//! [`Accounts`]: the owner's accounts in `accounts/`, as the declaration holds them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use identity::{Name, Root, Seed};
use nix::FileSystemObject;
use provision::google_cloud::{Port, Protocol};
use provision::{ACCOUNTS, Provider, Requirements};
use secrecy::SecretString;

use crate::error::{Error, Result};
use crate::host::Machine;
use crate::locket::Locket;
use crate::secret::{Secret, TOKEN};
use crate::tree;

/// Returns the Google Cloud projects `directory` declares: the stem of each
/// `accounts/google-cloud/<project>.toml`.
pub(crate) fn projects(directory: &FileSystemObject) -> BTreeSet<String> {
    declared(directory, Provider::GoogleCloud)
}

/// Returns the accounts of `provider` that `directory` declares: the stem of each
/// `accounts/<provider>/<account>.toml`.
pub(crate) fn declared(directory: &FileSystemObject, provider: Provider) -> BTreeSet<String> {
    let dir = Path::new(ACCOUNTS).join(provider.to_string());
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

/// The accounts a declaration holds: each account's file by its provider's directory name and its
/// own, and the declaration's tree, which holds each provider's sealed token.
#[derive(Debug)]
pub struct Accounts {
    directory: FileSystemObject,
    files: BTreeMap<(String, String), String>,
}

impl Accounts {
    /// Returns each account's file as a source of its provider, ordered by provider and account.
    pub fn sources(&self) -> impl Iterator<Item = provision::Source<'_>> {
        self.files
            .iter()
            .map(|((provider, account), text)| provision::Source {
                provider,
                account,
                text,
            })
    }

    /// Opens `provider`'s token, `accounts/<provider>/token.secret`, under `root`.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] if the token is not sealed or is not UTF-8 text, and the errors of
    /// [`unseal`](crate::unseal).
    pub fn token(&self, root: &Seed<Root>, provider: Provider) -> Result<SecretString> {
        let secret = Secret::token(provider);
        let opened = secret.open(root, &self.directory)?;
        let text = std::str::from_utf8(&opened)
            .map_err(|_| Error::declared(format!("invalid token `{secret}`: not UTF-8 text")))?;
        Ok(SecretString::from(text.to_owned()))
    }
}

/// Reads the accounts `accounts/` declares in the declaration `infrastructure`, less what its
/// ignore files exclude.
///
/// Each provider's directory holds its token, `token.secret`, and its accounts, each one file,
/// `<account>.toml`. A declaration without `accounts/` declares no account.
///
/// # Errors
///
/// - [`Error::Io`] or [`Error::Ignore`] if the declaration cannot be read.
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
            if provider.parse::<Provider>().is_err() {
                return Err(Error::declared(format!(
                    "unknown provider `{provider}` in `{ACCOUNTS}/`"
                )));
            }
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
                        let text = std::str::from_utf8(contents).map_err(|_| refused(&path))?;
                        files.insert((provider.to_owned(), account.to_owned()), text.to_owned());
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
