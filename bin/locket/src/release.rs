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
pub fn world(directory: &Path) -> Result<World> {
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
    use std::collections::BTreeMap;
    use std::path::Path;

    use expect_test::expect;

    use super::world;

    #[test]
    fn a_world_wit_resolves_to_its_imports_and_exports() {
        let components = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../components");
        let listed = std::fs::read_dir(&components).expect("the components");
        let worlds: BTreeMap<String, _> = listed
            .flatten()
            .filter(|entry| entry.path().join("world.wit").is_file())
            .map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                (name, world(&entry.path()).expect("the world resolves"))
            })
            .collect();
        expect![[r#"
            {
                "cloudflare": World {
                    imports: [
                        "wasi:http/types@0.3.2",
                        "wasi:http/client@0.3.2",
                        "wasi:config/store@0.2.0-rc.1",
                    ],
                    exports: [
                        "locket:dns/provider@1.0.0",
                        "locket:account/provider@1.0.0",
                    ],
                },
                "github": World {
                    imports: [
                        "wasi:http/types@0.3.2",
                        "wasi:http/client@0.3.2",
                        "wasi:config/store@0.2.0-rc.1",
                    ],
                    exports: [
                        "locket:account/provider@1.0.0",
                    ],
                },
                "google-cloud": World {
                    imports: [
                        "wasi:http/types@0.3.2",
                        "wasi:http/client@0.3.2",
                        "wasi:clocks/system-clock@0.3.2",
                        "wasi:config/store@0.2.0-rc.1",
                        "wasi:filesystem/types@0.3.2",
                        "wasi:filesystem/preopens@0.3.2",
                    ],
                    exports: [
                        "locket:machine/provider@1.0.0",
                        "locket:bucket/provider@1.0.0",
                        "locket:cost/provider@1.0.0",
                    ],
                },
                "hypervisor": World {
                    imports: [
                        "wasi:config/store@0.2.0-rc.1",
                        "wasi:clocks/system-clock@0.3.2",
                        "wasi:filesystem/types@0.3.2",
                        "wasi:filesystem/preopens@0.3.2",
                    ],
                    exports: [
                        "locket:machine/provider@1.0.0",
                    ],
                },
                "nix": World {
                    imports: [
                        "wasi:clocks/system-clock@0.3.2",
                        "wasi:filesystem/types@0.3.2",
                        "wasi:filesystem/preopens@0.3.2",
                        "wasi:config/store@0.2.0-rc.1",
                        "locket:keyvalue/store@0.1.0",
                        "locket:keyvalue/atomics@0.1.0",
                        "locket:proc/proc@1.0.0",
                    ],
                    exports: [
                        "locket:keyvalue/watcher@0.1.0",
                        "locket:nix/store@1.0.0",
                    ],
                },
                "nix-darwin": World {
                    imports: [
                        "wasi:clocks/system-clock@0.3.2",
                        "wasi:filesystem/types@0.3.2",
                        "wasi:filesystem/preopens@0.3.2",
                        "wasi:config/store@0.2.0-rc.1",
                        "locket:keyvalue/store@0.1.0",
                        "locket:keyvalue/atomics@0.1.0",
                        "locket:proc/proc@1.0.0",
                        "locket:nix/store@1.0.0",
                    ],
                    exports: [
                        "locket:keyvalue/watcher@0.1.0",
                    ],
                },
                "nixos": World {
                    imports: [
                        "wasi:clocks/system-clock@0.3.2",
                        "wasi:filesystem/types@0.3.2",
                        "wasi:filesystem/preopens@0.3.2",
                        "wasi:config/store@0.2.0-rc.1",
                        "locket:keyvalue/store@0.1.0",
                        "locket:keyvalue/atomics@0.1.0",
                        "locket:proc/proc@1.0.0",
                        "locket:nix/store@1.0.0",
                    ],
                    exports: [
                        "locket:keyvalue/watcher@0.1.0",
                    ],
                },
                "reverse-proxy": World {
                    imports: [
                        "wasi:sockets/types@0.3.2",
                        "wasi:http/types@0.3.2",
                        "wasi:http/handler@0.3.2",
                        "wasi:http/client@0.3.2",
                        "wasi:config/store@0.2.0-rc.1",
                        "wasi:clocks/system-clock@0.3.2",
                        "wasi:filesystem/types@0.3.2",
                        "wasi:filesystem/preopens@0.3.2",
                        "locket:keyvalue/store@0.1.0",
                        "locket:identity/identity@1.0.0",
                    ],
                    exports: [
                        "wasi:cli/run@0.3.2",
                        "wasi:http/handler@0.3.2",
                        "locket:keyvalue/watcher@0.1.0",
                    ],
                },
                "secrets": World {
                    imports: [
                        "wasi:config/store@0.2.0-rc.1",
                        "wasi:clocks/system-clock@0.3.2",
                        "wasi:filesystem/types@0.3.2",
                        "wasi:filesystem/preopens@0.3.2",
                        "locket:identity/identity@1.0.0",
                    ],
                    exports: [
                        "wasi:cli/run@0.3.2",
                        "locket:secrets/opener@1.0.0",
                    ],
                },
            }
        "#]]
        .assert_debug_eq(&worlds);
    }
}
