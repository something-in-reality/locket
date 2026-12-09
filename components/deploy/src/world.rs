//! A component's world, resolved from the WIT files of its directory as `wit-parser` resolves a
//! directory: the package of its own `*.wit`, and each package of its `deps/`.

use std::collections::BTreeMap;

use locket::schema::declaration::World;
use wit_parser::{Resolve, SourceMap, WorldItem, WorldKey};

/// The directory of a package's dependencies, beside its own files.
pub const DEPS: &str = "deps";

/// The WIT files of a directory, each by its path relative to the directory: `world.wit`,
/// `deps/cli.wit`, `deps/keyvalue/store.wit`.
pub type Files = BTreeMap<String, String>;

/// Returns the world of the package `files` hold: the interfaces its one world imports and
/// exports, each as WIT names it, with its version.
///
/// Each file at the top is of the package; each `deps/<name>.wit` is a package of its own, and
/// the files of each `deps/<name>/` are one package. Each package is resolved after the packages
/// it uses, and the world is elaborated: it imports each interface its imports and exports use.
/// An imported interface with no function, types alone, is no import of the world: the kernel
/// links it empty.
///
/// # Errors
///
/// Returns what `wit-parser` reports: a file that does not parse, a package used that no file
/// states, or a package that states no world or several.
pub fn world(files: &Files) -> Result<World, String> {
    let mut main = SourceMap::new();
    let mut deps: BTreeMap<&str, SourceMap> = BTreeMap::new();
    for (path, text) in files {
        match path
            .strip_prefix(DEPS)
            .and_then(|path| path.strip_prefix('/'))
        {
            None => main.push_str(path, text.as_str()),
            Some(dep) => {
                let package = dep.split_once('/').map_or(dep, |(directory, _)| directory);
                deps.entry(package)
                    .or_default()
                    .push_str(path, text.as_str());
            }
        }
    }
    let parse = |map: SourceMap| map.parse().map_err(|(map, error)| error.render(&map));
    let main = parse(main)?;
    let deps = deps
        .into_values()
        .map(parse)
        .collect::<Result<Vec<_>, _>>()?;
    let mut resolve = Resolve::default();
    let package = resolve
        .push_groups(main, deps)
        .map_err(|error| error.to_string())?;
    let world = resolve
        .select_world(&[package], None)
        .map_err(|error| format!("{error:#}"))?;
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
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    use super::*;

    /// Returns the files of `entries`, each a path and its text.
    fn files(entries: &[(&str, &str)]) -> Files {
        entries
            .iter()
            .map(|&(path, text)| (path.to_owned(), text.to_owned()))
            .collect()
    }

    /// Returns the WIT files of the directory `directory`, each link followed.
    fn read(directory: &Path) -> Files {
        let wit = |directory: &Path| -> Vec<PathBuf> {
            let entries = std::fs::read_dir(directory).expect("the directory reads");
            let paths = entries.map(|entry| entry.expect("an entry").path());
            paths
                .filter(|path| path.is_file() && path.extension().is_some_and(|e| e == "wit"))
                .collect()
        };
        let text = |path: &Path| std::fs::read_to_string(path).expect("the file reads");
        let relative = |path: &Path| {
            path.strip_prefix(directory)
                .expect("a path of the directory")
                .display()
                .to_string()
        };
        let mut files = Files::new();
        for path in wit(directory) {
            files.insert(relative(&path), text(&path));
        }
        let deps = directory.join(DEPS);
        for entry in std::fs::read_dir(&deps).expect("`deps/` reads") {
            let path = entry.expect("an entry").path();
            let paths = if path.is_dir() {
                wit(&path)
            } else {
                vec![path]
            };
            for path in paths
                .into_iter()
                .filter(|path| path.extension().is_some_and(|e| e == "wit"))
            {
                files.insert(relative(&path), text(&path));
            }
        }
        files
    }

    /// Returns the world `wit-parser` resolves of the directory `directory` from the filesystem.
    fn resolved(directory: &Path) -> World {
        let mut resolve = Resolve::default();
        let (package, _) = resolve.push_dir(directory).expect("the directory resolves");
        let world = resolve.select_world(&[package], None).expect("one world");
        let world = &resolve.worlds[world];
        let interface = |(key, item): (&WorldKey, &WorldItem)| match item {
            WorldItem::Interface { id, .. } if !resolve.interfaces[*id].functions.is_empty() => {
                Some(resolve.name_world_key(key))
            }
            _ => None,
        };
        let export = |(key, item): (&WorldKey, &WorldItem)| {
            matches!(item, WorldItem::Interface { .. }).then(|| resolve.name_world_key(key))
        };
        World {
            imports: world.imports.iter().filter_map(interface).collect(),
            exports: world.exports.iter().filter_map(export).collect(),
        }
    }

    /// Returns `world`'s imports and exports, each as a set.
    fn sets(world: World) -> (BTreeSet<String>, BTreeSet<String>) {
        (
            world.imports.into_iter().collect(),
            world.exports.into_iter().collect(),
        )
    }

    #[test]
    fn a_world_names_each_interface_it_imports_and_exports_with_its_package_and_version() {
        let files = files(&[
            (
                "world.wit",
                "package app:site; interface pages { f: func(); } world site { import c:d/e@1.0.0; export pages; }",
            ),
            (
                "deps/c.wit",
                "package c:d@1.0.0; interface e { f: func(); }",
            ),
        ]);
        let expected = World {
            imports: vec!["c:d/e@1.0.0".into()],
            exports: vec!["app:site/pages".into()],
        };
        assert_eq!(world(&files), Ok(expected));
    }

    #[test]
    fn the_files_of_a_directory_of_deps_are_one_package_and_an_interface_of_types_alone_is_none_of_the_world()
     {
        let files = files(&[
            (
                "world.wit",
                "package app:site; world site { import g:h/i@1.0.0; }",
            ),
            (
                "deps/g/i.wit",
                "package g:h@1.0.0; interface i { use j.{t}; f: func(v: t); }",
            ),
            (
                "deps/g/j.wit",
                "package g:h@1.0.0; interface j { type t = u8; }",
            ),
        ]);
        let (imports, _) = sets(world(&files).expect("the world"));
        assert_eq!(imports, BTreeSet::from(["g:h/i@1.0.0".to_owned()]));
    }

    #[test]
    fn a_package_no_file_states_or_a_second_world_is_refused() {
        let unstated = files(&[(
            "world.wit",
            "package app:site; world site { import c:d/e@1.0.0; }",
        )]);
        assert!(world(&unstated).is_err());
        let two = files(&[("world.wit", "package app:site; world a {} world b {}")]);
        assert!(world(&two).is_err());
    }

    #[test]
    fn each_of_this_tree_s_components_resolves_as_wit_parser_resolves_its_directory() {
        let components = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        for name in ["deploy", "nix", "nix-cache", "reverse-proxy"] {
            let directory = components.join(name);
            let world =
                world(&read(&directory)).unwrap_or_else(|error| panic!("`{name}`: {error}"));
            assert_eq!(sets(world), sets(resolved(&directory)), "`{name}`");
        }
    }
}
