//! `[connect]`: what a component calls, by the interfaces it imports and the names it calls them
//! with, and the connections the declaration gives it.
//!
//! A component's `component.toml` lists what it uses. A component of locket's release is connected
//! for exactly that. An app is connected for what the locket's file lists in
//! `apps.<app>.connect`, which must cover what the app uses ([`covers`]).

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use http::uri::Authority;
use schema::connection::{self, Connections, Names, ROOT, STATE};
use schema::declaration;
use schema::interface::{filesystem, http as web};
use schema::{Interface, Name, ParseError};
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::{Definition, Error};

/// An interface as the files name it: by its package and name, such as `database/write`, or with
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

/// What the locket's file connects one import of an app to, in `apps.<app>.connect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Connect {
    /// The names it may be called with, of the one component that exports it, locket's own before an
    /// app's.
    Names(Vec<Names>),
    /// The names it may be called with, of a component the file names.
    Component(BTreeMap<Name, Vec<Names>>),
}

/// Why a component cannot be connected as the files say ([`Error::Unconnectable`]).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unconnectable {
    /// Its world does not import exactly one interface of the name.
    #[error("its world does not import one interface of this name")]
    Unimported,
    /// No name is listed, with which no call would be admitted.
    #[error("no name is listed")]
    Nameless,
    /// A name that no call has: a call of the interface takes no name, or one of another form.
    #[error("no call of it has the name `{0}`")]
    Name(Names),
    /// No component answers the interface, or several do and the file names none of them.
    #[error("no one component exports it")]
    Unexported,
    /// The file names a component that does not export the interface, or several components.
    #[error("the file does not name one component that exports it")]
    Component,
}

/// What an app uses of one import that the locket's file does not connect it for
/// ([`Error::Unconnected`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing {
    /// The import, as the app's `component.toml` names it.
    pub import: Import,
    /// The names it is not connected for.
    pub names: Vec<Names>,
    /// The line of the locket's file that would connect it, with the names it is connected for.
    pub line: String,
}

/// Returns the interface that `import` names among the imports of `definition`, or `None` unless
/// it names exactly one.
fn imported<'a>(definition: &'a Definition, import: &Import) -> Option<&'a Interface> {
    let mut imports = definition.world.imports.iter();
    let found = imports.find(|interface| import.is(interface))?;
    imports
        .all(|interface| !import.is(interface))
        .then_some(found)
}

/// Returns the component of `components` that answers `interface` where the files name none: the
/// one that exports it ([`declaration::exporters`]), or `None` unless there is one alone.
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

/// Returns the connections of the component `name` of `components`, defined by `definition`, for
/// each import of `connect`, among `components`.
///
/// # Errors
///
/// Returns [`Error::Unconnectable`] for the first import that cannot be connected as listed.
pub(crate) fn connections<'a>(
    components: &BTreeMap<Name, declaration::Component>,
    name: &Name,
    definition: &Definition,
    connect: impl IntoIterator<Item = (&'a Import, Connect)>,
) -> Result<Connections, Error> {
    let mut connections = Connections::default();
    for (import, connect) in connect {
        let refused = |reason| Error::Unconnectable {
            component: name.clone(),
            import: import.clone(),
            reason,
        };
        let interface = imported(definition, import);
        let interface = interface.ok_or_else(|| refused(Unconnectable::Unimported))?;
        let (target, names) = match connect {
            Connect::Names(names) => {
                let exporter = exporter(components, interface);
                let exporter = exporter.ok_or_else(|| refused(Unconnectable::Unexported))?;
                (exporter.clone(), names)
            }
            Connect::Component(named) => {
                let named = <[_; 1]>::try_from(named.into_iter().collect::<Vec<_>>());
                let [named] = named.map_err(|_| refused(Unconnectable::Component))?;
                named
            }
        };
        let answering = components.get(&target);
        let exported = answering.and_then(|component| exported(component, interface));
        let exported = exported.ok_or_else(|| refused(Unconnectable::Component))?;
        if names.is_empty() {
            return Err(refused(Unconnectable::Nameless));
        }
        if let Some(none) = (names.iter()).find(|names| !callable(definition, interface, names)) {
            return Err(refused(Unconnectable::Name(none.clone())));
        }
        connections = connections.with(exported.clone(), target, names);
    }
    Ok(connections)
}

/// Checks that `connect`, what the locket's file connects the app `app` to, covers what
/// `definition` says the app uses.
///
/// # Errors
///
/// Returns [`Error::Unconnected`] with each import the app uses with a name it is not connected
/// for, and the line of the file that would connect it.
pub(crate) fn covers(
    app: &Name,
    definition: &Definition,
    connect: &BTreeMap<Import, Connect>,
) -> Result<(), Error> {
    let missing = definition
        .component
        .connect
        .iter()
        .filter_map(|(import, uses)| {
            let interface = imported(definition, import)?;
            let listed = connect.iter().find(|(listed, _)| listed.is(interface));
            let (written, component, connected) = match listed {
                None => (import, None, &[][..]),
                Some((written, Connect::Names(names))) => (written, None, &names[..]),
                Some((written, Connect::Component(named))) => {
                    let (component, names) = named.first_key_value()?;
                    (written, Some(component), &names[..])
                }
            };
            let covered = |names: &&Names| connected.iter().any(|listed| listed.cover(names));
            let names: Vec<Names> = (uses.iter())
                .filter(|names| !covered(names))
                .cloned()
                .collect();
            if names.is_empty() {
                return None;
            }
            let component = component.map(|component| format!(".{component}"));
            let every = connected.iter().chain(&names).map(quoted);
            let line = format!(
                "apps.{app}.connect.\"{written}\"{} = [ {} ];",
                component.unwrap_or_default(),
                every.collect::<Vec<_>>().join(" "),
            );
            Some(Missing {
                import: import.clone(),
                names,
                line,
            })
        });
    let missing: Vec<Missing> = missing.collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(Error::Unconnected {
        app: app.clone(),
        missing,
    })
}

/// Returns `names` as a string of the nix language.
fn quoted(names: &Names) -> String {
    format!("{:?}", names.to_string()).replace("${", "\\${")
}
