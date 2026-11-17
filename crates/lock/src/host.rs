//! A host: what `cluster.toml` declares of it (where it exists, its architecture, what it selects
//! from the three roots), and [`Host`], what it resolves to with what `cluster.lock` records.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use identity::{Id, Name};
use nix::Platform;
use serde::de::value::MapAccessDeserializer;
use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::error::{Error, Result};
use crate::placement::{File, SealedCopy};
use crate::role::{Inputs, Role};
use crate::tree::{Root, RootName};

/// The superuser: the owner of an absolute placement, and the name [`UserName`] refuses.
pub(crate) const ROOT: &str = "root";

/// The longest user name, the limit of Linux's shadow utilities.
const USER_NAME_MAX: usize = 32;

/// A machine architecture a NixOS host declares; the host category supplies the OS.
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

/// A host as `[nixos.hosts]` declares it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Declared {
    pub(crate) location: Location,
    pub(crate) architecture: Architecture,
    #[serde(default)]
    pub(crate) features: Vec<RootName>,
    #[serde(default)]
    pub(crate) settings: Vec<RootName>,
    #[serde(default)]
    pub(crate) users: Vec<UserName>,
}

/// One of a host's selections: the root that names it, its name, and the users that carry its
/// home placements. A `users/` selection is carried by its own user, every other by every user
/// the host declares.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Selected<'a> {
    pub(crate) root: Root,
    pub(crate) name: &'a str,
    pub(crate) carriers: &'a [UserName],
}

impl Declared {
    /// Returns every selection, with its root and its carriers, in placement order.
    pub(crate) fn selected(&self) -> impl Iterator<Item = Selected<'_>> {
        let users = self.users.iter().map(|user| Selected {
            root: Root::Users,
            name: user.as_str(),
            carriers: std::slice::from_ref(user),
        });
        carried(Root::Features, &self.features, &self.users)
            .chain(carried(Root::Settings, &self.settings, &self.users))
            .chain(users)
    }
}

/// Returns each of `names` under `root` as a selection `carriers` carry.
fn carried<'a>(
    root: Root,
    names: &'a [RootName],
    carriers: &'a [UserName],
) -> impl Iterator<Item = Selected<'a>> {
    names.iter().map(move |name| Selected {
        root,
        name: name.as_str(),
        carriers,
    })
}

/// A host of the cluster, resolved: its name and id, where it exists and what it builds for, the
/// roles it holds with their inputs, what its selections compose, its users, and the apps it runs.
///
/// [`Declaration::hosts`](crate::Declaration::hosts) returns every host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub(crate) name: Name,
    pub(crate) id: Id<identity::Host>,
    pub(crate) location: Location,
    pub(crate) platform: Platform,
    pub(crate) roles: BTreeMap<Role, Inputs>,
    pub(crate) modules: Vec<String>,
    pub(crate) packages: BTreeSet<String>,
    pub(crate) users: Vec<User>,
    pub(crate) files: Vec<File>,
    pub(crate) apps: Vec<App>,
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

    /// Returns where the host exists.
    #[must_use]
    pub fn location(&self) -> &Location {
        &self.location
    }

    /// Returns the platform the host builds for.
    #[must_use]
    pub fn platform(&self) -> Platform {
        self.platform
    }

    /// Returns each role the host holds, with the inputs lock resolves for it.
    #[must_use]
    pub fn roles(&self) -> &BTreeMap<Role, Inputs> {
        &self.roles
    }

    /// Returns the `.nix` fragments its selections name, infra-relative, in placement order.
    #[must_use]
    pub fn modules(&self) -> &[String] {
        &self.modules
    }

    /// Returns the packages its `features/` selections name, each an attribute of nixpkgs.
    #[must_use]
    pub fn packages(&self) -> &BTreeSet<String> {
        &self.packages
    }

    /// Returns the users it carries, in the order the host declares them.
    #[must_use]
    pub fn users(&self) -> &[User] {
        &self.users
    }

    /// Returns the files its selections place, in placement order.
    #[must_use]
    pub fn files(&self) -> &[File] {
        &self.files
    }

    /// Returns the apps it runs, in the order of their names.
    #[must_use]
    pub fn apps(&self) -> &[App] {
        &self.apps
    }
}

/// A user a host carries, and the key of the user's home document sealed to the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct User {
    /// The user's name.
    pub name: UserName,
    /// The home document's key, the cluster seed's purpose key [`User::purpose`], sealed with the
    /// purpose as both parts of its associated data.
    pub home: SealedCopy,
}

impl User {
    /// Returns the purpose under which the cluster seed derives the key of `user`'s home
    /// document: `home/<user>`.
    #[must_use]
    pub fn purpose(user: &UserName) -> String {
        format!("home/{user}")
    }
}

/// A user a host declares: a selection into `users/`, and the NixOS user it becomes.
///
/// The grammar is POSIX's portable user name, `[a-z_][a-z0-9_-]*`, at most 32 characters. The
/// superuser's files are placed by absolute path, so `root` is refused.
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

/// Where a host exists: a machine whose disk belmont writes, `"metal"`, or an instance under a
/// provider, a table tagged by `cloud`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    /// A machine whose disk belmont writes.
    Metal,
    /// An instance under a provider.
    Cloud(Cloud),
}

/// A cloud instance, by its provider, which `cloud` names.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "cloud", rename_all = "lowercase")]
pub enum Cloud {
    /// A Google Compute Engine instance.
    Gcp(Gcp),
}

/// A Google Compute Engine instance.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Gcp {
    /// The machine type, as `e2-small`.
    pub machine_type: String,
    /// The zone, as `us-central1-a`.
    pub zone: String,
    /// The boot disk's size, in GB.
    pub disk_gb: u32,
}

/// The bare location of a machine belmont writes.
const METAL: &str = "metal";

impl<'de> Deserialize<'de> for Location {
    /// Reads `"metal"`, or a table tagged by `cloud` as [`Cloud`].
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Location;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "\"{METAL}\" or a table tagged `cloud`")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Location, E> {
                if value == METAL {
                    Ok(Location::Metal)
                } else {
                    Err(E::invalid_value(serde::de::Unexpected::Str(value), &self))
                }
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(self, map: M) -> Result<Location, M::Error> {
                Cloud::deserialize(MapAccessDeserializer::new(map)).map(Location::Cloud)
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A location is the bare `"metal"` or a provider's typed table.
    #[test]
    fn location_is_metal_or_a_tagged_table() {
        let read = |text: &str| {
            toml::from_str::<BTreeMap<String, Location>>(&format!("l = {text}"))
                .map(|mut table| table.remove("l").expect("the value"))
        };
        assert_eq!(read("\"metal\"").expect("metal"), Location::Metal);
        let cloud = read(
            "{ cloud = \"gcp\", machine-type = \"e2-small\", zone = \"us-central1-a\", disk-gb = 40 }",
        )
        .expect("a cloud");
        assert_eq!(
            cloud,
            Location::Cloud(Cloud::Gcp(Gcp {
                machine_type: "e2-small".into(),
                zone: "us-central1-a".into(),
                disk_gb: 40,
            }))
        );
        for (bad, named) in [
            ("\"embedded\"", "\"metal\" or a table tagged `cloud`"),
            ("{ zone = \"z\" }", "missing field `cloud`"),
            (
                "{ cloud = \"aws\" }",
                "unknown variant `aws`, expected `gcp`",
            ),
            (
                "{ cloud = \"gcp\", machine-type = \"e2-small\", zone = [\"a\"], disk-gb = 40 }",
                "expected a string",
            ),
        ] {
            let refusal = read(bad).expect_err(bad).to_string();
            assert!(refusal.contains(named), "{bad}: {refusal}");
        }
    }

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
