//! [`Process`]: what a host's process reads of its closure. `build` renders it inside the host's
//! configuration, the host's NixOS module writes that table as the process's `--config`, and the
//! process reads it back, so the type states the file once. A [`File`] is a file the host manages,
//! and the process opens those that hold a [`RekeyedSecret`].

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use identity::{Host, Sealed, Seed, UserName};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::error::Error;
use crate::topology::Role;

/// What a host's process reads of its host: the users exec runs as, the managed files whose
/// secrets it opens, and the roles the host holds.
///
/// `FromStr` and `Display` read and write it as TOML.
///
/// # Examples
///
/// ```
/// use protocol::Role;
/// use protocol::process::Process;
///
/// let process: Process = "users = [\"dyl\"]\nfiles = []\nroles = [\"log\"]".parse()?;
/// assert!(process.roles.contains(&Role::Log));
/// assert_eq!(process.to_string().parse::<Process>()?, process);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Process {
    /// The users the host carries, which exec runs as.
    pub users: Vec<UserName>,
    /// The managed files that hold a secret.
    pub files: Vec<File>,
    /// The roles the host holds.
    pub roles: BTreeSet<Role>,
}

impl FromStr for Process {
    type Err = toml::de::Error;

    /// Parses the process's configuration as the host's module writes it.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        toml::from_str(text)
    }
}

impl fmt::Display for Process {
    /// Writes the process's configuration as TOML.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = toml::to_string(self).map_err(|_| fmt::Error)?;
        f.write_str(&text)
    }
}

/// A file a host manages: where it lands, its owner and group, the directories created on the way,
/// and what it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    /// Where the file lands.
    pub destination: AbsolutePath,
    /// The user that owns the file and the directories on the way.
    pub owner: String,
    /// The group the file and the directories on the way belong to.
    pub group: String,
    /// The directories created on the way, shallowest first.
    pub directories: Vec<Directory>,
    /// What the file holds.
    #[serde(flatten)]
    pub content: Content,
}

/// A directory created on the way to a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Directory {
    /// The directory.
    pub path: AbsolutePath,
    /// The mode it is created with.
    pub mode: Mode,
}

/// The mode a directory on the way to a file is created with, written as its octal digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    /// A directory below a user's home, the user's alone.
    #[serde(rename = "0700")]
    Owned,
    /// A directory on the way to an absolute path, which every user reads.
    #[serde(rename = "0755")]
    System,
}

/// An absolute path of plain components: it begins at `/`, and none of its components is empty,
/// `.` or `..`, so the path below a directory stays below it.
///
/// # Examples
///
/// ```
/// use std::path::Path;
///
/// use protocol::process::AbsolutePath;
///
/// let path = AbsolutePath::try_from("/var/lib/token".to_owned())?;
/// assert_eq!(path.below(Path::new("/run/secrets")), Path::new("/run/secrets/var/lib/token"));
/// assert!(AbsolutePath::try_from("/var/../etc/shadow".to_owned()).is_err());
/// # Ok::<(), protocol::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AbsolutePath(String);

impl AbsolutePath {
    /// Returns the path.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns the path below `directory`.
    #[must_use]
    pub fn below(&self, directory: &Path) -> PathBuf {
        directory.join(&self.0[1..])
    }
}

impl TryFrom<String> for AbsolutePath {
    type Error = Error;

    /// Parses an absolute path.
    ///
    /// # Errors
    ///
    /// [`Error::Path`] when the text begins elsewhere than `/`, or holds an empty component, `.`
    /// or `..`.
    fn try_from(text: String) -> Result<Self, Error> {
        let plain = |component: &str| !matches!(component, "" | "." | "..");
        match text.strip_prefix('/') {
            Some(below) if below.split('/').all(plain) => Ok(AbsolutePath(text)),
            _ => Err(Error::Path { found: text }),
        }
    }
}

impl From<AbsolutePath> for String {
    fn from(path: AbsolutePath) -> Self {
        path.0
    }
}

impl fmt::Display for AbsolutePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// What a managed file holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Content {
    /// A file of the infra directory, by its infra-relative path, linked to its store copy.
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
    /// The associated data: the source, then the destination.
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

    fn path(text: &str) -> AbsolutePath {
        AbsolutePath::try_from(text.to_owned()).expect("an absolute path")
    }

    // A path begins at `/` and holds plain components alone.
    #[test]
    fn absolute_path_holds_plain_components() {
        assert_eq!(path("/etc/issue").as_str(), "/etc/issue");
        for text in [
            "",
            "/",
            "etc/issue",
            "/etc//issue",
            "/etc/./issue",
            "/../etc",
            "/etc/",
        ] {
            let refusal = AbsolutePath::try_from(text.to_owned()).expect_err(text);
            assert!(matches!(refusal, Error::Path { .. }), "{text}: {refusal}");
        }
    }

    // The process reads what build renders, and refuses a field the type does not name, a mode
    // other than the two a directory is created with, and a destination that leaves its
    // directory.
    #[test]
    fn process_reads_its_rendering_and_refuses_an_unknown_field() {
        let seed = Seed::<identity::Root>::generate()
            .child(&"dev".parse().expect("a name"))
            .child(&"dev-3".parse().expect("a name"));
        let associated_data = ["token.secret".to_owned(), "/var/lib/token".to_owned()];
        let process = Process {
            users: vec![UserName::try_from("dyl".to_owned()).expect("a user name")],
            files: vec![File {
                destination: path("/var/lib/token"),
                owner: "root".to_owned(),
                group: "root".to_owned(),
                directories: vec![Directory {
                    path: path("/var/lib"),
                    mode: Mode::System,
                }],
                content: Content::Secret(RekeyedSecret {
                    sealed: seed.seal(&associated_data.each_ref().map(String::as_bytes), b"token"),
                    associated_data,
                }),
            }],
            roles: BTreeSet::from([Role::Object, Role::Builder]),
        };
        let rendered = process.to_string();
        assert!(
            rendered.contains("roles = [\"object\", \"builder\"]"),
            "{rendered}"
        );
        assert_eq!(rendered.parse::<Process>().expect("the rendering"), process);
        assert!(rendered.contains("mode = \"0755\""), "{rendered}");
        for (from, to) in [
            ("users = ", "modules = []\nusers = "),
            ("mode = \"0755\"", "mode = \"0777\""),
            ("\"/var/lib/token\"", "\"/var/../token\""),
        ] {
            let edited = rendered.replacen(from, to, 1);
            assert_ne!(edited, rendered, "{from}");
            assert!(edited.parse::<Process>().is_err(), "{to}");
        }
        assert_eq!(
            Process::default()
                .to_string()
                .parse::<Process>()
                .expect("the base system's"),
            Process::default()
        );
    }
}
