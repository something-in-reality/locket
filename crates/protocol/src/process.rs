//! [`Process`]: what a host's process reads of its closure. `build` renders it inside the host's
//! configuration, the host's module, of either class, writes that table as the process's
//! `--config`, and the process reads it back, so the type states the file once. A [`File`] is a
//! file the host manages, and the process opens those that hold a [`RekeyedSecret`].

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use identity::{Host, Sealed, Seed, UserName};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::error::Error;
use crate::topology::Role;

/// What a host's process reads of its host: the users ssh runs as, the managed files whose
/// secrets it opens, the roles the host holds, and on the log's host the log's sealed seed.
///
/// `FromStr` reads it from TOML, and serde writes it as a table of the host's configuration.
///
/// # Examples
///
/// ```
/// use protocol::Role;
/// use protocol::process::Process;
///
/// let process: Process = "users = [\"dyl\"]\nfiles = []\nroles = [\"log\"]".parse()?;
/// assert!(process.roles.contains(&Role::Log));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Process {
    /// The users the host carries, which ssh runs as.
    pub users: Vec<UserName>,
    /// The managed files that hold a secret.
    pub files: Vec<File>,
    /// The roles the host holds.
    pub roles: BTreeSet<Role>,
    /// The log's seed sealed to the host ([`identity::Seed::seal_log`]), on the host that holds
    /// [`Role::Log`] alone: the process serves the log on the endpoint the seed's key binds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<Sealed>,
}

impl FromStr for Process {
    type Err = toml::de::Error;

    /// Parses the process's configuration as the host's module writes it.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        toml::from_str(text)
    }
}

/// A file a host manages: its owner, its path below the owner's home, and what it holds. The
/// system's account data resolves the home and the group.
///
/// `Display` writes it as `~<owner>/<path>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    /// The user that owns the file.
    pub owner: UserName,
    /// The path below the owner's home.
    pub path: RelativePath,
    /// What the file holds.
    #[serde(flatten)]
    pub content: Content,
}

impl fmt::Display for File {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "~{}/{}", self.owner, self.path)
    }
}

/// A relative path of plain components: none of its components is empty, `.` or `..`, so the
/// path below a directory stays below it.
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
    /// [`Error::Path`] when the text holds an empty component, `.` or `..`, or begins at `/`.
    fn try_from(text: String) -> Result<Self, Error> {
        let plain = |component: &str| !matches!(component, "" | "." | "..");
        if text.split('/').all(plain) {
            Ok(RelativePath(text))
        } else {
            Err(Error::Path { found: text })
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

/// What a managed file holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Content {
    /// A file of the declaration, by its declaration-relative path, linked to its
    /// store copy.
    Source(String),
    /// A secret rekeyed for the host, which the host's process opens.
    Secret(RekeyedSecret),
}

/// A secret rekeyed for one host: sealed under the host's seed, with the associated data that
/// opens it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct RekeyedSecret {
    /// The sealed bytes.
    pub sealed: Sealed,
    /// The associated data: the source, then the path below the home as the tree states it,
    /// `~/<path>`.
    pub associated_data: [String; 2],
}

impl RekeyedSecret {
    /// Opens the secret with `seed`, the seed of the host it was sealed for, under its associated
    /// data.
    ///
    /// # Errors
    ///
    /// [`identity::Error::Open`] when the secret was sealed for another host or changed after
    /// sealing.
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

    // A path holds plain components alone.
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
            assert!(matches!(refusal, Error::Path { .. }), "{text}: {refusal}");
        }
    }

    // The process reads what build renders, and refuses a field the type does not name and a
    // path that leaves its directory.
    #[test]
    fn process_reads_its_rendering_and_refuses_an_unknown_field() {
        let cluster = Seed::<identity::Root>::generate().child(&"dev".parse().expect("a name"));
        let seed = cluster.child(&"dev-3".parse().expect("a name"));
        let associated_data = ["token.secret".to_owned(), "~/.config/token".to_owned()];
        let process = Process {
            users: vec!["dyl".parse::<UserName>().expect("a user name")],
            files: vec![File {
                owner: "dyl".parse().expect("a user name"),
                path: path(".config/token"),
                content: Content::Secret(RekeyedSecret {
                    sealed: seed.seal(&associated_data.each_ref().map(String::as_bytes), b"token"),
                    associated_data,
                }),
            }],
            roles: BTreeSet::from([Role::Log, Role::Object, Role::Builder]),
            log: Some(cluster.seal_log(&"dev-3".parse().expect("a name"))),
        };
        let rendered = toml::to_string(&process).expect("a table");
        assert!(
            rendered.contains("roles = [\"log\", \"object\", \"builder\"]"),
            "{rendered}"
        );
        assert_eq!(rendered.parse::<Process>().expect("the rendering"), process);
        let log = process.log.as_ref().expect("the log's seed");
        assert_eq!(
            seed.open_log(log).expect("the log's seed").id(),
            cluster.log().id()
        );
        for (from, to) in [
            ("users = ", "modules = []\nusers = "),
            ("\".config/token\"", "\".config/../token\""),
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
