//! A component's `component.toml`: its requirements and, for a component of locket's release,
//! where it runs and its settings.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::Path;
use std::str::FromStr;

use bytesize::ByteSize;
use schema::declaration::{Grants, Platform, World};
use schema::{Name, Retention, TopicName};
use serde::Deserialize;
use serde::de::{self, Deserializer, IntoDeserializer as _};
use serde_with::{DeserializeFromStr, DisplayFromStr, serde_as};
use wit_parser::{Resolve, SourceMap, WorldId, WorldItem, WorldKey};

use crate::{Error, Role, parse};

/// A component's `component.toml`.
///
/// ```toml
/// memory = "64 MiB"
/// runs = ["nixos", "darwin", "command"]   # only for a component of locket's release
///
/// [settings]                              # values, each a string
/// port = "5000"
///
/// [grants]
/// filesystem = { "/var/lib/site" = "read", "uploads" = "write" }
/// state = true
/// http = ["api.example.org"]             # over https, on 443 or the port given as `host:port`
/// proc = ["git"]
/// keys = ["account-key"]                 # kept in memory, for a library that signs no other way
/// topics = { "verify:proof" = "read", "verify:request" = "write" }
///
/// [topics."verify:request"]               # a topic this component writes
/// retention = "30 days"                   # a period, or `forever`; or `compact = true`
/// ```
///
/// A `filesystem` grant names a path, or a setting whose value is the directory. `sockets = true`
/// is `edge`'s alone: an app with it is refused.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    /// The maximum memory of an instance, in bytes, written as a size such as `64 MiB`.
    #[serde(deserialize_with = "memory")]
    pub memory: u64,
    /// Where the component runs: each place `runs` lists, for a component of locket's release,
    /// or where the locket's file places it, for an app.
    #[serde(default)]
    pub runs: Runs,
    /// The component's settings, each with its value.
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    /// The resources its imports can reach, as written in the file. [`Component::grants`]
    /// resolves the settings these name.
    #[serde(default)]
    pub grants: Grants,
    /// Each topic the component produces, with the topic's retention.
    #[serde(default, deserialize_with = "topics")]
    pub topics: BTreeMap<TopicName, Retention>,
}

/// Where a component runs, by its `component.toml`'s `runs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(from = "BTreeSet<Place>")]
pub enum Runs {
    /// The file has no `runs`: the component runs where the locket's file places it, as an app
    /// does (`apps.<app>.hosts`).
    #[default]
    Placed,
    /// Each place that `runs` lists, as a component of locket's release does.
    Listed(BTreeSet<Place>),
}

impl From<BTreeSet<Place>> for Runs {
    fn from(places: BTreeSet<Place>) -> Runs {
        Runs::Listed(places)
    }
}

impl Runs {
    /// Returns whether `runs` lists `place`.
    #[must_use]
    pub fn lists(&self, place: Place) -> bool {
        matches!(self, Runs::Listed(places) if places.contains(&place))
    }
}

/// Where a component of locket's release runs: on each host of a class or a role, or in the
/// operator's kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr)]
pub enum Place {
    /// Each host of the class.
    Class(Class),
    /// Each host with the role.
    Role(Role),
    /// The operator's kernel.
    Command,
    /// The operator's kernel, if the locket configures an account in `accounts.<component>`.
    Account,
}

impl FromStr for Place {
    type Err = Error;

    /// Parses a class, a role, `command` or `account`.
    fn from_str(text: &str) -> Result<Place, Error> {
        match text {
            "command" => Ok(Place::Command),
            "account" => Ok(Place::Account),
            _ => text
                .parse()
                .map(Place::Class)
                .or_else(|_| {
                    let role = Role::deserialize(text.into_deserializer());
                    role.map(Place::Role).map_err(|_: de::value::Error| ())
                })
                .map_err(|_| {
                    Error::Grammar(format!(
                        "expected `nixos`, `darwin`, `database`, `replica`, `builder`, `edge`, \
                         `command` or `account`, found `{text}`"
                    ))
                }),
        }
    }
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Place::Class(class) => class.fmt(f),
            Place::Role(role) => role.fmt(f),
            Place::Command => f.write_str("command"),
            Place::Account => f.write_str("account"),
        }
    }
}

/// The class of a host's system, determined by its platform: NixOS or nix-darwin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    /// `nixos`.
    Nixos,
    /// `darwin`.
    Darwin,
}

impl From<Platform> for Class {
    /// Returns the class of the systems of `platform`.
    fn from(platform: Platform) -> Class {
        match platform {
            Platform::Aarch64Linux | Platform::X8664Linux => Class::Nixos,
            Platform::Aarch64Darwin => Class::Darwin,
        }
    }
}

impl FromStr for Class {
    type Err = Error;

    fn from_str(text: &str) -> Result<Class, Error> {
        match text {
            "nixos" => Ok(Class::Nixos),
            "darwin" => Ok(Class::Darwin),
            _ => Err(Error::Grammar(format!(
                "expected `nixos` or `darwin`, found `{text}`"
            ))),
        }
    }
}

impl fmt::Display for Class {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Class::Nixos => "nixos",
            Class::Darwin => "darwin",
        })
    }
}

/// The settings that a component's source declares: its world, from its `world.wit`, and its
/// `component.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definition {
    /// The component's world.
    pub world: World,
    /// The component's `component.toml`.
    pub component: Component,
}

impl Definition {
    /// Reads the definition in the component's source `directory`: the single world of its
    /// `world.wit`, resolved against locket's WIT root and the packages of its own in its
    /// `deps/`, and its `component.toml`, or [`Component::unstated`] where it has none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unread`] if the WIT does not resolve to exactly one world or
    /// `component.toml` cannot be read, and the errors of parsing `component.toml`.
    pub fn read(directory: &Path) -> Result<Definition, Error> {
        let unread =
            |path: &Path, source: Box<dyn std::error::Error + Send + Sync>| Error::Unread {
                path: path.to_owned(),
                source,
            };
        let mut resolve = root();
        let world = resolve
            .push_dir(directory)
            .and_then(|(package, _)| resolve.select_world(&[package], None))
            .map_err(|error| unread(directory, error.into()))?;
        let world = interfaces(&resolve, world);
        let path = directory.join(Component::FILE);
        let component = match std::fs::read_to_string(&path) {
            Ok(text) => text.parse()?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Component::unstated(),
            Err(error) => return Err(unread(&path, error.into())),
        };
        Ok(Definition { world, component })
    }
}

include!(concat!(env!("OUT_DIR"), "/wit.rs"));

/// Returns locket's WIT root, resolved.
fn root() -> Resolve {
    let mut resolve = Resolve::default();
    for package in ROOT {
        let mut map = SourceMap::default();
        for (name, text) in *package {
            map.push_str(name, *text);
        }
        let group = (map.parse())
            .map_err(|(_, error)| error)
            .expect("the WIT root parses, as it did when it was embedded");
        resolve
            .push_group(group)
            .expect("the WIT root resolves, as it did when it was embedded");
    }
    resolve
}

/// Returns the interfaces imported and exported by the world `world` of `resolve`: each imported
/// interface except one that defines types and no functions, and each exported interface.
fn interfaces(resolve: &Resolve, world: WorldId) -> World {
    let world = &resolve.worlds[world];
    // An imported interface that defines types and no functions only names types: the kernel
    // links it empty, and it is not counted as an import of the world. An exported interface is
    // always counted, whatever it contains, because it declares what the component provides.
    let import = |(key, item): (&WorldKey, &WorldItem)| match item {
        WorldItem::Interface { id, .. }
            if !resolve.interfaces[*id].functions.is_empty()
                || resolve.interfaces[*id].types.is_empty() =>
        {
            Some(resolve.name_world_key(key))
        }
        _ => None,
    };
    let export = |(key, item): (&WorldKey, &WorldItem)| {
        matches!(item, WorldItem::Interface { .. }).then(|| resolve.name_world_key(key))
    };
    World {
        imports: world.imports.iter().filter_map(import).collect(),
        exports: world.exports.iter().filter_map(export).collect(),
    }
}

impl Component {
    /// The name of the file next to a component's `world.wit`.
    pub const FILE: &'static str = "component.toml";

    /// The memory of an app whose flake has no `component.toml`.
    pub const MEMORY: u64 = 64 << 20;

    /// Returns the requirements of an app whose flake has no `component.toml`:
    /// [`Component::MEMORY`], and no grants, settings or topics.
    #[must_use]
    pub fn unstated() -> Component {
        Component {
            memory: Component::MEMORY,
            runs: Runs::Placed,
            settings: BTreeMap::new(),
            grants: Grants::default(),
            topics: BTreeMap::new(),
        }
    }

    /// Returns the grants of the component `component`, whose settings are `settings`. Each
    /// `filesystem` grant that names a setting instead of a path grants the directory in the
    /// setting's value.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unset`] if a grant names a setting missing from `settings`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::collections::BTreeMap;
    ///
    /// use schema::Name;
    /// use manifest::Component;
    ///
    /// let component: Component =
    ///     "memory = \"1 MiB\"\n[grants]\nfilesystem = { \"guests\" = \"write\" }\n".parse()?;
    /// let settings = BTreeMap::from([("guests".to_owned(), "/var/lib/guests".to_owned())]);
    /// let grants = component.grants(&Name::from_static("google-cloud"), &settings)?;
    /// assert!(grants.filesystem.contains_key("/var/lib/guests"));
    /// # Ok::<(), manifest::Error>(())
    /// ```
    pub fn grants(
        &self,
        component: &Name,
        settings: &BTreeMap<String, String>,
    ) -> Result<Grants, Error> {
        let mut filesystem = BTreeMap::new();
        for (path, &mode) in &self.grants.filesystem {
            let path = if path.starts_with('/') {
                path.clone()
            } else {
                value(component, settings, path)?.to_owned()
            };
            filesystem.insert(path, mode);
        }
        let grants = &self.grants;
        Ok(Grants {
            filesystem,
            state: grants.state,
            sockets: grants.sockets,
            http: grants.http.clone(),
            proc: grants.proc.clone(),
            keys: grants.keys.clone(),
            audiences: grants.audiences.clone(),
            topics: grants.topics.clone(),
        })
    }
}

impl FromStr for Component {
    type Err = Error;

    /// Parses the text of a `component.toml`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Syntax`] for text that is not TOML, and [`Error::Value`] naming the first
    /// key that is unknown or whose value the grammar rejects.
    ///
    /// # Examples
    ///
    /// ```
    /// use manifest::Component;
    ///
    /// let component: Component = "memory = \"64 MiB\"\n[grants]\nproc = [\"git\"]\n".parse()?;
    /// assert_eq!(component.memory, 64 << 20);
    /// # Ok::<(), manifest::Error>(())
    /// ```
    fn from_str(text: &str) -> Result<Component, Error> {
        parse(text, Component::FILE)
    }
}

/// Returns the value of the setting `name`, named by a grant of the component `component`, whose
/// settings are `settings`.
fn value<'a>(
    component: &Name,
    settings: &'a BTreeMap<String, String>,
    name: &str,
) -> Result<&'a str, Error> {
    let value = settings.get(name).ok_or_else(|| Error::Unset {
        component: component.clone(),
        setting: name.to_owned(),
    });
    value.map(String::as_str)
}

/// Reads a component's `memory`, a size, as a number of bytes.
fn memory<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let text = String::deserialize(deserializer)?;
    let size = text
        .parse::<ByteSize>()
        .map_err(|_| de::Error::custom(format!("expected a size, as `64 MiB`, found `{text}`")))?;
    Ok(size.as_u64())
}

/// Reads a component's `topics`: each topic it produces, with its retention. A topic sets exactly
/// one of `retention`, a period or `forever`, and `compact = true`.
fn topics<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<TopicName, Retention>, D::Error> {
    /// A topic as written in the file.
    #[serde_as]
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Produced {
        #[serde_as(as = "Option<DisplayFromStr>")]
        #[serde(default)]
        retention: Option<Retention>,
        #[serde(default)]
        compact: bool,
    }

    let topics = BTreeMap::<TopicName, Produced>::deserialize(deserializer)?;
    topics
        .into_iter()
        .map(
            |(topic, produced)| match (produced.retention, produced.compact) {
                (Some(retention), false) => Ok((topic, retention)),
                (None, true) => Ok((topic, Retention::Compact)),
                _ => Err(de::Error::custom(format!(
                    "topic `{topic}` states one of `retention` and `compact = true`"
                ))),
            },
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::BTreeMap;

    use schema::declaration::{Grants, Mode, World};
    use schema::{Retention, TopicName};
    use wit_parser::Resolve;

    use crate::fixture::*;
    use crate::*;

    /// The interfaces of a package: one with only types, and two that each have a function.
    const INTERFACES: &str = r#"
        package test:example@1.0.0;

        interface types {
            record point { x: u32, y: u32 }
        }

        interface call {
            use types.{point};
            move: func(origin: point) -> point;
        }

        interface serve {
            handle: func(request: string) -> string;
        }
    "#;

    /// Returns the world `world` of a package containing [`INTERFACES`].
    fn resolve(world: &str) -> World {
        let mut resolve = Resolve::default();
        let text = format!("{INTERFACES}\n{world}");
        let package = resolve
            .push_str("example.wit", &text)
            .expect("the package resolves");
        let world = resolve.select_world(&[package], None).expect("one world");
        super::interfaces(&resolve, world)
    }

    #[test]
    fn a_world_resolves_to_the_interfaces_it_imports_and_exports() {
        let world = resolve("world example { import call; export serve; }");
        let expected = World {
            imports: vec!["test:example/call@1.0.0".to_owned()],
            exports: vec!["test:example/serve@1.0.0".to_owned()],
        };
        assert_eq!(world, expected);
    }

    #[test]
    fn an_imported_interface_of_types_alone_is_no_import() {
        let world = resolve("world example { import types; import call; }");
        let expected = World {
            imports: vec!["test:example/call@1.0.0".to_owned()],
            exports: Vec::new(),
        };
        assert_eq!(world, expected);
    }

    #[test]
    fn an_exported_interface_is_an_export_whatever_it_holds() {
        let world = resolve("world example { export types; export serve; }");
        let expected = World {
            imports: Vec::new(),
            exports: vec![
                "test:example/types@1.0.0".to_owned(),
                "test:example/serve@1.0.0".to_owned(),
            ],
        };
        assert_eq!(world, expected);
    }

    #[test]
    fn component_toml_states_memory_grants_and_retention() {
        let text = "memory = \"64 MiB\"\n[grants]\nproc = [\"git\"]\n\
                    [topics.\"site.request.v1\"]\nretention = \"30 days\"\n\
                    [topics.\"site.state.v1\"]\ncompact = true\n";
        let stated = Component {
            memory: 64 << 20,
            runs: Runs::Placed,
            settings: BTreeMap::new(),
            grants: Grants {
                proc: vec!["git".to_owned()],
                ..Grants::default()
            },
            topics: BTreeMap::from([
                (
                    TopicName::from_static("site.request.v1"),
                    Retention::Period(2_592_000),
                ),
                (TopicName::from_static("site.state.v1"), Retention::Compact),
            ]),
        };
        assert_matches!(text.parse::<Component>(), Ok(parsed) if parsed == stated);
        let both = "memory = \"64 MiB\"\n[topics.\"site.state.v1\"]\n\
                    retention = \"forever\"\ncompact = true\n";
        assert_matches!(both.parse::<Component>(), Err(Error::Value { .. }));
    }

    #[test]
    fn an_http_grant_parses_to_authorities() {
        let text = "memory = \"1 MiB\"\n[grants]\n\
                    http = [\"api.example.org\", \"registry.example.org:8443\"]\n";
        let component: Component = text.parse().expect("a `component.toml`");
        let authority = |text: &str| text.parse().expect("an authority");
        let granted = Grants {
            http: vec![
                authority("api.example.org"),
                authority("registry.example.org:8443"),
            ],
            ..Grants::default()
        };
        let grants = component.grants(&GOOGLE_CLOUD, &BTreeMap::new());
        assert_eq!(grants.expect("its grants"), granted);
        let refused = "memory = \"1 MiB\"\n[grants]\nhttp = [\"https://api.example.org/\"]\n";
        assert_matches!(refused.parse::<Component>(), Err(Error::Value { .. }));
    }

    #[test]
    fn a_grant_naming_a_setting_takes_its_value() {
        let text = "memory = \"1 MiB\"\n[grants]\nfilesystem = { guests = \"write\" }\n\
                    sockets = true\n";
        let component: Component = text.parse().expect("a `component.toml`");
        let settings = BTreeMap::from([("guests".to_owned(), "/var/lib/guests".to_owned())]);
        let granted = Grants {
            filesystem: BTreeMap::from([("/var/lib/guests".to_owned(), Mode::Write)]),
            sockets: true,
            ..Grants::default()
        };
        let grants = component.grants(&GOOGLE_CLOUD, &settings);
        assert_eq!(grants.expect("its grants"), granted);
        assert_matches!(
            component.grants(&GOOGLE_CLOUD, &BTreeMap::new()),
            Err(Error::Unset { component, setting }) if component == GOOGLE_CLOUD && setting == "guests"
        );
    }
}
