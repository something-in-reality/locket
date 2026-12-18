//! Generates, from locket's WIT root (`crates/locket/wit`), the request type of each function of
//! the interfaces of [`REQUESTS`], as [`requests`] writes them. The requests of an interface are
//! written to `<package>/<interface>.rs` in `OUT_DIR`, as the module `<interface>_requests`,
//! whose items are re-exported by the module that includes the file.

#![expect(clippy::panic, reason = "a build script fails the build by panicking")]

use std::path::{Path, PathBuf};

use heck::ToSnakeCase;
use wit_parser::Resolve;

mod requests;

/// The packages of the root whose functions are requests that the crate carries.
const REQUESTS: [&str; 4] = ["kernel", "infrastructure", "shell", "nix"];

/// Where the requests find their types: each record, variant, enum and flags is wit-bindgen's,
/// in `crate::provider::bindings`, except the types `schema` defines itself.
const TYPES: requests::Types<'static> = requests::Types {
    request: "crate::Request",
    bindings: "crate::provider::bindings",
    own: &[
        (
            "locket:kernel/host@3.0.0",
            "signed",
            "crate::declaration::Signed",
        ),
        (
            "locket:nix/store@3.0.0",
            "store-path",
            "crate::nix::StorePath",
        ),
    ],
};

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../locket/wit");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets `OUT_DIR`"));
    println!("cargo::rerun-if-changed={}", root.display());
    let mut resolve = Resolve::default();
    resolve
        .push_dir(&root)
        .unwrap_or_else(|error| panic!("the WIT root does not resolve: {error:#}"));

    for (_, package) in &resolve.packages {
        if package.name.namespace != "locket" || !REQUESTS.contains(&package.name.name.as_str()) {
            continue;
        }
        let directory = out.join(&package.name.name);
        std::fs::create_dir_all(&directory)
            .unwrap_or_else(|error| panic!("`{}` is not made: {error}", directory.display()));
        for (name, interface) in &package.interfaces {
            let module = format!("{}_requests", name.to_snake_case());
            let requests = TYPES.requests(&resolve, *interface);
            let written = format!("mod {module} {{\n{requests}}}\n\npub use {module}::*;\n");
            write(&directory.join(format!("{name}.rs")), &written);
        }
    }
}

/// Writes `contents` to `path`.
fn write(path: &Path, contents: &str) {
    std::fs::write(path, contents)
        .unwrap_or_else(|error| panic!("`{}` is not written: {error}", path.display()));
}
