//! Test fixtures: derivations and systems at given store paths, and stores prepared with nix's own
//! programs.
//!
//! The `test-utils` feature exports them, for tests of crates that hold nix's values; a build of a
//! program leaves the feature off.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::{Derivation, Output, StorePath, System};

/// Returns a fixture: the derivation of the `.drv` file `drv_path`, whose `out` output is
/// `out_path`.
#[must_use]
pub fn derivation<T: Output>(drv_path: StorePath, out_path: StorePath) -> Derivation<T> {
    Derivation::new(drv_path, out_path)
}

/// Returns a fixture: the system whose toplevel is `toplevel`.
#[must_use]
pub fn system(toplevel: StorePath) -> System {
    System::from(&derivation(toplevel.clone(), toplevel))
}

/// Instantiates `expression`, which evaluates to one derivation, into the store at `store` with
/// `nix-instantiate`, and returns the derivation with the `out` output `nix-store` reads from it.
///
/// # Panics
///
/// Either program failing.
#[must_use]
pub fn instantiate<T: Output>(store: &Path, expression: &str) -> Derivation<T> {
    #[expect(
        clippy::disallowed_methods,
        reason = "spawns `nix-instantiate`, which this crate owns"
    )]
    let mut instantiate = Command::new("nix-instantiate");
    instantiate
        .arg("--store")
        .arg(store)
        .args(["--expr", expression]);
    let drv_path = one(&mut instantiate);
    let out_path = one(
        nix_store()
            .arg("--store")
            .arg(store)
            .args(["--query", "--outputs", &drv_path.to_string()]),
    );
    derivation(drv_path, out_path)
}

/// Returns the requisites of `path` in the store at `store`: its closure, as
/// `nix-store --query --requisites` lists it.
///
/// # Panics
///
/// `nix-store` failing.
#[must_use]
pub fn requisites(store: &Path, path: &StorePath) -> BTreeSet<StorePath> {
    printed(
        nix_store()
            .arg("--store")
            .arg(store)
            .args(["--query", "--requisites", &path.to_string()]),
    )
}

/// Returns every store path the store at `store` holds, as `nix path-info --all` lists them.
///
/// # Panics
///
/// `nix` failing.
#[must_use]
pub fn held(store: &Path) -> BTreeSet<StorePath> {
    #[expect(clippy::disallowed_methods, reason = "spawns `nix`, which this crate owns")]
    let mut nix = Command::new("nix");
    nix.args(["--extra-experimental-features", "nix-command"])
        .args(["path-info", "--all", "--store"])
        .arg(store);
    printed(&mut nix)
}

/// Adds `path` to this machine's store with `nix-store --add`, and returns its store path.
///
/// # Panics
///
/// `nix-store` failing.
#[must_use]
pub fn add(path: &Path) -> StorePath {
    one(nix_store().arg("--add").arg(path))
}

/// Returns the `nix-store` command.
#[expect(
    clippy::disallowed_methods,
    reason = "spawns `nix-store`, which this crate owns"
)]
fn nix_store() -> Command {
    Command::new("nix-store")
}

/// Runs `command` and returns the one store path it prints.
fn one(command: &mut Command) -> StorePath {
    let mut printed = printed(command);
    let path = printed.pop_first().expect("a store path");
    assert!(printed.is_empty(), "{command:?} printed more than one store path");
    path
}

/// Runs `command` and returns the store paths it prints, one per line.
fn printed(command: &mut Command) -> BTreeSet<StorePath> {
    let output = command.stderr(Stdio::inherit()).output().expect("runs");
    assert!(output.status.success(), "{command:?}: {}", output.status);
    String::from_utf8(output.stdout)
        .expect("utf-8")
        .lines()
        .map(|line| line.parse().expect("a store path"))
        .collect()
}
