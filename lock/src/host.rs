//! A host as the lock states it: where it exists, what it builds for, what it
//! selects from the three roots, and its card. `location` is the one grammar
//! that departs serde's defaults: a bare `"metal"` or the provider's own
//! table, tagged by `cloud`.

use std::collections::BTreeMap;
use std::fmt;

use identity::EndpointId;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::tree::{Root, RootName};

/// The superuser: the owner of an absolute placement, and the name
/// [`UserName`] refuses.
pub(crate) const ROOT: &str = "root";

/// A user a host declares: a selection into `users/`, held to the same grammar
/// as [`RootName`] and refusing `root`.
///
/// Root-owned files are placed by absolute path, so the superuser is not a user
/// anywhere the type reaches.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct UserName(RootName);

impl UserName {
    /// Returns the user's name as the declaration spells it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl TryFrom<String> for UserName {
    type Error = Error;

    /// # Errors
    ///
    /// [`Error::Value`] when the name is no selection name, or is `root`.
    fn try_from(s: String) -> Result<Self> {
        let name = RootName::try_from(s)?;
        if name.as_str() == ROOT {
            return Err(Error::Value {
                expected: "a user name",
                found: ROOT.to_owned(),
            });
        }
        Ok(UserName(name))
    }
}

impl std::str::FromStr for UserName {
    type Err = Error;

    /// # Errors
    ///
    /// [`Error::Value`] when the name is no selection name, or is `root`.
    fn from_str(s: &str) -> Result<Self> {
        UserName::try_from(s.to_owned())
    }
}

impl fmt::Display for UserName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `pad`, not `write_str`, so width and alignment flags apply.
        f.pad(self.as_str())
    }
}

// `Ord` orders as the inner `str`, so a `BTreeMap<UserName, _>` can be
// indexed by `&str` without allocating.
impl std::borrow::Borrow<str> for UserName {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

/// Borrows the selection name a user is: what indexes the lock's `users`
/// table.
impl AsRef<RootName> for UserName {
    fn as_ref(&self) -> &RootName {
        &self.0
    }
}

/// One of a host's selections, resolved onto it: the root that names it, its
/// name, and the users that carry its home placements.
///
/// A `users/` selection is carried by its own user alone, and every other by
/// every user the host declares.
#[derive(Debug)]
pub(crate) struct Selected<'a> {
    pub(crate) root: Root,
    pub(crate) name: &'a RootName,
    pub(crate) carriers: &'a [UserName],
}

/// Selections from the three roots: the shape a declared host and a locked host
/// share.
///
/// An implementation states its three fields; the iteration over them is
/// written once here.
pub(crate) trait Selects {
    /// Returns the names selected from `features/`.
    fn features(&self) -> &[RootName];
    /// Returns the names selected from `settings/`.
    fn settings(&self) -> &[RootName];
    /// Returns the users the host declares.
    fn users(&self) -> &[UserName];

    /// Returns every selection, each with the root that names it and the users
    /// that carry it, in placement order.
    fn selected(&self) -> impl Iterator<Item = Selected<'_>> {
        Root::ALL.into_iter().flat_map(move |root| {
            let (plain, own): (&[RootName], &[UserName]) = match root {
                Root::Features => (self.features(), &[]),
                Root::Settings => (self.settings(), &[]),
                Root::Users => (&[], self.users()),
            };
            let carriers = self.users();
            plain
                .iter()
                .map(move |name| Selected {
                    root,
                    name,
                    carriers,
                })
                .chain(own.iter().map(move |user| Selected {
                    root,
                    name: user.as_ref(),
                    carriers: std::slice::from_ref(user),
                }))
        })
    }

    /// Returns the names selected from `root`.
    fn names(&self, root: Root) -> impl Iterator<Item = &RootName> {
        self.selected()
            .filter(move |selected| selected.root == root)
            .map(|selected| selected.name)
    }
}

/// A host as the lock states it: where it is, what it builds for, what it
/// selects, and its card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    /// Where the host exists.
    pub location: Location,
    /// The nix system, derived from the declared architecture.
    ///
    /// nix consumes the system and the manifest never writes one down.
    pub system: String,
    /// The names the host selects from `features/`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<RootName>,
    /// The names the host selects from `settings/`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<RootName>,
    /// The users on the host. Each carries a persisted home, which the spec
    /// derives from this list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub users: Vec<UserName>,
    /// The host's card: its endpoint id, minted from the cluster seed.
    pub identity: EndpointId,
}

impl Selects for Host {
    fn features(&self) -> &[RootName] {
        &self.features
    }

    fn settings(&self) -> &[RootName] {
        &self.settings
    }

    fn users(&self) -> &[UserName] {
        &self.users
    }
}

/// Where a host exists: a machine whose disk belmont writes, or an instance
/// under a named provider.
///
/// A cloud location's fields are the provider's own, each carried as the string
/// it renders to; the provider's reader is what gives a key its type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    /// A machine whose disk belmont writes.
    Metal,
    /// An instance under a named provider.
    Cloud {
        /// The provider that runs the instance.
        provider: Provider,
        /// The provider's own keys, each carried as the string it renders to.
        fields: BTreeMap<String, String>,
    },
}

/// The cloud providers belmont names. A location naming any other provider is
/// refused at the parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Provider {
    /// Google Cloud.
    Gcp,
}

/// The name each provider's `cloud` key carries: the wire spelling.
const GCP: &str = "gcp";

impl std::str::FromStr for Provider {
    type Err = Error;

    /// # Errors
    ///
    /// [`Error::Value`] when the name is no provider belmont names.
    fn from_str(name: &str) -> Result<Self> {
        match name {
            GCP => Ok(Provider::Gcp),
            other => Err(Error::Value {
                expected: "cloud `gcp`",
                found: other.to_owned(),
            }),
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

const METAL: &str = "metal";
/// The key that tags a cloud table, and names the provider.
const CLOUD: &str = "cloud";

impl Serialize for Location {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Location::Metal => s.serialize_str(METAL),
            Location::Cloud { provider, fields } => {
                use serde::ser::SerializeMap;
                let mut map = s.serialize_map(Some(fields.len() + 1))?;
                map.serialize_entry(CLOUD, &provider.to_string())?;
                for (k, v) in fields {
                    map.serialize_entry(k, v)?;
                }
                map.end()
            }
        }
    }
}

/// One location field's value: a string, an integer or a boolean, each carried
/// as the string the provider's reader parses.
///
/// A location is flat, so a nested array or table is refused at the parse.
#[derive(Debug)]
struct Value(String);

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct ValueVisitor;

        impl serde::de::Visitor<'_> for ValueVisitor {
            // `self::` separates serde's associated type from this module's
            // struct; unqualified, the line reads as a cycle.
            #[allow(unused_qualifications)]
            type Value = self::Value;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "a string, an integer or a boolean")
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Value, E> {
                Ok(Value(v.to_string()))
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Value, E> {
                Ok(Value(v.to_string()))
            }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Value, E> {
                Ok(Value(v.to_string()))
            }
            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Value, E> {
                Ok(Value(v.to_string()))
            }
        }

        d.deserialize_any(ValueVisitor)
    }
}

impl<'de> Deserialize<'de> for Location {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct LocationVisitor;

        impl<'de> serde::de::Visitor<'de> for LocationVisitor {
            type Value = Location;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "\"{METAL}\" or a table tagged `{CLOUD}`")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Location, E> {
                if value == METAL {
                    return Ok(Location::Metal);
                }
                Err(E::custom(format!(
                    "expected the bare location \"{METAL}\" or a table tagged `{CLOUD}`, \
                     found \"{value}\""
                )))
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Location, M::Error> {
                let mut provider = None;
                let mut fields = BTreeMap::new();
                while let Some((key, Value(value))) = map.next_entry::<String, Value>()? {
                    if key == CLOUD {
                        provider = Some(value.parse().map_err(serde::de::Error::custom)?);
                    } else {
                        fields.insert(key, value);
                    }
                }
                let provider = provider.ok_or_else(|| {
                    serde::de::Error::custom(format!(
                        "expected `{CLOUD} = \"<provider>\"` in a location table, found \
                         none"
                    ))
                })?;
                Ok(Location::Cloud { provider, fields })
            }
        }

        d.deserialize_any(LocationVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value;

    // A size is written as a size, because the grammar is the provider's, and
    // carried as the string its reader parses.
    #[test]
    fn location_is_metal_or_a_tagged_table() {
        let read = |text: &str| {
            toml::from_str::<BTreeMap<String, Location>>(&format!("l = {text}"))
                .map(|mut table| table.remove("l").expect("the value"))
        };
        assert_eq!(read("\"metal\"").unwrap(), Location::Metal);

        let cloud = read("{ cloud = \"gcp\", disk-gb = 40 }").unwrap();
        let Location::Cloud { provider, fields } = &cloud else {
            panic!("parsed {cloud:?}")
        };
        assert_eq!(*provider, Provider::Gcp);
        assert_eq!(fields["disk-gb"], "40");
        let rendered = value(&cloud).unwrap();
        assert_eq!(rendered, "{ cloud = \"gcp\", disk-gb = \"40\" }");
        assert_eq!(read(&rendered).unwrap(), cloud);

        for (bad, named) in [
            ("\"embedded\"", "metal"),
            ("{ zone = \"z\" }", "expected `cloud = \"<provider>\"`"),
            ("{ cloud = \"aws\" }", "gcp"),
            ("{ cloud = \"gcp\", zone = [\"a\"] }", "a string"),
        ] {
            let err = read(bad).unwrap_err().to_string();
            assert!(err.contains(named), "{bad}: {err}");
        }
    }
}
