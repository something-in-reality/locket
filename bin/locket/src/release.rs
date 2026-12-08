//! [`Release`]: the components and the images the command is installed with.
//!
//! The release's directory of components holds, for each, `<name>/component.wasm` beside the
//! `world.wit`, `deps/` and `component.toml` of its source. A component `locket.toml` places
//! without a `source` is of the release: its WebAssembly is the release's, named by its hash, and
//! what it states is read here. Its directory of images holds each Linux platform's base image,
//! `<platform>.raw.zst`, which a provider makes a machine from.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use locket::Hash;
use locket::blob::Object;
use locket::declaration::{Platform, World};
use manifest::{Requirements, Stated};
use wit_parser::{Resolve, WorldItem, WorldKey};

/// The file of a component's WebAssembly in its directory of the release.
pub const WASM: &str = "component.wasm";

/// The components and images the command is installed with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The directory of the components, each `<name>/`.
    pub components: PathBuf,
    /// The directory of the images, each `<platform>.raw.zst`.
    pub images: PathBuf,
}

impl Release {
    /// Returns the directory of the component `name`.
    fn directory(&self, name: &str) -> PathBuf {
        self.components.join(name)
    }

    /// Returns what the release's component `name` states, or `None` where the release has no
    /// such component.
    ///
    /// # Errors
    ///
    /// Returns an error where its `world.wit` does not resolve, or its `component.toml` does not
    /// read or parse.
    pub fn stated(&self, name: &str) -> Result<Option<Stated>> {
        let directory = self.directory(name);
        if !directory.join(WASM).is_file() {
            return Ok(None);
        }
        let world = world(&directory)?;
        let path = directory.join(Requirements::FILE);
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("failed to read `{}`", path.display()))?;
        let requirements = text
            .parse::<Requirements>()
            .with_context(|| format!("invalid `{}`", path.display()))?;
        Ok(Some(Stated {
            world,
            requirements,
        }))
    }

    /// Returns the blob of the release's component `name`: the hash and size of its WebAssembly.
    ///
    /// # Errors
    ///
    /// Returns an error where its `component.wasm` does not read.
    pub fn object(&self, name: &str) -> Result<Object> {
        let path = self.directory(name).join(WASM);
        let bytes =
            std::fs::read(&path).with_context(|| format!("failed to read `{}`", path.display()))?;
        Ok(Object {
            hash: Hash::of(&bytes),
            size: bytes.len() as u64,
        })
    }

    /// Returns the file name of the image of `platform` in the directory of images.
    pub fn image(platform: Platform) -> String {
        format!("{}.raw.zst", platform.as_str())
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
    let interface = |(key, item): (&WorldKey, &WorldItem)| {
        matches!(item, WorldItem::Interface { .. }).then(|| resolve.name_world_key(key))
    };
    Ok(World {
        imports: world.imports.iter().filter_map(interface).collect(),
        exports: world.exports.iter().filter_map(interface).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // A component of the release states the world of its source and its `component.toml`, and
    // is named by the hash of its WebAssembly; one the release lacks is none.
    #[test]
    fn a_component_of_the_release_states_its_world_and_requirements() {
        let directory = tempfile::tempdir().expect("a directory");
        let component = directory.path().join("greeter");
        std::fs::create_dir_all(component.join("deps")).expect("a directory");
        std::fs::write(component.join(WASM), b"\0asm").expect("the WebAssembly");
        std::fs::write(component.join(Requirements::FILE), "memory = \"1 MiB\"").expect("its file");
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
        let stated = release
            .stated("greeter")
            .expect("it reads")
            .expect("it is of the release");
        assert_eq!(
            stated.world,
            World {
                imports: Vec::new(),
                exports: vec!["test:greet/greet@1.0.0".into()]
            }
        );
        assert_eq!(stated.requirements.memory, 1 << 20);
        assert_eq!(
            release.object("greeter").expect("it reads"),
            Object {
                hash: Hash::of(b"\0asm"),
                size: 4
            }
        );
        assert_eq!(release.stated("other").expect("it reads"), None);
        assert_eq!(
            Release::image(Platform::Aarch64Linux),
            "aarch64-linux.raw.zst"
        );
    }
}
