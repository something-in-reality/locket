//! `locket.resource.v2`: each resource that a controller makes, such as a DNS record, a machine, a build
//! or a host's system.
//!
//! A controller has places, such as a zone or a project, and in each place resources, by name. A
//! resource's newest event says how it was last found and what is done about it; a resource that is gone
//! has none. The newest event of the controller itself, whose key has no resource, says how far it is:
//! [`Stage::Settled`] once it finds everything that the declaration of its serial says.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(any(test, feature = "test-utils"))]
use serde_json::json;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::{Event, Name, ParseError, TopicName, known};

/// A resource of a controller, or the controller itself.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Key {
    pub host: Name,
    pub controller: Name,
    /// `None` for the controller itself.
    pub resource: Option<At>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct At {
    /// Such as `example.org`, or a host's name.
    #[cfg_attr(
        any(test, feature = "test-utils"),
        proptest(regex = "[a-z0-9][a-z0-9.-]{0,15}")
    )]
    pub place: String,
    /// Its kind and name, such as `record www.example.org A`.
    #[cfg_attr(
        any(test, feature = "test-utils"),
        proptest(regex = "[a-z]{1,8} [ -~]{1,15}")
    )]
    pub name: String,
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.host, self.controller)?;
        match &self.resource {
            Some(At { place, name }) => write!(f, "/{place}/{name}"),
            None => Ok(()),
        }
    }
}

impl FromStr for Key {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Key, ParseError> {
        let invalid = || ParseError::new("resource: `<host>/<controller>[/<place>/<name>]`", text);
        let mut parts = text.splitn(4, '/');
        let mut name = || {
            let part = parts.next().ok_or_else(invalid)?;
            (part.parse::<Name>()).map_err(|error| invalid().with_source(error))
        };
        let (host, controller) = (name()?, name()?);
        let resource = match (parts.next(), parts.next()) {
            (None, _) => None,
            (Some(place), Some(name)) if !place.is_empty() && !name.is_empty() => Some(At {
                place: place.to_owned(),
                name: name.to_owned(),
            }),
            _ => return Err(invalid()),
        };
        Ok(Key {
            host,
            controller,
            resource,
        })
    }
}

/// How a controller found a resource, and what it does about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Resource {
    pub key: Key,
    pub serial: u64,
    /// `None` where it does not exist.
    #[cfg_attr(any(test, feature = "test-utils"), proptest(strategy = "json()"))]
    #[serde(default, deserialize_with = "known::some")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub found: Option<Value>,
    pub stage: Stage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
#[serde(tag = "is", rename_all = "kebab-case")]
pub enum Stage {
    Settled,
    Making {
        change: Change,
    },
    Failing {
        change: Change,
        why: String,
    },
    /// The same change is not made again for this serial.
    Refused {
        change: Change,
        why: String,
    },
    /// One of a later release, that this one does not know.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Change {
    /// `None` where it does not exist.
    #[cfg_attr(any(test, feature = "test-utils"), proptest(strategy = "json()"))]
    #[serde(default, deserialize_with = "known::some")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<Value>,
    /// `None` where it is deleted.
    #[cfg_attr(any(test, feature = "test-utils"), proptest(strategy = "json()"))]
    #[serde(default, deserialize_with = "known::some")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<Value>,
    /// What is deleted with the resource and cannot be made again, such as `everything on its disk`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loses: Option<String>,
    /// Why a host restarts for it, such as `its kernel changes`: the one that a resource `machine <host>`
    /// is the machine of, or else the controller's own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restarts: Option<String>,
}

/// A state, or none.
#[cfg(any(test, feature = "test-utils"))]
fn json() -> impl proptest::strategy::Strategy<Value = Option<Value>> {
    use proptest::prelude::{Just, prop_oneof};

    prop_oneof![
        Just(None),
        Just(Some(Value::Null)),
        Just(Some(json!({ "content": ["192.0.2.1"], "ttl": 60 }))),
    ]
}

impl Change {
    #[must_use]
    pub fn loss(&self) -> String {
        match &self.loses {
            None => String::new(),
            Some(loses) => format!(", and {loses}"),
        }
    }
}

impl Stage {
    #[must_use]
    pub fn change(&self) -> Option<&Change> {
        match self {
            Stage::Settled | Stage::Unknown => None,
            Stage::Making { change }
            | Stage::Failing { change, .. }
            | Stage::Refused { change, .. } => Some(change),
        }
    }
}

impl Event for Resource {
    const TOPIC: TopicName = TopicName::from_static("locket.resource.v2");
    type Key = Key;

    fn key(&self) -> Option<Key> {
        Some(self.key.clone())
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn a_key_parses_as_it_is_written(key: Key) {
            prop_assert_eq!(key.to_string().parse::<Key>().ok(), Some(key));
        }
    }

    #[test]
    fn a_resource_whose_name_has_a_slash_is_still_one_resource() {
        let key: Key = "laptop/github/acme/ruleset site/main"
            .parse()
            .expect("a key");
        let at = key.resource.expect("a resource");
        assert_eq!(
            (at.place.as_str(), at.name.as_str()),
            ("acme", "ruleset site/main")
        );
        for refused in [
            "",
            "laptop",
            "laptop/github/acme",
            "laptop/github/acme/",
            "Laptop/github",
        ] {
            assert!(refused.parse::<Key>().is_err(), "{refused}");
        }
    }
}
