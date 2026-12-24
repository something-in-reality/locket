//! Embeds locket's WIT root (`core/locket/wit`), against which a component's world resolves:
//! writes `wit.rs` to `OUT_DIR`, the constant `ROOT`, each package of the root after the packages
//! it uses, as the name and text of each of its files.

#![expect(clippy::panic, reason = "a build script fails the build by panicking")]

use std::env;
use std::fmt::Write as _;
use std::path::PathBuf;

use wit_parser::Resolve;

fn main() {
    let folder = |name| PathBuf::from(env::var_os(name).expect("cargo sets it"));
    let root = folder("CARGO_MANIFEST_DIR").join("../locket/wit");
    let root = root
        .canonicalize()
        .unwrap_or_else(|error| panic!("`{}` is not found: {error}", root.display()));
    let out = folder("OUT_DIR");
    println!("cargo::rerun-if-changed={}", root.display());
    let mut resolve = Resolve::default();
    let (_, sources) = resolve
        .push_dir(&root)
        .unwrap_or_else(|error| panic!("the WIT root does not resolve: {error:#}"));
    let mut packages = String::new();
    for (id, _) in &resolve.packages {
        let files = sources.package_paths(id).expect("a package of the root");
        packages.push_str("    &[\n");
        for path in files {
            let name = path.strip_prefix(&root).expect("a file of the root");
            writeln!(
                packages,
                "        ({:?}, include_str!({:?})),",
                name.display().to_string(),
                path.display().to_string(),
            )
            .expect("a string is written");
        }
        packages.push_str("    ],\n");
    }
    let written = format!(
        "/// Locket's WIT root: each package, after the packages it uses, as the name and text of\n\
         /// each of its files.\n\
         const ROOT: &[&[(&str, &str)]] = &[\n{packages}];\n"
    );
    let file = out.join("wit.rs");
    std::fs::write(&file, written)
        .unwrap_or_else(|error| panic!("`{}` is not written: {error}", file.display()));
}
