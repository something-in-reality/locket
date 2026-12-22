//! What each caller may call: its imports, each connected to a component.
//!
//! A component's world lists the interfaces it imports. The declaration connects each import to
//! the component that answers it, with the names it may be called with. There is no other
//! permission: an import that is not connected is refused, and so is a name that its connection
//! does not list.
//!
//! The kernel of the caller's host and the kernel of the target's host each ask
//! [`Connections::admits`] before the target sees the call. The target therefore checks nothing,
//! and a stand-in connected in its place is held to the same names.
//!
//! An interface whose calls are limited takes the limited name as the first argument of each of
//! its functions: the topic of `locket:database/write`, the name of `locket:key/derive`, the
//! authority of a request of `wasi:http/client`. An interface whose calls take no name is connected
//! for `*`, every call. One rule thus covers every interface.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::{Interface, Name, ParseError};

/// Who makes a call, as the kernel that delivers it has verified.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub enum Caller {
    /// A person, or a program with a key of its own that a person has declared.
    Person(Name),
    /// The system of a host: its NixOS or nix-darwin modules.
    Host(Name),
    /// A component on a host.
    Component {
        /// The component.
        component: Name,
        /// The host it runs on.
        host: Name,
    },
}

impl fmt::Display for Caller {
    /// Writes the caller, as `dyl`, `host:vm` or `edge@exeter`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Caller::Person(person) => write!(f, "{person}"),
            Caller::Host(host) => write!(f, "host:{host}"),
            Caller::Component { component, host } => write!(f, "{component}@{host}"),
        }
    }
}

/// The names a connected import may be called with: one name, or every name with a prefix.
///
/// It is written as the name, or as the prefix followed by `*`. `*` alone is every name.
///
/// # Examples
///
/// ```
/// use schema::connection::Names;
///
/// let notes: Names = "notes.*".parse()?;
/// assert!(notes.contain("notes.note.v1"));
/// assert!(!notes.contain("notesapp.note.v1"));
/// assert!("a*b".parse::<Names>().is_err());
/// # Ok::<(), schema::ParseError>(())
/// ```
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct Names(Cow<'static, str>);

impl Names {
    /// Every name.
    pub const ALL: Names = Names(Cow::Borrowed("*"));

    /// Returns whether `name` is one of the names.
    #[must_use]
    pub fn contain(&self, name: &str) -> bool {
        match self.0.strip_suffix('*') {
            Some(prefix) => name.starts_with(prefix),
            None => name == self.0,
        }
    }
}

impl fmt::Display for Names {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::str::FromStr for Names {
    type Err = ParseError;

    /// Parses a name, or a prefix followed by `*`.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] for empty text, or a `*` anywhere but at its end.
    fn from_str(text: &str) -> Result<Names, ParseError> {
        let name = text.strip_suffix('*').unwrap_or(text);
        if text.is_empty() || name.contains('*') {
            return Err(ParseError::new("a name, or a prefix then `*`", text));
        }
        Ok(Names(Cow::Owned(text.to_owned())))
    }
}

impl Schema for Names {
    const SCHEMA: &'static postcard_schema::schema::NamedType = String::SCHEMA;
}

/// The connections of one caller: for each interface it imports, each component that answers it,
/// with the names it may be called with there. One with no names admits no call.
///
/// Most imports have one component. A caller that chooses among several, as an account's provider
/// is chosen by its vendor, names the one it calls. A connection serves an import of the same
/// interface at any version that its own version serves ([`Interface::serves`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Connections(pub BTreeMap<Interface, BTreeMap<Name, Vec<Names>>>);

/// Why a call is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// The caller has no connection of the interface to the component.
    #[error("`{interface}` is not connected to `{target}`")]
    Unconnected {
        /// The interface called.
        interface: Interface,
        /// The component called.
        target: Name,
    },
    /// The connection does not list the name.
    #[error("`{interface}` is not connected to `{target}` for `{name}`")]
    Name {
        /// The interface called.
        interface: Interface,
        /// The component called.
        target: Name,
        /// The name it was called with.
        name: String,
    },
    /// The connection lists some names, and the call has none.
    #[error("`{interface}` is connected to `{target}` for some names alone, and the call has none")]
    Unnamed {
        /// The interface called.
        interface: Interface,
        /// The component called.
        target: Name,
    },
}

impl Connections {
    /// Connects `interface` to `target` for `names`, beside any connection it has.
    #[must_use]
    pub fn with(
        mut self,
        interface: Interface,
        target: Name,
        names: impl IntoIterator<Item = Names>,
    ) -> Connections {
        let targets = self.0.entry(interface).or_default();
        targets.entry(target).or_default().extend(names);
        self
    }

    /// Checks a call of `interface` to the component `target`, with `name` as its first argument
    /// if that is a string. A call without one needs the connection to be for every name.
    ///
    /// # Errors
    ///
    /// Returns [`Refused`] if the interface is not connected to the component, or is not
    /// connected to it for the name.
    pub fn admits(
        &self,
        interface: &Interface,
        target: &Name,
        name: Option<&str>,
    ) -> Result<(), Refused> {
        let connected = (self.0.iter())
            .filter(|(connected, _)| connected.serves(interface))
            .find_map(|(_, targets)| targets.get(target));
        let Some(names) = connected else {
            return Err(Refused::Unconnected {
                interface: interface.clone(),
                target: target.clone(),
            });
        };
        match name {
            Some(name) if names.iter().any(|names| names.contain(name)) => Ok(()),
            None if names.contains(&Names::ALL) => Ok(()),
            Some(name) => Err(Refused::Name {
                interface: interface.clone(),
                target: target.clone(),
                name: name.to_owned(),
            }),
            None => Err(Refused::Unnamed {
                interface: interface.clone(),
                target: target.clone(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const WRITE: Interface = Interface::from_static("acme:store/write@3.0.0");
    const READ: Interface = Interface::from_static("acme:store/read@3.0.0");
    const DATABASE: Name = Name::from_static("database");
    const STAND_IN: Name = Name::from_static("recorded");

    /// Returns the connections of an app that writes its own topics to `target`.
    fn notes(target: Name) -> Connections {
        Connections::default().with(WRITE, target, ["notes.*".parse().expect("names")])
    }

    #[test]
    fn a_call_is_admitted_only_as_connected() {
        let notes = notes(DATABASE);
        let refused = |interface: Interface, target: Name, name| {
            let refused = notes.admits(&interface, &target, Some(name));
            refused.expect_err("refused").to_string()
        };
        assert_eq!(
            notes.admits(&WRITE, &DATABASE, Some("notes.note.v1")),
            Ok(())
        );
        assert_eq!(
            refused(WRITE, DATABASE, "locket.switch.v5"),
            "`acme:store/write@3.0.0` is not connected to `database` for `locket.switch.v5`"
        );
        assert_eq!(
            refused(WRITE, STAND_IN, "notes.note.v1"),
            "`acme:store/write@3.0.0` is not connected to `recorded`"
        );
        assert_eq!(
            refused(READ, DATABASE, "notes.note.v1"),
            "`acme:store/read@3.0.0` is not connected to `database`"
        );
    }

    #[test]
    fn a_call_with_no_name_is_admitted_only_by_a_connection_for_every_name() {
        let connected = |names: &[&str]| {
            let names = names.iter().map(|names| names.parse().expect("names"));
            let connections = Connections::default().with(READ, DATABASE, names);
            let named = connections.admits(&READ, &DATABASE, Some("notes.note.v1"));
            let unnamed = connections.admits(&READ, &DATABASE, None);
            [named.is_ok(), unnamed.is_ok()]
        };
        assert_eq!(connected(&["*"]), [true, true]);
        assert_eq!(connected(&["notes.*"]), [true, false]);
        assert_eq!(connected(&[]), [false, false]);
    }

    #[test]
    fn a_stand_in_is_held_to_the_names_of_what_it_replaces() {
        let (live, tried) = (notes(DATABASE), notes(STAND_IN));
        for name in ["notes.note.v1", "locket.switch.v5", ""] {
            assert_eq!(
                live.admits(&WRITE, &DATABASE, Some(name)).is_ok(),
                tried.admits(&WRITE, &STAND_IN, Some(name)).is_ok(),
            );
        }
    }

    #[test]
    fn a_connection_serves_an_earlier_minor_version_of_its_interface() {
        let at = Interface::from_static("acme:store/read@3.1.0");
        let later = Connections::default().with(at, DATABASE, [Names::ALL]);
        assert_eq!(
            later.admits(&READ, &DATABASE, Some("notes.note.v1")),
            Ok(())
        );
    }

    proptest! {
        #[test]
        fn names_are_read_as_written(text in "[a-z.]{0,8}\\*?") {
            if let Ok(names) = text.parse::<Names>() {
                prop_assert_eq!(names.to_string(), text);
            }
        }

        #[test]
        fn a_prefix_contains_exactly_the_names_that_start_with_it(
            prefix in "[a-c]{0,3}", name in "[a-c]{0,5}",
        ) {
            let names: Names = format!("{prefix}*").parse().expect("names");
            prop_assert_eq!(names.contain(&name), name.starts_with(&prefix));
        }
    }
}
