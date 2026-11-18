//! [`Process`]: what a host's process reads of its closure. `build` renders it inside the host's
//! configuration, the host's NixOS module writes that table as the process's `--config`, and the
//! process reads it back, so the type states the file once. A [`File`] is a file the host manages,
//! and the process opens those that hold a [`RekeyedSecret`].

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use identity::{Host, Sealed, Seed, UserName};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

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
    /// Where the file lands, absolute.
    pub destination: String,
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
    /// The directory, absolute.
    pub path: String,
    /// The mode it is created with, in octal.
    pub mode: String,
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

    // The process reads what build renders, and refuses a field the type does not name.
    #[test]
    fn process_reads_its_rendering_and_refuses_an_unknown_field() {
        let seed = Seed::<identity::Root>::generate()
            .child(&"dev".parse().expect("a name"))
            .child(&"dev-3".parse().expect("a name"));
        let associated_data = ["token.secret".to_owned(), "/var/lib/token".to_owned()];
        let process = Process {
            users: vec![UserName::try_from("dyl".to_owned()).expect("a user name")],
            files: vec![File {
                destination: "/var/lib/token".to_owned(),
                owner: "root".to_owned(),
                group: "root".to_owned(),
                directories: vec![Directory {
                    path: "/var/lib".to_owned(),
                    mode: "0755".to_owned(),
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
        assert!(
            format!("modules = []\n{rendered}")
                .parse::<Process>()
                .is_err()
        );
        assert_eq!(
            Process::default()
                .to_string()
                .parse::<Process>()
                .expect("the base system's"),
            Process::default()
        );
    }
}
