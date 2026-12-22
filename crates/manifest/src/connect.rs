//! What a component calls: the interfaces its world imports, each with the names it is called with.
//!
//! The world says the interfaces, and what is the component's own needs no line: the topics it
//! defines, its secrets and its directory, itself on another host, and every call of an interface
//! whose calls take no name.
//! `component.toml` lists, in `[connect]`, the names that the world cannot say: another component's
//! topics, a program, a web address. The declaration connects a component for both and for nothing
//! else, and `locket diff` shows each connection that is new.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use http::uri::Authority;
use schema::connection::{self, Connections, Names, ROOT, STATE};
use schema::declaration;
use schema::interface::{database, filesystem, http as web, key};
use schema::{Interface, Name, ParseError};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::{Definition, Error};

/// An interface as a `component.toml` names it: by its package and name, such as `database/write`, or with
/// its package's namespace too, such as `locket:database/write`.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct Import(String);

impl Import {
    /// Returns whether this names `interface`, at any version.
    #[must_use]
    pub fn is(&self, interface: &Interface) -> bool {
        let whole = interface.unversioned();
        let named = whole.split_once(':').map(|(_, named)| named);
        whole == self.0 || named == Some(&*self.0)
    }
}

impl fmt::Display for Import {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for Import {
    type Err = ParseError;

    /// Parses `<package>/<interface>` or `<namespace>:<package>/<interface>`.
    fn from_str(text: &str) -> Result<Import, ParseError> {
        let whole = match text.contains(':') {
            true => text.to_owned(),
            false => format!("any:{text}"),
        };
        match whole.parse::<Interface>() {
            Ok(interface) if interface.unversioned() == whole => Ok(Import(text.to_owned())),
            _ => Err(ParseError::new(
                "interface: its package and name, such as `database/write`",
                text,
            )),
        }
    }
}

/// Why a component cannot be connected for what it calls ([`Error::Unconnectable`]).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unconnectable {
    /// `component.toml` lists an interface that the world does not import.
    #[error("its world does not import it")]
    Unimported,
    /// The world imports an interface whose calls take a name, and `component.toml` does not list it.
    #[error("its `component.toml` does not list the names to call it with")]
    Unnamed,
    /// A name that no call has: a call of the interface takes no name, or one of another form.
    #[error("no call of it has the name `{0}`")]
    Name(Names),
    /// No component answers the interface, or several do.
    #[error("no one component exports it")]
    Unexported,
}

/// Returns the component of `components` that answers `interface`: the one
/// that exports it ([`declaration::exporters`]), or `None` unless there is one alone.
pub(crate) fn exporter<'a>(
    components: &'a BTreeMap<Name, declaration::Component>,
    interface: &Interface,
) -> Option<&'a Name> {
    match declaration::exporters(components, interface)[..] {
        [exporter] => Some(exporter),
        _ => None,
    }
}

/// Returns the version of `interface` that `component` exports, by which a connection to it is
/// declared: it serves an import of each earlier compatible version.
pub(crate) fn exported<'a>(
    component: &'a declaration::Component,
    interface: &Interface,
) -> Option<&'a Interface> {
    let mut exports = component.instance.world.exports.iter();
    exports.find(|export| export.serves(interface))
}

/// Returns whether some call of `interface`, an import of `definition`, has one of `names`.
fn callable(definition: &Definition, interface: &Interface, names: &Names) -> bool {
    let Some(name) = names.one() else {
        // An authority is a host, so a prefix of one would admit hosts of any owner.
        let prefixed = definition.nameless.contains(interface)
            || interface.eq_ignore_version(&web::CLIENT)
            || interface.eq_ignore_version(&filesystem::PREOPENS);
        return !prefixed || *names == Names::ALL;
    };
    if interface.eq_ignore_version(&web::CLIENT) {
        let authority = name.parse::<Authority>();
        return authority.is_ok_and(|authority| connection::authority(&authority) == name);
    }
    if interface.eq_ignore_version(&filesystem::PREOPENS) {
        return [ROOT, STATE].contains(&name);
    }
    !definition.nameless.contains(interface)
}

/// Returns the names with which a component defined by `definition` calls `interface` without a line
/// of `component.toml`: those of what is its own, which includes itself on another host.
fn own(definition: &Definition, interface: &Interface) -> Vec<Names> {
    let is = |other: &Interface| interface.eq_ignore_version(other);
    let only = |name: &str| Names::only(name).expect("a topic and a directory are names");
    if is(&database::READ) || is(&database::WRITE) {
        let topics = definition.component.topics.keys();
        return topics.map(|topic| only(topic.as_str())).collect();
    }
    if is(&filesystem::PREOPENS) {
        return vec![only(STATE)];
    }
    // WASI's are the host's network, which is no component's own.
    let nameless = definition.nameless.contains(interface) && interface.namespace() != "wasi";
    let itself = definition.world.exports(interface);
    if nameless || itself || is(&key::DERIVE) || is(&key::OPEN) {
        return vec![Names::ALL];
    }
    Vec::new()
}

/// Returns the connections of the component `name` of `components`, defined by `definition`: each
/// import of its world to the component of `components` that answers it, with the names that are
/// its own and those that its `component.toml` lists.
///
/// An import that `component.toml` lists with no name is not connected for more than its own, nor is
/// one of WASI's that neither names, because a language's own library imports those a component may
/// never call.
///
/// # Errors
///
/// Returns [`Error::Unconnectable`] for the first interface that cannot be connected.
pub(crate) fn connections(
    components: &BTreeMap<Name, declaration::Component>,
    name: &Name,
    definition: &Definition,
) -> Result<Connections, Error> {
    let refused = |interface: &dyn fmt::Display, reason| Error::Unconnectable {
        component: name.clone(),
        interface: interface.to_string(),
        reason,
    };
    let listed = &definition.component.connect;
    let imports = &definition.world.imports;
    let unimported = |import: &&Import| !imports.iter().any(|interface| import.is(interface));
    if let Some(import) = listed.keys().find(unimported) {
        return Err(refused(import, Unconnectable::Unimported));
    }
    let mut connections = Connections::default();
    for interface in imports {
        let line = listed.iter().find(|(import, _)| import.is(interface));
        let listed: Vec<&Names> = line.iter().flat_map(|(_, names)| *names).collect();
        if let Some(none) = (listed.iter()).find(|names| !callable(definition, interface, names)) {
            return Err(refused(interface, Unconnectable::Name((*none).clone())));
        }
        let mut names = own(definition, interface);
        names.extend(listed.into_iter().cloned());
        if names.is_empty() {
            if line.is_some() || interface.namespace() == "wasi" {
                continue;
            }
            return Err(refused(interface, Unconnectable::Unnamed));
        }
        let answering = exporter(components, interface);
        let answering =
            answering.and_then(|target| Some((target, exported(&components[target], interface)?)));
        let (target, exported) =
            answering.ok_or_else(|| refused(interface, Unconnectable::Unexported))?;
        connections = connections.with(exported.clone(), target.clone(), names);
    }
    Ok(connections)
}
