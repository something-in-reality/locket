//! The repositories a cluster depends on, as `cluster.toml`'s `[repositories]` declares them: each
//! one's SSH url and its host's pinned key, a `known_hosts` line. [`Repositories`] holds one value
//! per repository, by name, and the root derives each repository's read key by that name.

use std::fmt;
use std::str::FromStr;

use gix::Url;
use gix::url::Scheme;
use identity::{ReadKey, Root, Seed};
use serde::{Deserialize, Serialize};
use ssh_key::known_hosts::{Entry, HostPatterns};
use ssh_key::{Algorithm, PublicKey};

use crate::error::{Error, Result};

/// The port SSH listens on unless a url names another.
const SSH_PORT: u16 = 22;

/// A git repository reached over SSH: its url and the host key its server must present.
///
/// The url is an SSH url with a user, `git@github.com:org/repo.git` or
/// `ssh://git@host:2222/org/repo.git`. The host key is a `known_hosts` line naming the url's host and
/// an `ssh-ed25519` key, as `ssh-keyscan` and GitHub's documentation print one.
///
/// # Examples
///
/// ```
/// use lock::Remote;
///
/// let remote = Remote::new(
///     "git@github.com:012-dev/infra.git",
///     "github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl",
/// )?;
/// assert_eq!(remote.to_string(), "git@github.com:012-dev/infra.git");
/// assert!(Remote::new("https://github.com/012-dev/infra.git", "github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl").is_err());
/// # Ok::<(), lock::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Table", into = "Table")]
pub struct Remote {
    url: Url,
    host_key: Entry,
}

/// A remote as `cluster.toml` and the per-host input write it: a table of its url and its host key.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Table {
    url: String,
    host_key: String,
}

impl Remote {
    /// Parses a remote from its SSH url and its host's `known_hosts` line.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] when the url is no SSH url with a host and a user, when the line is no
    /// `known_hosts` line, or when the line names another host or a key other than `ssh-ed25519`.
    pub fn new(url: &str, host_key: &str) -> Result<Self> {
        let parsed = Url::from_bytes(url.into())
            .ok()
            .filter(|parsed| parsed.scheme == Scheme::Ssh && parsed.host().is_some())
            .filter(|parsed| parsed.user().is_some())
            .filter(|parsed| !parsed.path.starts_with(b"-"))
            .ok_or_else(|| {
                Error::value(
                    "an SSH url with a user and a host, as `git@github.com:org/repo.git`",
                    url,
                )
            })?;
        let entry = Entry::from_str(host_key).map_err(|_| {
            Error::value(
                "a known_hosts line, as `github.com ssh-ed25519 AAAA…`",
                host_key,
            )
        })?;
        let remote = Remote {
            url: parsed,
            host_key: entry,
        };
        let host = remote.known_host();
        let named = remote.host_key.marker().is_none()
            && matches!(remote.host_key.host_patterns(), HostPatterns::Patterns(patterns) if patterns.contains(&host));
        if !named {
            return Err(Error::value(
                "a known_hosts line naming the url's host, with no marker",
                host_key,
            ));
        }
        if remote.host_key().algorithm() != Algorithm::Ed25519 {
            return Err(Error::value("an `ssh-ed25519` host key", host_key));
        }
        Ok(remote)
    }

    /// Returns the url.
    #[must_use]
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// Returns the key the remote's server must present.
    #[must_use]
    pub fn host_key(&self) -> &PublicKey {
        self.host_key.public_key()
    }

    /// Returns the server's host name.
    pub(crate) fn host(&self) -> &str {
        self.url.host().expect("a remote's url names a host")
    }

    /// Returns the server's port.
    pub(crate) fn port(&self) -> u16 {
        self.url.port.unwrap_or(SSH_PORT)
    }

    /// Returns the user the session authenticates as.
    pub(crate) fn user(&self) -> &str {
        self.url.user().expect("a remote's url names a user")
    }

    /// Returns the command that runs `service` on the remote's repository, as git's own SSH
    /// transport spells it: the service, then the path quoted for the remote shell.
    pub(crate) fn command(&self, service: gix::protocol::transport::Service) -> String {
        let path = gix::url::expand_path::for_shell(self.url.path.clone());
        format!("{} {}", service.as_str(), gix::quote::single(path.as_ref()))
    }

    /// Returns the host as a `known_hosts` line names it: bare on port 22, bracketed with the port
    /// otherwise.
    fn known_host(&self) -> String {
        match self.port() {
            SSH_PORT => self.host().to_owned(),
            port => format!("[{}]:{port}", self.host()),
        }
    }
}

impl TryFrom<Table> for Remote {
    type Error = Error;

    fn try_from(table: Table) -> Result<Self> {
        Remote::new(&table.url, &table.host_key)
    }
}

impl From<Remote> for Table {
    fn from(remote: Remote) -> Self {
        Table {
            url: remote.to_string(),
            host_key: remote.host_key.to_string(),
        }
    }
}

impl fmt::Display for Remote {
    /// Writes the url as it was declared.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.url.to_bstring(), f)
    }
}

/// One value per repository a cluster depends on: `infra`, which declares the cluster, and
/// `belmont`, whose source builds it.
///
/// Each repository's name is the name the root derives its read key under and the credential
/// the builder loads that key as. `Repositories<Remote>` is `cluster.toml`'s `[repositories]`, and
/// [`Repositories::read_keys`] derives the read keys.
///
/// # Examples
///
/// ```
/// use identity::{Root, Seed};
/// use lock::Repositories;
///
/// let root = Seed::<Root>::generate();
/// let keys = Repositories::read_keys(&root);
/// let names: Vec<_> = keys.iter().map(|(name, _)| name).collect();
/// assert_eq!(names, ["infra", "belmont"]);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Repositories<T = Remote> {
    /// The infra repository, which declares the cluster.
    pub infra: T,
    /// The belmont repository, at the revision the lock pins.
    pub belmont: T,
}

/// Each repository's name.
const NAMES: Repositories<&str> = Repositories {
    infra: "infra",
    belmont: "belmont",
};

impl<T> Repositories<T> {
    /// Returns each repository's name with its value: `infra`, then `belmont`.
    pub fn iter(&self) -> impl Iterator<Item = (&'static str, &T)> {
        [(NAMES.infra, &self.infra), (NAMES.belmont, &self.belmont)].into_iter()
    }

    /// Returns one value per repository, made by `f` from the repository's name and its value
    /// here.
    pub fn map<U>(&self, mut f: impl FnMut(&'static str, &T) -> U) -> Repositories<U> {
        Repositories {
            infra: f(NAMES.infra, &self.infra),
            belmont: f(NAMES.belmont, &self.belmont),
        }
    }

    /// Returns one value per repository, made by `f`, or the first error it returns.
    ///
    /// # Errors
    ///
    /// The first error `f` returns, in the order `infra`, then `belmont`.
    pub fn try_map<U, E>(
        &self,
        mut f: impl FnMut(&'static str, &T) -> Result<U, E>,
    ) -> Result<Repositories<U>, E> {
        Ok(Repositories {
            infra: f(NAMES.infra, &self.infra)?,
            belmont: f(NAMES.belmont, &self.belmont)?,
        })
    }
}

impl Repositories<ReadKey> {
    /// Derives each repository's read key from the root, by the repository's name.
    #[must_use]
    #[expect(
        clippy::missing_panics_doc,
        reason = "each repository's name is a DNS label"
    )]
    pub fn read_keys(root: &Seed<Root>) -> Self {
        NAMES.map(|name, _| {
            root.read_key(&name.parse().expect("a repository's name is a DNS label"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GITHUB: &str = "github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";

    #[test]
    fn remote_runs_git_services_as_git_quotes_them() {
        use gix::protocol::transport::Service;
        let scp = Remote::new("git@github.com:012-dev/infra.git", GITHUB).expect("a remote");
        assert_eq!(
            scp.command(Service::UploadPack),
            "git-upload-pack '012-dev/infra.git'"
        );
        assert_eq!(
            (scp.host(), scp.port(), scp.user()),
            ("github.com", 22, "git")
        );
        let url = Remote::new("ssh://git@github.com/012-dev/infra.git", GITHUB).expect("a remote");
        assert_eq!(
            url.command(Service::ReceivePack),
            "git-receive-pack '/012-dev/infra.git'"
        );
        let ported = Remote::new(
            "ssh://git@localhost:2222/srv/infra.git",
            "[localhost]:2222 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl",
        )
        .expect("a remote on another port");
        assert_eq!(ported.port(), 2222);
    }

    #[test]
    fn remote_refuses_what_it_cannot_dial_or_pin() {
        for (url, host_key) in [
            ("https://github.com/012-dev/infra.git", GITHUB),
            ("github.com:012-dev/infra.git", GITHUB),
            ("git@github.com:-oProxyCommand=x", GITHUB),
            ("git@gitlab.com:012-dev/infra.git", GITHUB),
            ("git@github.com:012-dev/infra.git", "github.com ssh-ed25519"),
            (
                "git@github.com:012-dev/infra.git",
                "@revoked github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl",
            ),
            (
                "git@github.com:012-dev/infra.git",
                "github.com ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBEmKSENjQEezOmxkZMy7opKgwFB9nkt5YRrYMjNuG5N87uRgg6CLrbo5wAdT/y6v0mKV0U2w0WZ2YB/++Tpockg=",
            ),
        ] {
            let refusal = Remote::new(url, host_key).expect_err(url);
            assert!(matches!(refusal, Error::Value { .. }), "{url}: {refusal}");
        }
    }

    #[test]
    fn remote_reads_back_from_its_spelling() {
        let remote = Remote::new("git@github.com:012-dev/infra.git", GITHUB).expect("a remote");
        let json = serde_json::to_string(&remote).expect("the spelling");
        assert_eq!(
            json,
            format!(r#"{{"url":"git@github.com:012-dev/infra.git","host-key":"{GITHUB}"}}"#)
        );
        let read: Remote = serde_json::from_str(&json).expect("the remote");
        assert_eq!(read, remote);
    }
}
