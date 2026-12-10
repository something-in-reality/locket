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
use schema::declaration::World;
use wit_parser::{Resolve, WorldItem, WorldKey};

/// The file of a component's WebAssembly in its directory of the release.
pub const WASM: &str = "component.wasm";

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
    let world = resolve
        .select_world(&[package], None)
        .with_context(|| format!("`{}` states no one world", directory.display()))?;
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
    use super::*;

    // A component of the release states the world of its source and its `component.toml`; a
    // directory with no WebAssembly is none.
    #[test]
    fn a_component_of_the_release_states_its_world_and_component_toml() {
        let directory = tempfile::tempdir().expect("a directory");
        let component = directory.path().join("greeter");
        std::fs::create_dir_all(component.join("deps")).expect("a directory");
        std::fs::create_dir_all(directory.path().join("other")).expect("a directory");
        std::fs::write(component.join(WASM), b"\0asm").expect("the WebAssembly");
        std::fs::write(component.join(Component::FILE), "memory = \"1 MiB\"").expect("its file");
        std::fs::write(
            component.join("deps/greet.wit"),
            "package test:greet@1.0.0;\ninterface greet {\n    hello: func() -> string;\n}\n",
        )
        .expect("a dependency");
        std::fs::write(
            component.join("world.wit"),
            "package test:greeter;\nworld greeter {\n    export test:greet/greet@1.0.0;\n}\n",
        )
        .expect("its world");
        let release = Release {
            components: directory.path().into(),
            flake: None,
        };
        let stated = release.stated().expect("it reads");
        assert_eq!(stated.keys().collect::<Vec<_>>(), ["greeter"]);
        let greeter = &stated[&Name::from_static("greeter")];
        assert_eq!(
            greeter.world,
            World {
                imports: Vec::new(),
                exports: vec!["test:greet/greet@1.0.0".into()]
            }
        );
        assert_eq!(greeter.component.memory, 1 << 20);
    }
}
