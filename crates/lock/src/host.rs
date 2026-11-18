//! A host: what `cluster.toml` declares of it (its architecture, what it imports from the three
//! roots), its [`Class`], and [`Host`], what a NixOS host resolves to with what `cluster.lock`
//! records. A darwin host resolves to [`darwin::Host`](crate::darwin::Host).

use std::collections::BTreeSet;
use std::fmt;

use identity::{Id, Name};
use nix::Platform;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::file::File;
use crate::role::Roles;
use crate::tree::{Root, RootName};

/// The superuser: the owner of a managed file at an absolute path, and the name [`UserName`]
/// refuses.
pub(crate) const ROOT: &str = "root";

/// The longest user name, the limit of Linux's shadow utilities.
const USER_NAME_MAX: usize = 32;

/// A machine architecture a host declares; the host's class supplies the OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Architecture {
    /// 64-bit x86.
    X86_64,
    /// 64-bit ARM.
    Aarch64,
}

impl Architecture {
    /// Returns the platform a NixOS host builds for: the architecture on Linux.
    pub(crate) fn platform(self) -> Platform {
        match self {
            Architecture::X86_64 => Platform::X86_64Linux,
            Architecture::Aarch64 => Platform::Aarch64Linux,
        }
    }
}

/// The class of a host, as the module system names the modules it evaluates: the table of
/// `cluster.toml` that declares it. The class decides where a managed file lands and whom it
/// belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    /// A NixOS host, of `[nixos.hosts]`.
    Nixos,
    /// A darwin host, of `[darwin.hosts]`.
    Darwin,
}

impl Class {
    /// Returns the directory that holds the users' homes.
    pub(crate) fn homes(self) -> &'static str {
        match self {
            Class::Nixos => "/home",
            Class::Darwin => "/Users",
        }
    }

    /// Returns the group a user's files belong to.
    pub(crate) fn users(self) -> &'static str {
        match self {
            Class::Nixos => "users",
            Class::Darwin => "staff",
        }
    }

    /// Returns the group the superuser's files belong to.
    pub(crate) fn root(self) -> &'static str {
        match self {
            Class::Nixos => ROOT,
            Class::Darwin => "wheel",
        }
    }
}

/// A host as `[nixos.hosts]` or `[darwin.hosts]` declares it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Declared {
    pub(crate) architecture: Architecture,
    #[serde(default)]
    pub(crate) features: Vec<RootName>,
    #[serde(default)]
    pub(crate) settings: Vec<RootName>,
    #[serde(default)]
    pub(crate) users: Vec<UserName>,
}

/// One directory a host imports: the root that names it, its name, and the users that carry its
/// `home/` files. A `users/` import is carried by its own user, every other by every user
/// the host declares.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Import<'a> {
    pub(crate) root: Root,
    pub(crate) name: &'a str,
    pub(crate) carriers: &'a [UserName],
}

impl Declared {
    /// Returns every import, with its root and its carriers, in the order its files apply.
    pub(crate) fn imports(&self) -> impl Iterator<Item = Import<'_>> {
        let users = self.users.iter().map(|user| Import {
            root: Root::Users,
            name: user.as_str(),
            carriers: std::slice::from_ref(user),
        });
        carried(Root::Features, &self.features, &self.users)
            .chain(carried(Root::Settings, &self.settings, &self.users))
            .chain(users)
    }
}

/// Returns each of `names` under `root` as an import `carriers` carry.
fn carried<'a>(
    root: Root,
    names: &'a [RootName],
    carriers: &'a [UserName],
) -> impl Iterator<Item = Import<'a>> {
    names.iter().map(move |name| Import {
        root,
        name: name.as_str(),
        carriers,
    })
}

/// A NixOS host of the cluster, resolved: its name and id, what it builds for, the roles it holds
/// with their configuration, what its imports compose, and its users.
///
/// [`Declaration::hosts`](crate::Declaration::hosts) returns every NixOS host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub(crate) name: Name,
    pub(crate) id: Id<identity::Host>,
    pub(crate) platform: Platform,
    pub(crate) roles: Roles,
    pub(crate) modules: Vec<String>,
    pub(crate) packages: BTreeSet<String>,
    pub(crate) users: Vec<UserName>,
    pub(crate) files: Vec<File>,
}

impl Host {
    /// Returns the host's name, its `networking.hostName`.
    #[must_use]
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// Returns the host's id.
    #[must_use]
    pub fn id(&self) -> Id<identity::Host> {
        self.id
    }

    /// Returns the platform the host builds for.
    #[must_use]
    pub fn platform(&self) -> Platform {
        self.platform
    }

    /// Returns the roles the host holds.
    #[must_use]
    pub fn roles(&self) -> &Roles {
        &self.roles
    }

    /// Returns the `.nix` fragments its imports hold, infra-relative, in import order.
    #[must_use]
    pub fn modules(&self) -> &[String] {
        &self.modules
    }

    /// Returns the packages its `features/` imports name, each an attribute of nixpkgs.
    #[must_use]
    pub fn packages(&self) -> &BTreeSet<String> {
        &self.packages
    }

    /// Returns the users it carries, in the order the host declares them.
    #[must_use]
    pub fn users(&self) -> &[UserName] {
        &self.users
    }

    /// Returns the managed files its imports hold, in import order.
    #[must_use]
    pub fn files(&self) -> &[File] {
        &self.files
    }
}

/// A user a host declares: an import from `users/`, and the user of the host that carries its
/// files.
///
/// The grammar is POSIX's portable user name, `[a-z_][a-z0-9_-]*`, at most 32 characters. The
/// superuser's files are managed by absolute path, so `root` is refused.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct UserName(String);

impl UserName {
    /// Returns the name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for UserName {
    type Error = Error;

    /// Parses a user name.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] when the text breaks the grammar or names the superuser.
    fn try_from(text: String) -> Result<Self> {
        let portable = text.len() <= USER_NAME_MAX
            && text.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
            && text
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
        if !portable || text == ROOT {
            return Err(Error::value(
                "a user name of a lowercase letter or `_`, then lowercase letters, digits, `_` and \
                 `-`, at most 32 characters, other than `root`",
                text,
            ));
        }
        Ok(UserName(text))
    }
}

impl From<UserName> for String {
    fn from(user: UserName) -> Self {
        user.0
    }
}

impl fmt::Display for UserName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_name_is_portable_and_other_than_root() {
        for name in ["dyl", "_build", "a-b_c9"] {
            assert!(UserName::try_from(name.to_owned()).is_ok(), "{name}");
        }
        for name in [
            "",
            "root",
            "9dyl",
            "-dyl",
            "Dyl",
            "dyl.bak",
            &"a".repeat(33),
        ] {
            let refusal = UserName::try_from(name.to_owned()).expect_err(name);
            assert!(matches!(refusal, Error::Value { .. }), "{name}: {refusal}");
        }
    }
}
