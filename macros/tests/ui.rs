//! Programs `component!` builds and refuses, built by trybuild against the world in
//! `tests/ui/world.wit`.
//!
//! The cases are built with `cargo build`, as a case that passes makes trybuild do: a send on an
//! import the world does not state fails as the send is compiled, which `cargo check` does not do.

use std::path::Path;

// The cases' dependencies, which trybuild gives them as this crate's dev-dependencies.
use derive_more as _;
use locket as _;
use postcard_schema as _;
use serde as _;

#[test]
fn ui() {
    // trybuild builds every case in one project, whose directory is each case's
    // `CARGO_MANIFEST_DIR`: the world is written there.
    let target = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .parent()
        .expect("the temporary directory is in the target directory");
    let project = target.join("tests/trybuild/locket-macros");
    std::fs::create_dir_all(&project).expect("the project's directory is made");
    std::fs::copy("tests/ui/world.wit", project.join("world.wit")).expect("the world is copied");
    let cases = trybuild::TestCases::new();
    cases.pass("tests/ui/pass.rs");
    cases.compile_fail("tests/ui/fail/*.rs");
}
