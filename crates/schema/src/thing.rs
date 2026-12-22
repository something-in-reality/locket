//! `locket.thing.v1`: each thing that a maker makes, as an event: a DNS record, a repository, a
//! machine, a build, a host's system.
//!
//! A maker is a component that makes what the declaration says exists. It has *places*, such as a
//! zone or a project, and in each place *things*, by name. The newest event of a thing says how the
//! maker last found it, and what it is doing about it ([`Stage`]). A thing that is gone has no
//! newest event. The newest event of the maker itself, whose key has no thing, says how far it is
//! with a declaration: [`Stage::Settled`] once everything the declaration of its serial says is
//! found.
//!
//! What is found and what is wanted are JSON, which only the maker of a thing reads. [`Thing`]'s
//! `Display` writes one as a line of a plan.
//!
//! [`Look`], of `locket:maker/look`, asks a maker what it finds now for a declaration that is not
//! deployed.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Event, Name, ParseError, TopicName};

include!(concat!(env!("OUT_DIR"), "/maker/look.rs"));

/// What an event of the topic is about: a thing at a place of a maker, or the maker itself.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Key {
    /// The host that the maker runs on.
    pub host: Name,
    /// The maker, a component.
    pub maker: Name,
    /// The thing, or `None` for the maker itself.
    pub thing: Option<At>,
}

/// A thing, by its place and its name there.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct At {
    /// The place, such as `example.org` or a host's name. It contains no `/`.
    #[cfg_attr(
        any(test, feature = "test-utils"),
        proptest(regex = "[a-z0-9][a-z0-9.-]{0,15}")
    )]
    pub place: String,
    /// The thing's kind and name, such as `record www.example.org A`.
    #[cfg_attr(
        any(test, feature = "test-utils"),
        proptest(regex = "[a-z]{1,8} [ -~]{1,15}")
    )]
    pub name: String,
}

impl fmt::Display for Key {
    /// Writes `<host>/<maker>`, and `/<place>/<name>` for a thing.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.host, self.maker)?;
        match &self.thing {
            Some(At { place, name }) => write!(f, "/{place}/{name}"),
            None => Ok(()),
        }
    }
}

impl FromStr for Key {
    type Err = ParseError;

    /// Parses a key as [`Display`](fmt::Display) writes it.
    fn from_str(text: &str) -> Result<Key, ParseError> {
        let invalid = || ParseError::new("thing: `<host>/<maker>[/<place>/<name>]`", text);
        let mut parts = text.splitn(4, '/');
        let mut name = || {
            let part = parts.next().ok_or_else(invalid)?;
            (part.parse::<Name>()).map_err(|error| invalid().with_source(error))
        };
        let (host, maker) = (name()?, name()?);
        let thing = match (parts.next(), parts.next()) {
            (None, _) => None,
            (Some(place), Some(name)) if !place.is_empty() && !name.is_empty() => Some(At {
                place: place.to_owned(),
                name: name.to_owned(),
            }),
            _ => return Err(invalid()),
        };
        Ok(Key { host, maker, thing })
    }
}

/// How a maker found a thing, and what it is doing about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Thing {
    /// Which thing.
    pub key: Key,
    /// The serial of the declaration that the maker followed.
    pub serial: u64,
    /// The thing as it was last found, as JSON, or `None` where it does not exist.
    pub found: Option<String>,
    /// The facts about the thing that others need and that only its place knows, by name, such as the
    /// address that a vendor gave a machine. None is a secret.
    pub outputs: BTreeMap<String, String>,
    /// Whose the thing is.
    pub whose: Whose,
    /// What the maker is doing about it.
    pub stage: Stage,
}

/// Whose a thing is, which decides whether a maker may change it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub enum Whose {
    /// The locket's: it made the thing, or a declaration wanted it where nothing says who did.
    Ours,
    /// Someone else's. A maker never changes it, and refuses to where a declaration wants it.
    Theirs,
    /// Nothing says who made it, and no declaration has wanted it. A maker never changes it, and it
    /// is the locket's once a declaration does.
    Unmarked,
}

/// What a maker is doing about a thing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub enum Stage {
    /// Nothing: the thing is as declared, or no concern of the declaration's.
    Settled,
    /// It makes the change.
    Making(Change),
    /// The change failed for now, for this reason, and is made again after a wait.
    Failing(Change, String),
    /// The change is refused, for this reason, and the same change is not made again for this serial.
    Refused(Change, String),
}

/// What a thing becomes. One that is created is `from` nothing, and one that is deleted becomes
/// nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Change {
    /// What was found of what the declaration configures, as JSON.
    pub from: Option<String>,
    /// What the declaration configures, as JSON.
    pub to: Option<String>,
    /// Whether the thing is deleted and created again.
    pub replaces: bool,
    /// What is deleted with the thing and cannot be made again, such as `everything on its disk`.
    pub loses: Option<String>,
}

impl Change {
    /// Returns what a line that shows the change ends with: what is deleted with the thing, if
    /// anything is.
    #[must_use]
    pub fn loss(&self) -> String {
        match (&self.loses, &self.to) {
            (None, _) => String::new(),
            (Some(loses), None) => format!(", and {loses}"),
            (Some(loses), Some(_)) => format!(", which deletes {loses}"),
        }
    }
}

impl Stage {
    /// Returns the change that the maker makes, retries or refused, if there is one.
    #[must_use]
    pub fn change(&self) -> Option<&Change> {
        match self {
            Stage::Settled => None,
            Stage::Making(change) | Stage::Failing(change, _) | Stage::Refused(change, _) => {
                Some(change)
            }
        }
    }
}

impl Event for Thing {
    const TOPIC: TopicName = TopicName::from_static("locket.thing.v1");
    type Key = Key;

    fn key(&self) -> Key {
        self.key.clone()
    }
}

impl fmt::Display for Change {
    /// Writes `+` and what is created, `-` and what is deleted, `~` and what changes in place, or
    /// `±` and what is deleted and created again, then what is lost with it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.replaces { '±' } else { '~' };
        match (&self.from, &self.to) {
            (Some(from), Some(to)) => write!(f, "{sign} {from} -> {to}")?,
            (None, Some(to)) => write!(f, "+ {to}")?,
            (Some(from), None) => write!(f, "- {from}")?,
            (None, None) => f.write_str("-")?,
        }
        f.write_str(&self.loss())
    }
}

impl fmt::Display for Thing {
    /// Writes the thing's name, or its maker's, then the change that is made or refused, with why
    /// it failed.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.key.thing {
            Some(at) => f.write_str(&at.name)?,
            None => write!(f, "{}@{}", self.key.maker, self.key.host)?,
        }
        match &self.stage {
            Stage::Settled => Ok(()),
            Stage::Making(change) => write!(f, " {change}"),
            Stage::Failing(change, reason) | Stage::Refused(change, reason) => {
                write!(f, " {change}: {reason}")
            }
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
            Thing 2e2a0d9b3f273a2e
        "#]]
        .assert_eq(&schemas!(Thing));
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
        let replaces = Change {
            to: Some("another".to_owned()),
            replaces: true,
            ..deletes
        };
        assert_eq!(
            replaces.to_string(),
            "± vm -> another, which deletes everything on its disk"
        );
    }

    #[test]
    fn a_thing_whose_name_has_a_slash_is_still_one_thing() {
        let key: Key = "laptop/github/acme/ruleset site/main"
            .parse()
            .expect("a key");
        let at = key.thing.expect("a thing");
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
