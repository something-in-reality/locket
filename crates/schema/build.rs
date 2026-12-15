//! Generates the request type of each function of locket's own interfaces from their WIT, as
//! [`requests`] writes them. The requests of an interface are written to
//! `<package>/<interface>.rs` in `OUT_DIR`, as a separate module named after the interface, whose
//! items are re-exported by the module that includes the file.

use std::path::{Path, PathBuf};

use wit_parser::Resolve;

mod requests;

/// The WIT packages of the requests, each listed after the packages it uses.
const PACKAGES: [&str; 5] = [
    "component.wit",
    "infrastructure.wit",
    "kernel.wit",
    "shell.wit",
    "nix.wit",
];

/// Where the requests find their types: each record, variant, enum and flags is wit-bindgen's,
/// in `crate::provider::bindings`, except the types `schema` defines itself.
const TYPES: requests::Types<'static> = requests::Types {
    request: "crate::Request",
    bindings: "crate::provider::bindings",
    own: &[
        (
            "locket:kernel/kernel@2.0.0",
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
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../locket/wit");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets `OUT_DIR`"));
    let mut resolve = Resolve::default();
    for package in PACKAGES {
        let path = directory.join(package);
        println!("cargo::rerun-if-changed={}", path.display());
        resolve
            .push_file(&path)
            .unwrap_or_else(|error| panic!("`{package}` does not resolve: {error:#}"));
    }
    for (_, package) in &resolve.packages {
        let directory = out.join(&package.name.name);
        std::fs::create_dir_all(&directory)
            .unwrap_or_else(|error| panic!("`{}` is not made: {error}", directory.display()));
        for (name, interface) in &package.interfaces {
            let module = name.replace('-', "_");
            let requests = TYPES.requests(&resolve, *interface);
            let written = format!(
                "#[allow(clippy::module_inception, reason = \"the requests of the interface `{name}`\")]\n\
                 mod {module} {{\n{requests}}}\n\npub use {module}::*;\n"
            );
            let file = directory.join(format!("{name}.rs"));
            std::fs::write(&file, written)
                .unwrap_or_else(|error| panic!("`{}` is not written: {error}", file.display()));
        }
    }
}
