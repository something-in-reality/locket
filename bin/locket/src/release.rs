//! [`Release`]: the components the command is installed with, and the flake it is built from.
//!
//! The release's directory of components holds, for each, `<name>/component.wasm` beside the
//! `world.wit`, `deps/` and `component.toml` of its source, which state it ([`Release::stated`]):
//! the kernel reads the WebAssembly from there. Its flake's `packages.<platform>.image` is each
//! Linux platform's base image, which a deploy realises where it makes a machine.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use manifest::{Component, Stated};
use schema::Name;
use schema::declaration::{WASM, World};
use wit_parser::{PackageId, Resolve, WorldItem, WorldKey};

/// The components the command is installed with, and the flake it is built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The directory of the components, each `<name>/`.
    pub components: PathBuf,
    /// The flake reference of the release; `None` for a command built outside nix.
    pub flake: Option<String>,
}

impl Release {
    /// Returns the name and directory of each component of the release: each directory of
    /// `components` that holds a `component.wasm`.
    fn each(&self) -> Result<Vec<(Name, PathBuf)>> {
        let listed = std::fs::read_dir(&self.components)
            .with_context(|| format!("failed to read `{}`", self.components.display()))?;
        let mut each = Vec::new();
        for entry in listed {
            let directory = entry
                .with_context(|| format!("failed to read `{}`", self.components.display()))?
                .path();
            if !directory.join(WASM).is_file() {
                continue;
            }
            let file = directory.file_name().unwrap_or_default().to_string_lossy();
            let name = file
                .parse()
                .with_context(|| format!("`{}` is no component's name", directory.display()))?;
            each.push((name, directory));
        }
        each.sort();
        Ok(each)
    }

    /// Returns what each component of the release states: its world and its `component.toml`.
    ///
    /// # Errors
    ///
    /// Returns an error where the directory does not read, a `world.wit` does not resolve, or a
    /// `component.toml` does not read or parse.
    pub fn stated(&self) -> Result<BTreeMap<Name, Stated>> {
        let mut stated = BTreeMap::new();
        for (name, directory) in self.each()? {
            let world = world(&directory)?;
            let path = directory.join(Component::FILE);
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("failed to read `{}`", path.display()))?;
            let component = text
                .parse::<Component>()
                .with_context(|| format!("invalid `{}`", path.display()))?;
            stated.insert(name, Stated { world, component });
        }
        Ok(stated)
    }
}

/// Returns the interfaces the one world of the package in `directory` imports and exports, as its
/// `world.wit` and `deps/` resolve.
///
/// # Errors
///
/// Returns wit-parser's error where the package does not resolve or states no one world.
pub(crate) fn world(directory: &Path) -> Result<World> {
    let mut resolve = Resolve::default();
    let (package, _) = resolve
        .push_dir(directory)
        .with_context(|| format!("`{}` does not resolve", directory.display()))?;
    resolved(&resolve, package)
        .with_context(|| format!("`{}` states no one world", directory.display()))
}

/// Returns the interfaces the one world of `package` of `resolve` imports and exports: each
/// imported interface that holds a function, and each exported interface.
///
/// # Errors
///
/// Returns wit-parser's error where the package states no one world.
fn resolved(resolve: &Resolve, package: PackageId) -> Result<World> {
    let world = resolve.select_world(&[package], None)?;
    let world = &resolve.worlds[world];
    // An imported interface with no function is types alone: the kernel links it empty, and it is
    // no import of the world. An export is the world's whatever it holds: it states what the
    // component is.
    let interface = |(key, item): (&WorldKey, &WorldItem)| match item {
        WorldItem::Interface { id, .. } if !resolve.interfaces[*id].functions.is_empty() => {
            Some(resolve.name_world_key(key))
        }
        _ => None,
    };
    let export = |(key, item): (&WorldKey, &WorldItem)| {
        matches!(item, WorldItem::Interface { .. }).then(|| resolve.name_world_key(key))
    };
    Ok(World {
        imports: world.imports.iter().filter_map(interface).collect(),
        exports: world.exports.iter().filter_map(export).collect(),
    })
}

#[cfg(test)]
mod tests {
    use schema::declaration::World;
    use wit_parser::Resolve;

    use super::resolved;

    /// A package's interfaces: one of types alone, and two that each hold a function.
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

    /// Returns the world `world` of a package of [`INTERFACES`], as [`resolved`] reads it.
    fn resolve(world: &str) -> World {
        let mut resolve = Resolve::default();
        let text = format!("{INTERFACES}\n{world}");
        let package = resolve
            .push_str("example.wit", &text)
            .expect("the package resolves");
        resolved(&resolve, package).expect("one world")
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
}
