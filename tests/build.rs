//! Generates the request type of each function of the test guests' own interfaces from their
//! WIT, as `schema`'s build script generates locket's ([`requests`]). The requests of the guest
//! `<guest>` are written to `<guest>.rs` in `OUT_DIR`, and carry the types that wit-bindgen
//! generates in the module `bindings` beside them, with `error` of
//! `locket:component/types` as [`schema::Error`].

use std::path::{Path, PathBuf};

use wit_parser::Resolve;

#[path = "../crates/schema/requests.rs"]
mod requests;

/// The guests whose interfaces the tests call.
const GUESTS: [&str; 2] = ["probe", "prover"];

/// The namespaces of the packages a guest imports rather than defines.
const IMPORTED: [&str; 2] = ["wasi", "locket"];

fn main() {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets `OUT_DIR`"));
    for guest in GUESTS {
        let wit = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("guests/{guest}/wit"));
        println!("cargo::rerun-if-changed={}", wit.display());
        let mut resolve = Resolve::default();
        resolve
            .push_dir(&wit)
            .unwrap_or_else(|error| panic!("`{}` does not resolve: {error:#}", wit.display()));
        let types = requests::Types {
            request: "schema::native::Request",
            bindings: "bindings",
            own: &[("locket:component/types@1.0.0", "error", "schema::Error")],
        };
        let own = resolve.interfaces.iter().filter(|(_, interface)| {
            let package = interface
                .package
                .map(|package| &resolve.packages[package].name);
            let imported =
                package.is_none_or(|package| IMPORTED.contains(&package.namespace.as_str()));
            interface.name.is_some() && !imported
        });
        let written: String = own
            .map(|(interface, _)| types.requests(&resolve, interface))
            .collect();
        let file = out.join(format!("{guest}.rs"));
        std::fs::write(&file, written)
            .unwrap_or_else(|error| panic!("`{}` is not written: {error}", file.display()));
    }
}
