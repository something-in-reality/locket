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
//! its functions, such as the topic of `locket:database/write` and the name of
//! `locket:key/derive`. Three of WASI's have a name of another kind: `wasi:http/client` the
//! [`authority`] of the request, `wasi:filesystem/preopens` the directory ([`STATE`] or [`ROOT`]),
//! and `wasi:sockets` none. An interface whose calls take no name is connected for `*`, every
//! call. One rule thus covers every interface.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use http::uri::Authority;
use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::{Interface, Name, ParseError, UserName};

/// The name of `wasi:filesystem/preopens` for the component's own directory, which its host
/// persists.
pub const STATE: &str = "/state";

/// The name of `wasi:filesystem/preopens` for every file of the host.
pub const ROOT: &str = "/";

/// Returns the name of a request over `https` to `authority`, as a connection of
/// `wasi:http/client` lists it: its host in lowercase, then its port unless that is 443.
///
/// # Examples
///
/// ```
/// use schema::connection::authority;
///
/// assert_eq!(authority(&"API.example.org:443".parse()?), "api.example.org");
/// assert_eq!(authority(&"api.example.org:8443".parse()?), "api.example.org:8443");
/// # Ok::<(), http::uri::InvalidUri>(())
/// ```
#[must_use]
pub fn authority(authority: &Authority) -> String {
    let host = authority.host().to_ascii_lowercase();
    match authority.port_u16() {
        None | Some(443) => host,
        Some(port) => format!("{host}:{port}"),
    }
}

/// Who makes a call, as the kernel that delivers it has verified: the host that vouches for the
/// caller is the one whose key the call arrived under.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub enum Caller {
    /// A component on a host.
    Component {
        /// The component.
        component: Name,
        /// The host it runs on.
        host: Name,
    },
    /// A user on a host: whatever runs as that user there. `root` is the host's own system.
    User {
        /// The user.
        user: UserName,
        /// The host.
        host: Name,
    },
}

impl fmt::Display for Caller {
    /// Writes the caller, as `edge@exeter` or `dyl@laptop`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Caller::Component { component, host } => write!(f, "{component}@{host}"),
            Caller::User { user, host } => write!(f, "{user}@{host}"),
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

    /// Returns whether each name that `others` contain is one of the names.
    #[must_use]
    pub fn cover(&self, others: &Names) -> bool {
        match (self.0.strip_suffix('*'), others.0.strip_suffix('*')) {
            (Some(prefix), Some(others)) => others.starts_with(prefix),
            (None, Some(_)) => false,
            (_, None) => self.contain(&others.0),
        }
    }

    /// Returns the one name, or `None` for the names with a prefix.
    #[must_use]
    pub fn one(&self) -> Option<&str> {
        (!self.0.ends_with('*')).then_some(&*self.0)
    }

    /// Returns `name` as the names that are it alone.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] for an empty name, or one with a `*`.
    pub fn only(name: &str) -> Result<Names, ParseError> {
        match name.parse::<Names>() {
            Ok(names) if names.one().is_some() => Ok(names),
            _ => Err(ParseError::new("a name without `*`", name)),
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
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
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

    /// Returns each component to which `interface` is connected, with the names.
    fn connected(&self, interface: &Interface) -> Option<&BTreeMap<Name, Vec<Names>>> {
        let mut connections = self.0.iter();
        let connected = connections.find(|(connected, _)| connected.serves(interface));
        connected.map(|(_, targets)| targets)
    }

    /// Returns the component that answers `interface`, or `None` unless it is connected to one
    /// alone.
    #[must_use]
    pub fn target(&self, interface: &Interface) -> Option<&Name> {
        let mut targets = self.connected(interface)?.keys();
        targets.next().filter(|_| targets.next().is_none())
    }

    /// Returns the names with which `interface` may be called of the component `target`, or none
    /// if it is not connected to it.
    #[must_use]
    pub fn names(&self, interface: &Interface, target: &Name) -> &[Names] {
        let targets = self.connected(interface);
        let names = targets.and_then(|targets| targets.get(target));
        names.map_or(&[], Vec::as_slice)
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
        let targets = self.connected(interface);
        let Some(names) = targets.and_then(|targets| targets.get(target)) else {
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
            refused(WRITE, DATABASE, "locket.switch.v1"),
            "`acme:store/write@3.0.0` is not connected to `database` for `locket.switch.v1`"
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
        for name in ["notes.note.v1", "locket.switch.v1", ""] {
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

    #[test]
    fn an_import_connected_to_several_components_has_no_one_target() {
        let one = notes(DATABASE);
        assert_eq!(one.target(&WRITE), Some(&DATABASE));
        assert_eq!(one.target(&READ), None);
        assert_eq!(one.names(&WRITE, &DATABASE).len(), 1);
        assert!(one.names(&WRITE, &STAND_IN).is_empty());
        let two = one.with(WRITE, STAND_IN, [Names::ALL]);
        assert_eq!(two.target(&WRITE), None);
    }

    proptest! {
        // `cover` is exactly containment of the sets of names, which a name of one more letter than
        // either prefix tells apart.
        #[test]
        fn names_cover_exactly_the_names_that_they_contain(
            one in "[ab]{0,2}\\*?", two in "[ab]{0,2}\\*?",
        ) {
            prop_assume!(!one.is_empty() && !two.is_empty());
            let (one, two): (Names, Names) = (
                one.parse().expect("names"), two.parse().expect("names"),
            );
            let mut every = vec![String::new()];
            for _ in 0..3 {
                let longer = every.iter().flat_map(|name| ["a", "b", "c"].map(|l| name.clone() + l));
                every = longer.chain([String::new()]).collect();
            }
            let within = every.iter().all(|name| !two.contain(name) || one.contain(name));
            prop_assert_eq!(one.cover(&two), within, "{} covers {}", one, two);
        }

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
