//! A world's lines: each interface a `world.wit` imports or exports, read without resolving the
//! packages it names.

use std::fmt;
use std::path::Path;

use wit_parser::{AstItem, PackageName, UnresolvedPackageGroup, WorldKey};

/// Whether a world imports or exports an interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Direction {
    Import,
    Export,
}

/// One of the five interfaces of a named package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Plug {
    Ask,
    Answer,
    Publish,
    Handle,
    Read,
}

impl Plug {
    /// Returns the plug interface named `interface`, if it is one.
    pub fn from_interface(interface: &str) -> Option<Plug> {
        Some(match interface {
            "ask" => Plug::Ask,
            "answer" => Plug::Answer,
            "publish" => Plug::Publish,
            "handle" => Plug::Handle,
            "read" => Plug::Read,
            _ => return None,
        })
    }
}

/// An interface a world imports or exports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub direction: Direction,
    pub package: PackageName,
    pub interface: String,
}

impl Line {
    /// Returns the interface's name as the component model writes it: `ns:pkg/iface@version`.
    pub fn name(&self) -> String {
        let PackageName { namespace, name, version } = &self.package;
        match version {
            Some(version) => format!("{namespace}:{name}/{}@{version}", self.interface),
            None => format!("{namespace}:{name}/{}", self.interface),
        }
    }

    /// Returns whether the line is a WASI interface.
    pub fn is_wasi(&self) -> bool {
        self.package.namespace == "wasi"
    }

    /// Returns the plug interface the line is, for a package outside WASI.
    pub fn plug(&self) -> Option<Plug> {
        (!self.is_wasi()).then(|| Plug::from_interface(&self.interface)).flatten()
    }

    /// Returns the package's identity, its name and major version: `ns:pkg@major`.
    pub fn identity(&self) -> String {
        identity(&self.package)
    }
}

impl fmt::Display for Line {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let direction = match self.direction {
            Direction::Import => "import",
            Direction::Export => "export",
        };
        write!(f, "{direction} {}", self.name())
    }
}

/// Returns a package's identity, its name and major version: `ns:pkg@major`.
pub fn identity(package: &PackageName) -> String {
    let PackageName { namespace, name, version } = package;
    match version {
        Some(version) => format!("{namespace}:{name}@{}", version.major),
        None => format!("{namespace}:{name}"),
    }
}

/// Returns the name an import or export of a component is matched by, as wasmtime's linker
/// matches versions: `ns:pkg/iface@1` for 1.x.y, `ns:pkg/iface@0.3` for 0.3.x, and the name
/// itself otherwise.
pub fn key(name: &str) -> String {
    let Some((base, version)) = name.split_once('@') else {
        return name.to_owned();
    };
    let mut parts = version.splitn(3, '.');
    let (Some(major), Some(minor), Some(_)) = (parts.next(), parts.next(), parts.next()) else {
        return name.to_owned();
    };
    if version.contains('-') {
        name.to_owned()
    } else if major != "0" {
        format!("{base}@{major}")
    } else if minor != "0" {
        format!("{base}@0.{minor}")
    } else {
        name.to_owned()
    }
}

/// A world as its file states it: its package, its name, and its lines.
#[derive(Debug, Clone)]
pub struct World {
    pub package: PackageName,
    pub name: String,
    pub lines: Vec<Line>,
}

impl World {
    /// Parses the one world of `source`, read from `path`, whose every line names an interface
    /// of another package.
    pub fn parse(path: &Path, source: &str) -> Result<World, String> {
        let group = UnresolvedPackageGroup::parse(path, source)
            .map_err(|(map, error)| error.render(&map))?;
        let package = group.main;
        let mut interfaces = std::collections::HashMap::new();
        for (dep, items) in &package.foreign_deps {
            for (interface, (item, _)) in items {
                if let AstItem::Interface(id) = item {
                    interfaces.insert(*id, (dep.clone(), interface.clone()));
                }
            }
        }
        let mut worlds = package.worlds.iter();
        let (Some((_, world)), None) = (worlds.next(), worlds.next()) else {
            return Err(format!("`{}` states more or less than one world", path.display()));
        };
        if !world.includes.is_empty() {
            return Err("a world's `include` is not read".to_owned());
        }
        let mut lines = Vec::new();
        let items = [(Direction::Import, &world.imports), (Direction::Export, &world.exports)];
        for (direction, items) in items {
            for key in items.keys() {
                let WorldKey::Interface(id) = key else {
                    return Err(format!("`{}` is not an interface of a package", key_name(key)));
                };
                let Some((dep, interface)) = interfaces.get(id) else {
                    return Err("an interface of the world's own package is not read".to_owned());
                };
                lines.push(Line {
                    direction,
                    package: dep.clone(),
                    interface: interface.clone(),
                });
            }
        }
        Ok(World {
            package: package.name,
            name: world.name.clone(),
            lines,
        })
    }

    /// Reads and parses the world at `path`.
    pub fn read(path: &Path) -> Result<World, String> {
        let source = std::fs::read_to_string(path)
            .map_err(|error| format!("failed to read `{}`: {error}", path.display()))?;
        World::parse(path, &source)
    }
}

fn key_name(key: &WorldKey) -> String {
    match key {
        WorldKey::Name(name) => name.clone(),
        WorldKey::Interface(_) => "an interface".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A world's lines are read without the packages they name.
    #[test]
    fn reads_lines_without_resolving_packages() {
        let world = World::parse(
            Path::new("world.wit"),
            "package component:site;\n\
             world site {\n\
                 import scraper:listings/read@1.0.0;\n\
                 import wasi:clocks/monotonic-clock@0.3.0;\n\
                 export scraper:listings/handle@1.0.0;\n\
             }\n",
        )
        .unwrap();
        let lines: Vec<String> = world.lines.iter().map(Line::to_string).collect();
        assert_eq!(
            lines,
            [
                "import scraper:listings/read@1.0.0",
                "import wasi:clocks/monotonic-clock@0.3.0",
                "export scraper:listings/handle@1.0.0",
            ]
        );
        assert_eq!(world.lines[0].plug(), Some(Plug::Read));
        assert_eq!(world.lines[1].plug(), None);
        assert_eq!(world.lines[0].identity(), "scraper:listings@1");
    }

    // A name's key is its version's compatible track, as wasmtime's linker matches it.
    #[test]
    fn keys_follow_semver_tracks() {
        assert_eq!(key("proof:echo/ask@1.0.0"), "proof:echo/ask@1");
        assert_eq!(key("wasi:cli/run@0.3.2"), "wasi:cli/run@0.3");
        assert_eq!(key("wasi:cli/run@0.3.0"), "wasi:cli/run@0.3");
        assert_eq!(key("a:b/c@0.0.1"), "a:b/c@0.0.1");
        assert_eq!(key("a:b/c@0.3.0-rc.1"), "a:b/c@0.3.0-rc.1");
    }
}
