//! Finds the stand-in of each provider's vendor: the module `stand_in` in the provider's folder, among
//! the providers and the tests' guests.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::{env, fs, io};

fn main() -> io::Result<()> {
    let folder = |name| PathBuf::from(env::var_os(name).expect("cargo sets it"));
    let mut folders = Vec::new();
    for root in ["../../infrastructure", "../guests"] {
        let root = folder("CARGO_MANIFEST_DIR").join(root);
        println!("cargo::rerun-if-changed={}", root.display());
        for folder in fs::read_dir(root)? {
            folders.push(folder?.path());
        }
    }
    folders.sort();
    let (mut modules, mut vendors) = (String::new(), String::new());
    for folder in folders {
        let module = folder.join("stand_in/mod.rs");
        if let Some(provider) = folder.file_name().and_then(|name| name.to_str())
            && module.exists()
        {
            let name = provider.replace('-', "_");
            writeln!(modules, "#[path = {module:?}]\npub mod {name};").expect("written");
            writeln!(vendors, "    {name} = {provider:?},").expect("written");
        }
    }
    let to = folder("OUT_DIR").join("vendors.rs");
    fs::write(to, format!("{modules}\nvendors! {{\n{vendors}}}\n"))
}
