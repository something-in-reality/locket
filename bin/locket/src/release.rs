//! [`Release`]: the components and the images the command is installed with.
//!
//! The release's directory of components holds, for each, `<name>/component.wasm` beside the
//! `world.wit`, `deps/` and `component.toml` of its source: what it states ([`Release::stated`])
//! and its WebAssembly, named by its hash ([`Release::objects`]). Its directory of images holds
//! each Linux platform's base image, named by [`manifest::image`], which a provider makes a
//! machine from.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use manifest::{Component, Stated};
use schema::blob::Object;
use schema::declaration::World;
use schema::{Hash, Name};
use wit_parser::{Resolve, WorldItem, WorldKey};

/// The file of a component's WebAssembly in its directory of the release.
pub const WASM: &str = "component.wasm";

/// The components and images the command is installed with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The directory of the components, each `<name>/`.
    pub components: PathBuf,
    /// The directory of the images.
    pub images: PathBuf,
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

    /// Returns the blob of each component of the release: the hash and size of its WebAssembly.
    ///
    /// # Errors
    ///
    /// Returns an error where a `component.wasm` does not read.
    pub fn objects(&self) -> Result<BTreeMap<Name, Object>> {
        let mut objects = BTreeMap::new();
        for (name, directory) in self.each()? {
            let path = directory.join(WASM);
            let bytes = std::fs::read(&path)
                .with_context(|| format!("failed to read `{}`", path.display()))?;
            let object = Object {
                hash: Hash::of(&bytes),
                size: bytes.len() as u64,
            };
            objects.insert(name, object);
        }
        Ok(objects)
    }
}

/// Returns the interfaces the one world of the package in `directory` imports and exports, as its
/// `world.wit` and `deps/` resolve.
///
/// # Errors
///
/// Returns wit-parser's error where the package does not resolve or states no one world.
fn world(directory: &Path) -> Result<World> {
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

    // A component of the release states the world of its source and its `component.toml`, and
    // is named by the hash of its WebAssembly; a directory with no WebAssembly is none.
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
            images: directory.path().into(),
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
        assert_eq!(
            release.objects().expect("it reads"),
            BTreeMap::from([(
                Name::from_static("greeter"),
                Object {
                    hash: Hash::of(b"\0asm"),
                    size: 4
                }
            )])
        );
    }
}
