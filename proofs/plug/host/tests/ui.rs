//! Programs `component!` refuses: each crate of `ui/`, built by cargo for `wasm32-wasip3` in
//! `target/ui`.

use std::path::PathBuf;
use std::process::{Command, Output};

/// Runs `cargo <command>` of crate `name` for `wasm32-wasip3`.
fn cargo(command: &str, name: &str) -> Output {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    Command::new(env!("CARGO"))
        .arg(command)
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .args(["-p", name, "--target", "wasm32-wasip3", "--target-dir"])
        .arg(root.join("target/ui"))
        .output()
        .expect("cargo runs")
}

fn refused(output: &Output, message: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "built:\n{stderr}");
    assert!(stderr.contains(message), "{stderr}");
}

// `ask` of a request whose component the world does not import fails to build. The assertion is
// evaluated when `ask::<R>` is instantiated, so `cargo check` passes it.
#[test]
fn ask_of_a_component_the_world_does_not_import_fails_to_build() {
    let message = "`ask` takes a request of a component the world does not import `ask` of";
    refused(&cargo("build", "unimported"), message);
    let checked = cargo("check", "unimported");
    assert!(checked.status.success(), "{}", String::from_utf8_lossy(&checked.stderr));
}

// An export routed to a function that takes another component's request fails to check.
#[test]
fn an_answer_routed_to_another_components_request_fails_to_check() {
    let message = "the function routed to `answer` takes a request of another component";
    refused(&cargo("check", "misrouted"), message);
}
