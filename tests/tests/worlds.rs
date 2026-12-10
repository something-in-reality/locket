//! Each component of the release is its world: what it imports and exports, built, is what its
//! `world.wit` states.

use std::collections::BTreeSet;
use std::path::PathBuf;

use wit_parser::decoding::{DecodedWasm, decode};
use wit_parser::{Resolve, WorldId, WorldItem, WorldKey};

/// The interfaces a world imports and exports.
type Interfaces = (BTreeSet<String>, BTreeSet<String>);

/// Returns the interfaces `world` of `resolve` imports and exports that hold a function, but
/// `wasi:cli`, `wasi:clocks` and `wasi:random`, which the kernel serves to every component and
/// Rust's std imports.
fn interfaces(resolve: &Resolve, world: WorldId) -> Interfaces {
    let served = ["wasi:cli/", "wasi:clocks/", "wasi:random/"];
    let world = &resolve.worlds[world];
    let named = |(key, item): (&WorldKey, &WorldItem)| match item {
        WorldItem::Interface { id, .. } if !resolve.interfaces[*id].functions.is_empty() => {
            let name = resolve.name_world_key(key);
            (!served.iter().any(|package| name.starts_with(package))).then_some(name)
        }
        _ => None,
    };
    let imports = world.imports.iter().filter_map(named).collect();
    let exports = world.exports.iter().filter_map(named).collect();
    (imports, exports)
}

#[test]
fn each_built_component_imports_and_exports_exactly_what_its_world_wit_states() {
    let release = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/components");
    for name in locket_test::release_components() {
        let directory = release.join(&name);
        let wasm = std::fs::read(directory.join(locket_cli::release::WASM)).expect("built");
        let DecodedWasm::Component(resolve, world) = decode(&wasm).expect("a component") else {
            panic!("`{name}` is no component");
        };
        let built = interfaces(&resolve, world);
        let mut stated = Resolve::default();
        let (package, _) = stated.push_dir(&directory).expect("the world resolves");
        let world = stated.select_world(&[package], None).expect("one world");
        assert_eq!(
            built,
            interfaces(&stated, world),
            "`{name}`: built, then stated"
        );
    }
}
