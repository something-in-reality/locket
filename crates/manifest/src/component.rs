//! A component's `component.toml`: its requirements and, for a component of locket's release,
//! where it runs and its settings.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::Path;
use std::str::FromStr;

use schema::connection;
use schema::declaration::{Platform, World};
use schema::interface::database;
use schema::{Interface, ParseError, Retention, TopicName};
use serde::Deserialize;
use serde::de::{self, Deserializer, IntoDeserializer as _};
use serde_with::{DeserializeFromStr, DisplayFromStr, serde_as};
use wit_parser::{
    Package, PackageName, Resolve, SourceMap, Type, UnresolvedPackageGroup, WorldId, WorldItem,
};

use crate::locket::size;
use crate::{Error, Import, Role, parse};

#[path = "../../schema/world.rs"]
mod world;

/// A component's `component.toml`.
///
/// ```toml
/// memory = "64 MiB"
/// runs = ["nixos", "darwin", "command"]   # only for a component of locket's release
///
/// [settings]                              # values, each a string
/// port = "5000"
///
/// [connect]                               # what it calls: each interface, and with which names
/// "database/write" = ["site.notes.v1"]    # a name, or a prefix then `*`
/// "http/client" = ["api.example.org"]     # over https, on 443 or the port given as `host:port`
/// "filesystem/preopens" = ["/state"]      # a private directory; `/` is every file of the host
///
/// [topics."site.notes.v1"]                # a topic this component writes
/// retention = "30 days"                   # a period, or `forever`; or `compact = true`
/// ```
///
/// `*` is every name, and the only one for an interface whose calls take none, such as
/// `sockets/types`, the host's network. `kernel/programs` is the host's programs, each called by
/// its name and run as the kernel's user.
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
    /// What the component calls: each interface it imports, with the names it calls it with. A
    /// component of locket's release is connected for exactly these, and the locket's file
    /// connects an app for at least these.
    #[serde(default)]
    pub connect: BTreeMap<Import, Vec<connection::Names>>,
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

/// Where a component of locket's release runs: on each host of a class or a role, on the builder's, or
/// in the operator's kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr)]
pub enum Place {
    /// Each host of the class.
    Class(Class),
    /// Each host with the role.
    Role(Role),
    /// The operator's kernel.
    Command,
    /// The builder's host, if the locket configures an account in `accounts.<component>`.
    Account,
}

impl FromStr for Place {
    type Err = ParseError;

    /// Parses a class, a role, `command` or `account`.
    fn from_str(text: &str) -> Result<Place, ParseError> {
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
                    ParseError::new(
                        "place: `nixos`, `darwin`, `database`, `replica`, `builder`, `edge`, \
                         `command` or `account`",
                        text,
                    )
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
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Class, ParseError> {
        match text {
            "nixos" => Ok(Class::Nixos),
            "darwin" => Ok(Class::Darwin),
            _ => Err(ParseError::new("class: `nixos` or `darwin`", text)),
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
    /// The imports of the world whose calls take no name, for which a connection lists `*`.
    pub nameless: BTreeSet<Interface>,
    /// The component's `component.toml`.
    pub component: Component,
}

impl Definition {
    /// Reads the definition in the component's source `directory`: the single world of its
    /// `world.wit`, resolved against locket's WIT root and the packages of its own in its
    /// `deps/`, and its `component.toml`, or [`Component::without_file`] where it has none. A
    /// package of `deps/` with the name and version of a package of the root is the root's.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unread`] if the WIT does not resolve to exactly one world, a package of
    /// `deps/` differs from the root's of its name and version, or `component.toml` cannot be
    /// read, and the errors of parsing `component.toml`.
    pub fn read(directory: &Path) -> Result<Definition, Error> {
        let unread =
            |path: &Path, source: Box<dyn std::error::Error + Send + Sync>| Error::Unread {
                path: path.to_owned(),
                source,
            };
        let (world, nameless) = resolve(directory).map_err(|error| unread(directory, error))?;
        let path = directory.join(Component::FILE);
        let component = match std::fs::read_to_string(&path) {
            Ok(text) => text.parse()?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Component::without_file(),
            Err(error) => return Err(unread(&path, error.into())),
        };
        Ok(Definition {
            world,
            nameless,
            component,
        })
    }
}

include!(concat!(env!("OUT_DIR"), "/wit.rs"));

/// A failure to read a component's WIT.
type Unresolved = Box<dyn std::error::Error + Send + Sync>;

/// How a package of a component's `deps/` with the name and version of a package of locket's
/// WIT root differs from the root's.
#[derive(Debug, thiserror::Error)]
enum Differs {
    /// Its interfaces, their types and functions, or its worlds are not of the same names as
    /// the root's.
    #[error("package `{0}` in `deps/` differs from locket's")]
    Named(PackageName),
    /// A function differs from the root's of its name.
    #[error("a package in `deps/` differs from locket's")]
    Contents(#[source] Unresolved),
}

/// Returns the single world of the component's source `directory`, and the imports of it whose
/// calls take no name ([`nameless`]). Its package resolves against
/// the packages of its `deps/`, in the order of their dependencies, and the packages of locket's
/// WIT root that `deps/` does not have. A package of `deps/` with the name and version of a
/// root package is the root's, and must have its contents.
///
/// # Errors
///
/// Returns an error if the WIT does not parse or does not resolve to exactly one world, or a
/// package of `deps/` differs from the root package of its name and version ([`Differs`]).
fn resolve(directory: &Path) -> Result<(World, BTreeSet<Interface>), Unresolved> {
    let main = UnresolvedPackageGroup::parse_dir(directory)?;
    let deps = deps(&directory.join("deps"))?;
    let named: BTreeSet<&PackageName> = deps.iter().map(|group| &group.main.name).collect();
    let roots = root_groups().filter(|group| !named.contains(&group.main.name));
    let roots: Vec<UnresolvedPackageGroup> = roots.collect();
    let mut resolve = Resolve::default();
    let package = resolve.push_groups(main, deps.into_iter().chain(roots).collect())?;
    let world = resolve.select_world(&[package], None)?;
    agrees(&resolve)?;
    let resolved = interfaces(&resolve, world)?;
    let nameless = nameless(&resolve, world);
    let imports = resolved.imports.iter();
    let nameless = imports.filter(|import| nameless.contains(import.as_str()));
    let nameless = nameless.cloned().collect();
    Ok((resolved, nameless))
}

/// Returns the names of the interfaces that the world `world` of `resolve` imports and whose calls
/// take no name: those with a function whose first argument is not a string, and `wasi:sockets`,
/// whose connection is for every host. `wasi:http/client`, whose calls have the authority of the
/// request, and `wasi:filesystem/preopens`, whose calls have the directory, are not among them.
fn nameless(resolve: &Resolve, world: WorldId) -> BTreeSet<String> {
    let imports = resolve.worlds[world].imports.iter();
    let imports = imports.filter_map(|(key, item)| match item {
        WorldItem::Interface { id, .. } => Some((resolve.name_world_key(key), *id)),
        _ => None,
    });
    let nameless = imports.filter(|(name, id)| {
        let interface = name.split('@').next().unwrap_or_default();
        let mut functions = resolve.interfaces[*id].functions.values();
        let first = |function: &wit_parser::Function| function.params.first().map(|param| param.ty);
        match interface {
            "wasi:http/client" | "wasi:filesystem/preopens" => false,
            "wasi:sockets/types" | "wasi:sockets/ip-name-lookup" => true,
            _ => functions.any(|function| first(function) != Some(Type::String)),
        }
    });
    nameless.map(|(name, _)| name).collect()
}

/// Returns the packages of the `deps/` directory `deps`, or none if it does not exist: each
/// directory of `.wit` files and each `.wit` file, in the order of their names.
///
/// # Errors
///
/// Returns an error if `deps` cannot be read, a package does not parse, or a package is in
/// WebAssembly's binary or text format, which is not read.
fn deps(deps: &Path) -> Result<Vec<UnresolvedPackageGroup>, Unresolved> {
    let mut entries = match std::fs::read_dir(deps) {
        Ok(entries) => entries.collect::<io::Result<Vec<_>>>()?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    entries.sort_by_key(std::fs::DirEntry::file_name);
    let mut groups = Vec::new();
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            groups.push(UnresolvedPackageGroup::parse_dir(&path)?);
            continue;
        }
        match path.extension().and_then(|extension| extension.to_str()) {
            Some("wit") => {
                let mut map = SourceMap::default();
                map.push_file(&path)?;
                groups.push(map.parse().map_err(|(map, error)| error.render(&map))?);
            }
            Some("wasm" | "wat") => {
                return Err(format!("`{}` is not a WIT package in text", path.display()).into());
            }
            _ => {}
        }
    }
    Ok(groups)
}

/// Checks that each package of `resolve` with the name and version of a package of locket's WIT
/// root defines the same names ([`names`]), and that its functions are the root's
/// ([`Resolve::merge`]).
///
/// # Errors
///
/// Returns [`Differs::Named`] for the first package whose names differ, and
/// [`Differs::Contents`] where a function differs.
fn agrees(resolve: &Resolve) -> Result<(), Differs> {
    let mut root = root();
    for (_, package) in &resolve.packages {
        let Some(&id) = root.package_names.get(&package.name) else {
            continue;
        };
        if names(resolve, package) != names(&root, &root.packages[id]) {
            return Err(Differs::Named(package.name.clone()));
        }
    }
    match root.merge(resolve.clone()) {
        Ok(_) => Ok(()),
        Err(error) => Err(Differs::Contents(error.into())),
    }
}

/// The names a package of a [`Resolve`] defines: each interface's, with the names of its types
/// and functions, and each world's.
type Names<'a> = (
    BTreeMap<&'a str, (BTreeSet<&'a str>, BTreeSet<&'a str>)>,
    BTreeSet<&'a str>,
);

/// Returns the names `package` of `resolve` defines.
fn names<'a>(resolve: &'a Resolve, package: &'a Package) -> Names<'a> {
    let interfaces = package.interfaces.iter().map(|(name, id)| {
        let interface = &resolve.interfaces[*id];
        let types = interface.types.keys().map(String::as_str).collect();
        let functions = interface.functions.keys().map(String::as_str).collect();
        (name.as_str(), (types, functions))
    });
    let worlds = package.worlds.keys().map(String::as_str).collect();
    (interfaces.collect(), worlds)
}

/// Returns the packages of locket's WIT root, parsed, each after the packages it uses.
fn root_groups() -> impl Iterator<Item = UnresolvedPackageGroup> {
    ROOT.iter().map(|package| {
        let mut map = SourceMap::default();
        for (name, text) in *package {
            map.push_str(name, *text);
        }
        (map.parse())
            .map_err(|(_, error)| error)
            .expect("the WIT root parses, as it did when it was embedded")
    })
}

/// Returns locket's WIT root, resolved.
fn root() -> Resolve {
    let mut resolve = Resolve::default();
    for group in root_groups() {
        resolve
            .push_group(group)
            .expect("the WIT root resolves, as it did when it was embedded");
    }
    resolve
}

/// Returns the interfaces imported and exported by the world `world` of `resolve`
/// ([`world::interfaces`]).
///
/// # Errors
///
/// Returns [`ParseError`] for an interface that is not an interface of a package, such as one
/// the world defines itself.
fn interfaces(resolve: &Resolve, world: WorldId) -> Result<World, ParseError> {
    let (imports, exports) = world::interfaces(resolve, world);
    let parsed = |names: Vec<String>| -> Result<Vec<Interface>, ParseError> {
        names.into_iter().map(Interface::try_from).collect()
    };
    Ok(World {
        imports: parsed(imports)?,
        exports: parsed(exports)?,
    })
}

impl Component {
    /// The name of the file next to a component's `world.wit`.
    pub const FILE: &'static str = "component.toml";

    /// The memory of an app whose flake has no `component.toml`.
    pub const MEMORY: u64 = 64 << 20;

    /// Returns the requirements of an app whose flake has no `component.toml`:
    /// [`Component::MEMORY`], and no connections, settings or topics.
    #[must_use]
    pub fn without_file() -> Component {
        Component {
            memory: Component::MEMORY,
            runs: Runs::Placed,
            settings: BTreeMap::new(),
            connect: BTreeMap::new(),
            topics: BTreeMap::new(),
        }
    }

    /// Returns whether the component writes `topic`, by its `[connect]`.
    pub(crate) fn writes(&self, topic: &TopicName) -> bool {
        self.connect.iter().any(|(import, names)| {
            import.is(&database::WRITE) && names.iter().any(|names| names.contain(topic.as_str()))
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
    /// let component: Component = "memory = \"64 MiB\"\n[connect]\n\"kernel/host\" = [\"*\"]\n".parse()?;
    /// assert_eq!(component.memory, 64 << 20);
    /// # Ok::<(), manifest::Error>(())
    /// ```
    fn from_str(text: &str) -> Result<Component, Error> {
        parse(text, Component::FILE)
    }
}

/// Reads a component's `memory`, a size, as a number of bytes.
fn memory<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    size::deserialize(deserializer).map(|size| size.as_u64())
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
                _ => Err(de::Error::custom(ParseError::new(
                    "topic: exactly one of `retention` and `compact = true`",
                    topic.to_string(),
                ))),
            },
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::{BTreeMap, BTreeSet};

    use schema::declaration::World;
    use schema::interface::{self, filesystem, http, kernel, key, sockets};
    use schema::{Interface, ParseError, Retention, TopicName};
    use wit_parser::Resolve;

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
    fn resolve(world: &str) -> Result<World, ParseError> {
        let mut resolve = Resolve::default();
        let text = format!("{INTERFACES}\n{world}");
        let package = resolve
            .push_str("example.wit", &text)
            .expect("the package resolves");
        let world = resolve.select_world(&[package], None).expect("one world");
        super::interfaces(&resolve, world)
    }

    /// The interface `call` of [`INTERFACES`].
    const CALL: Interface = Interface::from_static("test:example/call@1.0.0");

    /// The interface `serve` of [`INTERFACES`].
    const SERVE: Interface = Interface::from_static("test:example/serve@1.0.0");

    #[test]
    fn a_world_resolves_to_the_interfaces_it_imports_and_exports() {
        let world = resolve("world example { import call; export serve; }");
        let expected = World {
            imports: vec![CALL],
            exports: vec![SERVE],
        };
        assert_matches!(world, Ok(world) if world == expected);
    }

    #[test]
    fn an_imported_interface_of_types_alone_is_no_import() {
        let world = resolve("world example { import types; import call; }");
        let expected = World {
            imports: vec![CALL],
            exports: Vec::new(),
        };
        assert_matches!(world, Ok(world) if world == expected);
    }

    #[test]
    fn an_exported_interface_is_an_export_whatever_it_holds() {
        let world = resolve("world example { export types; export serve; }");
        let expected = World {
            imports: Vec::new(),
            exports: vec![Interface::from_static("test:example/types@1.0.0"), SERVE],
        };
        assert_matches!(world, Ok(world) if world == expected);
    }

    #[test]
    fn a_world_that_imports_or_exports_an_interface_of_no_package_does_not_resolve() {
        let defined = "interface { handle: func(request: string) -> string; }";
        for world in [
            format!("world example {{ import local: {defined} }}"),
            format!("world example {{ export local: {defined} }}"),
        ] {
            assert_matches!(resolve(&world), Err(ParseError { .. }), "{world}");
        }
    }

    #[test]
    fn component_toml_states_memory_connections_and_retention() {
        let text = "memory = \"64 MiB\"\n[connect]\n\"kernel/programs\" = [\"nix\"]\n\
                    [topics.\"site.request.v1\"]\nretention = \"30 days\"\n\
                    [topics.\"site.state.v1\"]\ncompact = true\n";
        let expected = Component {
            memory: 64 << 20,
            runs: Runs::Placed,
            settings: BTreeMap::new(),
            connect: BTreeMap::from([(
                "kernel/programs".parse().expect("an interface"),
                vec!["nix".parse().expect("names")],
            )]),
            topics: BTreeMap::from([
                (
                    TopicName::from_static("site.request.v1"),
                    Retention::Period(2_592_000),
                ),
                (TopicName::from_static("site.state.v1"), Retention::Compact),
            ]),
        };
        assert_matches!(text.parse::<Component>(), Ok(parsed) if parsed == expected);
        let both = "memory = \"64 MiB\"\n[topics.\"site.state.v1\"]\n\
                    retention = \"forever\"\ncompact = true\n";
        assert_matches!(both.parse::<Component>(), Err(Error::Value { .. }));
    }

    #[test]
    fn a_definition_lists_the_imports_whose_calls_take_no_name() {
        let release = fixture::Fixture::new().release;
        let nameless: BTreeSet<Interface> = (release.values())
            .flat_map(|definition| definition.nameless.clone())
            .collect();
        for named in [
            interface::database::READ,
            interface::database::WRITE,
            key::DERIVE,
            key::OPEN,
            key::TOKEN,
            kernel::APPS,
            kernel::PROGRAMS,
            http::CLIENT,
            filesystem::PREOPENS,
        ] {
            assert!(!nameless.contains(&named), "{named}");
        }
        for unnamed in [
            kernel::HOST,
            interface::nix::CACHE,
            sockets::TYPES,
            sockets::IP_NAME_LOOKUP,
        ] {
            assert!(nameless.contains(&unnamed), "{unnamed}");
        }
    }

    /// Returns a component's source directory whose world exports `wasi:http/handler`, with a
    /// copy in its `deps/` of each of the root's WASI packages that the world uses, and the text
    /// of `wasi:clocks` edited by `edit`.
    fn source(edit: impl FnOnce(&str) -> String) -> tempfile::TempDir {
        let directory = tempfile::tempdir().expect("a directory");
        let world = "package app:test;\n\nworld test {\n    export wasi:http/handler@0.3.2;\n}\n";
        std::fs::write(directory.path().join("world.wit"), world).expect("the world is written");
        std::fs::create_dir(directory.path().join("deps")).expect("`deps/` is created");
        let text = |name: &str| {
            let mut files = super::ROOT.iter().flat_map(|package| package.iter());
            let (_, text) = files
                .find(|(file, _)| *file == name)
                .expect("a file of the root");
            *text
        };
        let write = |name: &str, text: &str| {
            std::fs::write(directory.path().join(name), text).expect("the package is written");
        };
        for name in ["cli", "filesystem", "http", "random", "sockets"]
            .map(|package| format!("deps/{package}.wit"))
        {
            write(&name, text(&name));
        }
        write("deps/clocks.wit", &edit(text("deps/clocks.wit")));
        directory
    }

    #[test]
    fn a_package_of_deps_with_the_name_of_a_root_package_is_the_roots() {
        let source = source(str::to_owned);
        let definition = Definition::read(source.path()).expect("the world resolves");
        assert_eq!(definition.world.exports, [http::HANDLER]);
    }

    #[test]
    fn a_package_of_deps_that_differs_from_the_root_package_of_its_name_is_unread() {
        let edits: [(&str, &str); 2] = [
            ("now: func() -> mark;", "now: func() -> u32;"),
            (
                "interface monotonic-clock {",
                "interface added {}\n\ninterface monotonic-clock {",
            ),
        ];
        for (from, to) in edits {
            let source = source(|text| {
                assert!(text.contains(from), "{from}");
                text.replacen(from, to, 1)
            });
            let read = Definition::read(source.path());
            assert_matches!(read, Err(Error::Unread { .. }), "{to}");
        }
    }
}
