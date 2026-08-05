//! A host as the lock states it: where it exists, what it builds for, what it
//! selects from the three roots, and its card. `location` is the one grammar
//! that departs serde's defaults — a bare `"metal"` or the provider's own
//! table, tagged by `cloud`.

use std::collections::BTreeMap;
use std::fmt;

use identity::EndpointId;
use serde::{Deserialize, Serialize};

use crate::tree::{self, Root, RootName};

/// The superuser: the owner of an absolute placement, and the one `users`
/// entry that carries no home of its own.
pub(crate) const ROOT: &str = "root";

/// A host as the lock states it: where it is, what it builds for, what it
/// selects, and its card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub location: Location,
    /// The nix double, derived from the declared architecture — nix consumes
    /// the double and the manifest never writes one down.
    pub system: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<RootName>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<RootName>,
    /// The non-root users on the host. Each carries a persisted home, which
    /// the spec derives from this list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub users: Vec<RootName>,
    /// The host's card: its endpoint id, minted from the cluster seed.
    pub identity: EndpointId,
}

impl Host {
    /// What the host selects, each name with the root it comes from.
    pub fn selected(&self) -> impl Iterator<Item = (Root, &RootName)> {
        tree::selected(&self.features, &self.settings, &self.users)
    }

    /// Whether the host carries a non-root user — the principal a `~`
    /// placement outside `users/` belongs to.
    pub fn carries_a_user(&self) -> bool {
        carries_a_user(&self.users)
    }
}

/// Whether a `users` list names a principal a `~` placement outside `users/`
/// belongs to. The declaration and the lock both hold such a list.
pub(crate) fn carries_a_user(users: &[RootName]) -> bool {
    users.iter().any(|user| user.as_str() != ROOT)
}

/// Where a host exists: a machine whose disk belmont writes, or an instance
/// under a named provider. A cloud location's fields are the provider's own,
/// each carried as the string it renders to; the provider's reader is what
/// gives a key its type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    Metal,
    Cloud {
        provider: Provider,
        fields: BTreeMap<String, String>,
    },
}

/// The cloud providers belmont names. A location naming any other provider is
/// refused at the parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Provider {
    Gcp,
}

/// The name each provider's `cloud` key carries — the wire spelling.
const GCP: &str = "gcp";

impl std::str::FromStr for Provider {
    type Err = anyhow::Error;

    fn from_str(name: &str) -> anyhow::Result<Self> {
        match name {
            GCP => Ok(Provider::Gcp),
            other => anyhow::bail!(
                "a location names cloud `{other}`; `{GCP}` is the one provider belmont names — \
                 fix the location in cluster.toml, then run palm lock"
            ),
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
/// as the string the provider's reader parses. A location is flat, so a nested
/// array or table is refused at the parse.
struct Value(String);

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct ValueVisitor;

        impl serde::de::Visitor<'_> for ValueVisitor {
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
                    "location = \"{value}\"; the one bare location is \"{METAL}\" and a cloud \
                     host is a table tagged `{CLOUD}` — fix the location in cluster.toml, then \
                     run palm lock"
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
                        "a location table names no `{CLOUD}`; a cloud host tags its table \
                         `{CLOUD} = \"<provider>\"` — fix cluster.toml, then run palm lock"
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

    /// A location is `"metal"` or the provider's own table, tagged by `cloud`:
    /// a size is written as a size, because the grammar is the provider's, and
    /// carried as the string its reader parses. Anything else is refused where
    /// it is written.
    #[test]
    fn a_location_is_metal_or_a_tagged_table() {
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
            ("{ zone = \"z\" }", "names no `cloud`"),
            ("{ cloud = \"aws\" }", "gcp"),
            ("{ cloud = \"gcp\", zone = [\"a\"] }", "a string"),
        ] {
            let err = read(bad).unwrap_err().to_string();
            assert!(err.contains(named), "{bad}: {err}");
        }
    }
}
