//! The three packages, encoded and validated as `wasm-tools component wit --wasm` and
//! `wasm-tools validate` 1.263 do.

use std::path::PathBuf;

use wasmparser::{Validator, WasmFeatures};
use wit_parser::Resolve;

#[test]
fn wasm_tools_validates_the_three_packages() {
    let deps = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../wit/deps");
    for name in ["keyvalue", "messaging", "blobstore"] {
        let mut resolve = Resolve::default();
        let (package, _) = resolve
            .push_dir(deps.join(name))
            .unwrap_or_else(|error| panic!("`{name}` parses: {error:#}"));
        assert_eq!(
            resolve.packages[package].name.to_string(),
            format!("locket:{name}@0.1.0")
        );
        let wasm = wit_component::encode(&resolve, package, false)
            .unwrap_or_else(|error| panic!("`{name}` encodes: {error:#}"));
        Validator::new_with_features(WasmFeatures::all())
            .validate_all(&wasm)
            .unwrap_or_else(|error| panic!("`{name}` validates: {error:#}"));
    }
}
