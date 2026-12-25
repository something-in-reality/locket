//! Finds the stand-in of each provider: the module `stand_in` in the folder of each of locket's own, and each
//! of `stand_ins`, those of the providers that are made up.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::{env, fs, io};

fn main() -> io::Result<()> {
    let folder = |name| PathBuf::from(env::var_os(name).expect("cargo sets it"));
    let mut found = Vec::new();
    for (root, module) in [
        ("../../providers", "stand_in/mod.rs"),
        ("stand_ins", "mod.rs"),
    ] {
        let root = folder("CARGO_MANIFEST_DIR").join(root);
        println!("cargo::rerun-if-changed={}", root.display());
        for folder in fs::read_dir(root)? {
            let folder = folder?;
            found.push((folder.file_name(), folder.path().join(module)));
        }
    }
    found.sort();
    let (mut modules, mut providers) = (String::new(), String::new());
    for (provider, module) in found {
        if let Some(provider) = provider.to_str()
            && module.exists()
        {
            let name = provider.replace('-', "_");
            writeln!(modules, "#[path = {module:?}]\npub mod {name};").expect("written");
            writeln!(providers, "    {name} = {provider:?},").expect("written");
        }
    }
    let to = folder("OUT_DIR").join("providers.rs");
    fs::write(to, format!("{modules}\nproviders! {{\n{providers}}}\n"))
}
