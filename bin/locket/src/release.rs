//! [`Release`], the set of components installed with the command.
//!
//! For each component, the release's components directory contains `<name>/component.wasm` next
//! to the `world.wit`, `deps/` and `component.toml` from its source, which declare the component
//! ([`Release::definitions`]). The kernel reads the WebAssembly from there.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use manifest::{Component, Definition};
use schema::Name;
use schema::declaration::{WASM, World};
use wit_parser::{PackageId, Resolve, WorldItem, WorldKey};

/// The components the command is installed with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The directory that contains a `<name>/` directory for each component.
    pub components: PathBuf,
}

impl Release {
    /// Returns the name and directory of each component in the release, which is each directory
    /// in `components` that contains a `component.wasm`.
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
                .with_context(|| format!("invalid component name `{}`", directory.display()))?;
            each.push((name, directory));
        }
        each.sort();
        Ok(each)
    }

    /// Returns the declaration of each component in the release: its world and its
    /// `component.toml`.
    ///
    /// # Errors
    ///
    /// Returns an error if the directory cannot be read, a `world.wit` does not resolve, or a
    /// `component.toml` cannot be read or parsed.
    pub fn definitions(&self) -> Result<BTreeMap<Name, Definition>> {
        let mut definitions = BTreeMap::new();
        for (name, directory) in self.each()? {
            let world = world(&directory)?;
            let path = directory.join(Component::FILE);
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("failed to read `{}`", path.display()))?;
            let component = text
                .parse::<Component>()
                .with_context(|| format!("invalid `{}`", path.display()))?;
            definitions.insert(name, Definition { world, component });
        }
        Ok(definitions)
    }
}

/// Returns the interfaces imported and exported by the single world of the package in
/// `directory`, as resolved from its `world.wit` and `deps/`.
///
/// # Errors
///
/// Returns wit-parser's error if the package does not resolve or does not declare exactly one
/// world.
pub(crate) fn world(directory: &Path) -> Result<World> {
    let mut resolve = Resolve::default();
    let (package, _) = resolve
        .push_dir(directory)
        .with_context(|| format!("failed to resolve WIT in `{}`", directory.display()))?;
    resolved(&resolve, package)
        .with_context(|| format!("expected exactly one world in `{}`", directory.display()))
}

/// Returns the interfaces imported and exported by the single world of `package` in `resolve`:
/// each imported interface that has at least one function, and each exported interface.
///
/// # Errors
///
/// Returns wit-parser's error if the package does not declare exactly one world.
fn resolved(resolve: &Resolve, package: PackageId) -> Result<World> {
    let world = resolve.select_world(&[package], None)?;
    let world = &resolve.worlds[world];
    // An imported interface with no functions contains only types: the kernel links it empty,
    // and it is not counted as an import of the world. An exported interface is always counted,
    // whatever it contains, because it declares what the component provides.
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

    /// Returns the world `world` of a package containing [`INTERFACES`], as read by
    /// [`resolved`].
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
