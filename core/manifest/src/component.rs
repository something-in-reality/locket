//! What a component's source says of it: its `world.wit` and its `component.toml`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::Path;
use std::str::FromStr;
use std::sync::LazyLock;

use bytesize::ByteSize;
use schema::declaration::{Platform, World};
use schema::nix::{NIX_DARWIN, NIXOS};
use schema::{Interface, Name, ParseError, Retention, TopicName};
use serde::Deserialize;
use serde::de::{self, Deserializer};
use serde_with::{DeserializeFromStr, DisplayFromStr, serde_as};
use wit_parser::{Package, PackageName, Resolve, SourceMap, UnresolvedPackageGroup, WorldId};

use crate::{Error, parse};

#[path = "../../schema/world.rs"]
mod world;

/// A component's `component.toml`.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    /// In bytes, and written as a size such as `64 MiB`.
    #[serde(deserialize_with = "memory")]
    pub memory: u64,
    #[serde(default)]
    pub runs: Runs,
    /// Whether the accounts of the component, a provider, are the zones of the locket's DNS records.
    #[serde(default)]
    pub zones: bool,
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    #[serde(default, deserialize_with = "topics")]
    pub topics: BTreeMap<TopicName, Retention>,
}

/// Where a component runs, by its `component.toml`'s `runs`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(from = "BTreeSet<Place>")]
pub enum Runs {
    /// On the host that the locket's file names, as an app.
    #[default]
    Placed,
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

/// Where a component of locket's release runs: on each host of a class, or on the builder's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr)]
pub enum Place {
    Class(Class),
    Builder,
}

impl FromStr for Place {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Place, ParseError> {
        match text {
            "builder" => Ok(Place::Builder),
            _ => text.parse().map(Place::Class).map_err(|_| {
                let expected = "place: `nixos`, `darwin` or `builder`";
                ParseError::new(expected, text)
            }),
        }
    }
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Place::Class(class) => class.fmt(f),
            Place::Builder => f.write_str("builder"),
        }
    }
}

/// The class of a host's system, determined by its platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    Nixos,
    Darwin,
}

impl From<Platform> for Class {
    fn from(platform: Platform) -> Class {
        match platform {
            Platform::Aarch64Linux | Platform::X8664Linux => Class::Nixos,
            Platform::Aarch64Darwin => Class::Darwin,
        }
    }
}

impl Class {
    /// Returns the component that switches a host to its system, and places its sealed files.
    pub(crate) fn switcher(self) -> Name {
        match self {
            Class::Nixos => NIXOS,
            Class::Darwin => NIX_DARWIN,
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

/// A component's world, and its `component.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definition {
    pub world: World,
    pub component: Component,
}

impl Definition {
    /// Reads the definition in the component's source `directory`, whose `component.toml` may be absent.
    pub fn read(directory: &Path) -> Result<Definition, Error> {
        let unread =
            |path: &Path, source: Box<dyn std::error::Error + Send + Sync>| Error::Unread {
                path: path.to_owned(),
                source,
            };
        let world = resolve(directory).map_err(|error| unread(directory, error))?;
        let path = directory.join(Component::FILE);
        let component = match std::fs::read_to_string(&path) {
            Ok(text) => text.parse()?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Component::without_file(),
            Err(error) => return Err(unread(&path, error.into())),
        };
        Ok(Definition { world, component })
    }
}

include!(concat!(env!("OUT_DIR"), "/wit.rs"));

/// The packages of locket's WIT root, parsed once.
static PACKAGES: LazyLock<Vec<UnresolvedPackageGroup>> = LazyLock::new(|| {
    let packages = ROOT.iter().map(|package| {
        let mut map = SourceMap::default();
        for (name, text) in *package {
            map.push_str(name, *text);
        }
        (map.parse())
            .map_err(|(_, error)| error)
            .expect("the WIT root parses, as it did when it was embedded")
    });
    packages.collect()
});

/// Locket's WIT root, resolved once.
static RESOLVED: LazyLock<Resolve> = LazyLock::new(|| {
    let mut resolve = Resolve::default();
    for package in PACKAGES.iter() {
        resolve
            .push_group(package.clone())
            .expect("the WIT root resolves, as it did when it was embedded");
    }
    resolve
});

type Unresolved = Box<dyn std::error::Error + Send + Sync>;

/// How a package in a component's `deps/` differs from locket's of the same name and version.
#[derive(Debug, thiserror::Error)]
enum Differs {
    #[error("package `{0}` in `deps/` differs from locket's")]
    Named(PackageName),
    #[error("a package in `deps/` differs from locket's")]
    Contents(#[source] Unresolved),
}

fn resolve(directory: &Path) -> Result<World, Unresolved> {
    let main = UnresolvedPackageGroup::parse_dir(directory)?;
    let deps = deps(&directory.join("deps"))?;
    let named: BTreeSet<&PackageName> = deps.iter().map(|group| &group.main.name).collect();
    let roots = PACKAGES.iter();
    let roots = roots.filter(|group| !named.contains(&group.main.name));
    let roots: Vec<UnresolvedPackageGroup> = roots.cloned().collect();
    let mut resolve = Resolve::default();
    let package = resolve.push_groups(main, deps.into_iter().chain(roots).collect())?;
    let world = resolve.select_world(&[package], None)?;
    agrees(&resolve)?;
    Ok(interfaces(&resolve, world)?)
}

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

/// Checks that each package of `resolve` which locket has too, in the same version, is locket's.
fn agrees(resolve: &Resolve) -> Result<(), Differs> {
    let root = &*RESOLVED;
    for (_, package) in &resolve.packages {
        let Some(&id) = root.package_names.get(&package.name) else {
            continue;
        };
        if names(resolve, package) != names(root, &root.packages[id]) {
            return Err(Differs::Named(package.name.clone()));
        }
    }
    match root.clone().merge(resolve.clone()) {
        Ok(_) => Ok(()),
        Err(error) => Err(Differs::Contents(error.into())),
    }
}

type Names<'a> = (
    BTreeMap<&'a str, (BTreeSet<&'a str>, BTreeSet<&'a str>)>,
    BTreeSet<&'a str>,
);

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

    /// Returns the requirements of an app whose flake has no `component.toml`.
    #[must_use]
    pub fn without_file() -> Component {
        Component {
            memory: Component::MEMORY,
            runs: Runs::Placed,
            zones: false,
            settings: BTreeMap::new(),
            topics: BTreeMap::new(),
        }
    }
}

impl FromStr for Component {
    type Err = Error;

    fn from_str(text: &str) -> Result<Component, Error> {
        parse(text, Component::FILE)
    }
}

fn memory<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let text = String::deserialize(deserializer)?;
    match text.parse::<ByteSize>() {
        Ok(size) => Ok(size.as_u64()),
        Err(_) => Err(de::Error::custom(ParseError::new(
            "size, as `64 MiB`",
            text,
        ))),
    }
}

fn topics<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<TopicName, Retention>, D::Error> {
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
