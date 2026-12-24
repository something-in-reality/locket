//! `locket.resource.v1`: each resource that a controller makes, such as a DNS record, a machine, a build
//! or a host's system.
//!
//! A controller has places, such as a zone or a project, and in each place resources, by name. A
//! resource's newest event says how it was last found and what is done about it; a resource that is gone
//! has none. The newest event of the controller itself, whose key has no resource, says how far it is:
//! [`Stage::Settled`] once it finds everything that the declaration of its serial says.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Event, Name, ParseError, TopicName};

include!(concat!(env!("OUT_DIR"), "/controller/look.rs"));

/// A resource of a controller, or the controller itself.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Key {
    pub host: Name,
    pub controller: Name,
    /// `None` for the controller itself.
    pub resource: Option<At>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Resource {
    pub key: Key,
    pub serial: u64,
    /// As JSON, or `None` where it does not exist.
    pub found: Option<String>,
    /// What others need of the resource and only its place knows, such as the address of a machine.
    pub outputs: BTreeMap<String, String>,
    pub whose: Whose,
    pub stage: Stage,
}

/// Whose a resource is, which decides whether a controller may change it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub enum Whose {
    Ours,
    /// The locket never changes it.
    Theirs,
    /// Nothing says who made it, and no declaration has wanted it.
    Unmarked,
}

/// Why a controller, asked what it would do, does not know all of it, where nothing else fails.
pub const SILENT: &str = "the database does not answer, and only it says what was made before";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub enum Stage {
    Settled,
    Making(Change),
    Failing(Change, String),
    /// The same change is not made again for this serial.
    Refused(Change, String),
    /// The declaration no longer has its place, so the resource is left as it is. What goes on of it,
    /// if anything does, such as `keeps running, and costs`.
    Left(Option<String>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Change {
    /// As JSON.
    pub from: Option<String>,
    /// As JSON.
    pub to: Option<String>,
    /// What is deleted with the resource and cannot be made again, such as `everything on its disk`.
    pub loses: Option<String>,
    /// Why a host restarts for it, such as `its kernel changes`: the one that a resource `machine <host>`
    /// is the machine of, or else the controller's own.
    pub restarts: Option<String>,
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
            Stage::Settled | Stage::Left(_) => None,
            Stage::Making(change) | Stage::Failing(change, _) | Stage::Refused(change, _) => {
                Some(change)
            }
        }
    }
}

impl Event for Resource {
    const TOPIC: TopicName = TopicName::from_static("locket.resource.v1");
    type Key = Key;

    fn key(&self) -> Key {
        self.key.clone()
    }
}

impl fmt::Display for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.from, &self.to) {
            (Some(from), Some(to)) => write!(f, "~ {from} -> {to}")?,
            (None, Some(to)) => write!(f, "+ {to}")?,
            (Some(from), None) => write!(f, "- {from}")?,
            (None, None) => f.write_str("-")?,
        }
        f.write_str(&self.loss())
    }
}

impl fmt::Display for Resource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.key.resource {
            Some(at) => f.write_str(&at.name)?,
            None => write!(f, "{}@{}", self.key.controller, self.key.host)?,
        }
        match &self.stage {
            Stage::Settled => Ok(()),
            Stage::Making(change) => write!(f, " {change}"),
            Stage::Failing(change, reason) | Stage::Refused(change, reason) => {
                write!(f, " {change}: {reason}")
            }
            Stage::Left(_) => f.write_str(" is left as it is"),
        }
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn schemas() {
        expect![[r#"
            Resource aaea5641ce692f41
        "#]]
        .assert_eq(&schemas!(Resource));
    }

    proptest! {
        #[test]
        fn a_key_parses_as_it_is_written(key: Key) {
            prop_assert_eq!(key.to_string().parse::<Key>().ok(), Some(key));
        }
    }

    #[test]
    fn a_change_that_loses_something_says_what() {
        let deletes = Change {
            from: Some("vm".to_owned()),
            loses: Some("everything on its disk".to_owned()),
            ..Change::default()
        };
        assert_eq!(deletes.to_string(), "- vm, and everything on its disk");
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
