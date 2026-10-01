//! A host: what `cluster.toml` declares of it (where it exists, what it builds for, what it
//! selects from the three roots), the ids `cluster.lock` resolves for it, and what it composes from
//! them. `location` is the one grammar that departs serde's defaults: a bare `"metal"` or a
//! provider's own table, tagged by `cloud`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use identity::{Id, Service};
use nix::System;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::placement::File;
use crate::role::{Role, Roles};
use crate::tree::{Root, RootName};

/// The superuser: the owner of an absolute placement, and the name [`UserName`] refuses.
pub(crate) const ROOT: &str = "root";

/// A machine architecture a NixOS host declares; the host category supplies the OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub(crate) enum Architecture {
    /// 64-bit x86.
    #[serde(rename = "x86_64")]
    X86_64,
    /// 64-bit ARM.
    #[serde(rename = "aarch64")]
    Aarch64,
}

impl Architecture {
    /// Returns the nix system a NixOS host builds for: the architecture on Linux.
    pub(crate) fn system(self) -> System {
        match self {
            Architecture::X86_64 => System::X86_64Linux,
            Architecture::Aarch64 => System::Aarch64Linux,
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
#[derive(Debug)]
pub(crate) struct Selected<'a> {
    pub(crate) root: Root,
    pub(crate) name: &'a RootName,
    pub(crate) carriers: &'a [UserName],
}

impl Declared {
    /// Returns every selection, with its root and its carriers, in placement order.
    pub(crate) fn selected(&self) -> impl Iterator<Item = Selected<'_>> {
        let carriers: &[UserName] = &self.users;
        let features = self.features.iter().map(move |name| Selected {
            root: Root::Features,
            name,
            carriers,
        });
        let settings = self.settings.iter().map(move |name| Selected {
            root: Root::Settings,
            name,
            carriers,
        });
        let users = self.users.iter().map(|user| Selected {
            root: Root::Users,
            name: &user.0,
            carriers: std::slice::from_ref(user),
        });
        features.chain(settings).chain(users)
    }

    /// Returns the names the host selects from `root`.
    pub(crate) fn names(&self, root: Root) -> Box<dyn Iterator<Item = &RootName> + '_> {
        match root {
            Root::Features => Box::new(self.features.iter()),
            Root::Settings => Box::new(self.settings.iter()),
            Root::Users => Box::new(self.users.iter().map(|user| &user.0)),
        }
    }
}

/// A host of the cluster: its declaration, its ids, and what it composes: the modules and packages
/// its selections name, the files they place, and the roles it holds with their settings.
///
/// [`Declaration::hosts`](crate::Declaration::hosts) returns every host by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub(crate) declared: Declared,
    pub(crate) id: Id<identity::Host>,
    pub(crate) services: BTreeMap<Role, Id<Service>>,
    pub(crate) modules: Vec<String>,
    pub(crate) packages: BTreeSet<String>,
    pub(crate) files: Vec<File>,
    pub(crate) roles: Roles,
}

impl Host {
    /// Returns where the host exists.
    #[must_use]
    pub fn location(&self) -> &Location {
        &self.declared.location
    }

    /// Returns the nix system the host builds for.
    #[must_use]
    pub fn system(&self) -> System {
        self.declared.architecture.system()
    }

    /// Returns the host's id.
    #[must_use]
    pub fn id(&self) -> Id<identity::Host> {
        self.id
    }

    /// Returns each role the host holds, with the id of the service that carries it out.
    pub fn services(&self) -> impl Iterator<Item = (Role, Id<Service>)> + '_ {
        self.services.iter().map(|(role, id)| (*role, *id))
    }

    /// Returns the `.nix` fragments its selections name, repository-relative, in placement order.
    #[must_use]
    pub fn modules(&self) -> &[String] {
        &self.modules
    }

    /// Returns the packages its `features/` selections name, each an attribute of nixpkgs.
    #[must_use]
    pub fn packages(&self) -> &BTreeSet<String> {
        &self.packages
    }

    /// Returns the files its selections place, in placement order.
    #[must_use]
    pub fn files(&self) -> &[File] {
        &self.files
    }

    /// Returns the users it carries.
    pub fn users(&self) -> impl Iterator<Item = &str> {
        self.declared.users.iter().map(UserName::as_str)
    }

    /// Returns the roles it holds, with their settings.
    #[must_use]
    pub fn roles(&self) -> &Roles {
        &self.roles
    }
}

/// A user a host declares: a selection into `users/`, under a selection name's grammar. The
/// superuser's files are placed by absolute path, so `root` is refused.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct UserName(RootName);

impl UserName {
    /// Returns the name as the declaration spells it.
    pub(crate) fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl TryFrom<String> for UserName {
    type Error = Error;

    fn try_from(text: String) -> Result<Self> {
        let name = RootName::try_from(text)?;
        if name.as_str() == ROOT {
            return Err(Error::value("a user name", ROOT));
        }
        Ok(UserName(name))
    }
}

impl fmt::Display for UserName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

/// Where a host exists: a machine whose disk belmont writes, or an instance under a provider.
///
/// A cloud location's fields are the provider's own, each carried as the string it renders to;
/// the provider's reader gives a field its type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    /// A machine whose disk belmont writes.
    Metal,
    /// An instance under a provider.
    Cloud {
        /// The provider that runs the instance.
        provider: Provider,
        /// The provider's own fields, each as the string it renders to.
        fields: BTreeMap<String, String>,
    },
}

/// The cloud providers belmont names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Provider {
    /// Google Cloud.
    Gcp,
}

/// The name the `cloud` key spells Google Cloud as.
const GCP: &str = "gcp";

/// The bare location of a machine belmont writes.
const METAL: &str = "metal";

/// The key that tags a cloud table and names its provider.
const CLOUD: &str = "cloud";

impl std::str::FromStr for Provider {
    type Err = Error;

    fn from_str(name: &str) -> Result<Self> {
        match name {
            GCP => Ok(Provider::Gcp),
            other => Err(Error::value("cloud `gcp`", other)),
        }
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Provider::Gcp => GCP,
        })
    }
}

impl Serialize for Location {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap as _;

        match self {
            Location::Metal => serializer.serialize_str(METAL),
            Location::Cloud { provider, fields } => {
                let mut map = serializer.serialize_map(Some(fields.len() + 1))?;
                map.serialize_entry(CLOUD, &provider.to_string())?;
                for (key, value) in fields {
                    map.serialize_entry(key, value)?;
                }
                map.end()
            }
        }
    }
}

/// One location field's value: a string, an integer or a boolean, each carried as the string the
/// provider's reader parses.
struct Field(String);

impl<'de> Deserialize<'de> for Field {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl serde::de::Visitor<'_> for Visitor {
            type Value = Field;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string, an integer or a boolean")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Field, E> {
                Ok(Field(value.to_owned()))
            }

            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Field, E> {
                Ok(Field(value.to_string()))
            }

            fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Field, E> {
                Ok(Field(value.to_string()))
            }

            fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Field, E> {
                Ok(Field(value.to_string()))
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

impl<'de> Deserialize<'de> for Location {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Location;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "\"{METAL}\" or a table tagged `{CLOUD}`")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Location, E> {
                if value == METAL {
                    return Ok(Location::Metal);
                }
                Err(E::custom(format!(
                    "expected the bare location \"{METAL}\" or a table tagged `{CLOUD}`, found \
                     \"{value}\""
                )))
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Location, M::Error> {
                let mut provider = None;
                let mut fields = BTreeMap::new();
                while let Some((key, Field(value))) = map.next_entry::<String, Field>()? {
                    if key == CLOUD {
                        provider = Some(value.parse().map_err(serde::de::Error::custom)?);
                    } else {
                        fields.insert(key, value);
                    }
                }
                let provider = provider.ok_or_else(|| {
                    serde::de::Error::custom(format!(
                        "expected `{CLOUD} = \"<provider>\"` in a location table, found none"
                    ))
                })?;
                Ok(Location::Cloud { provider, fields })
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A location field is written as the provider spells it and carried as the string its reader
    // parses.
    #[test]
    fn location_is_metal_or_a_tagged_table() {
        let read = |text: &str| {
            toml::from_str::<BTreeMap<String, Location>>(&format!("l = {text}"))
                .map(|mut table| table.remove("l").expect("the value"))
        };
        assert_eq!(read("\"metal\"").expect("metal"), Location::Metal);
        let cloud = read("{ cloud = \"gcp\", disk-gb = 40 }").expect("a cloud");
        let Location::Cloud { provider, fields } = &cloud else {
            panic!("parsed {cloud:?}")
        };
        assert_eq!(*provider, Provider::Gcp);
        assert_eq!(fields["disk-gb"], "40");
        for (bad, named) in [
            ("\"embedded\"", "metal"),
            ("{ zone = \"z\" }", "expected `cloud = \"<provider>\"`"),
            ("{ cloud = \"aws\" }", "gcp"),
            ("{ cloud = \"gcp\", zone = [\"a\"] }", "a string"),
        ] {
            let refusal = read(bad).expect_err(bad).to_string();
            assert!(refusal.contains(named), "{bad}: {refusal}");
        }
    }
}
