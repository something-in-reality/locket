//! Test fixtures, behind the `test-utils` feature: derivations and systems at given store paths,
//! stores prepared with nix's own programs, and [`Store`], an in-memory store that speaks the
//! worker protocol.

mod store;

use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, Stdio};

pub use self::store::Store;
use crate::{Derivation, Output, StorePath, System};

/// Returns the derivation of `drv_path` whose `out` output is `out_path`.
#[must_use]
pub fn derivation<T: Output>(drv_path: StorePath, out_path: StorePath) -> Derivation<T> {
    Derivation::new(drv_path, out_path)
}

/// Returns the system whose toplevel is `toplevel`.
#[must_use]
pub fn system(toplevel: StorePath) -> System {
    System::from(&derivation(toplevel.clone(), toplevel))
}

/// Instantiates `expression`, one derivation, into the store at `store` with `nix-instantiate`.
///
/// # Panics
///
/// Panics if `nix-instantiate` or `nix-store` fails.
#[must_use]
pub fn instantiate<T: Output>(store: &Path, expression: &str) -> Derivation<T> {
    let mut instantiate = Command::new("nix-instantiate");
    instantiate
        .arg("--store")
        .arg(store)
        .args(["--expr", expression]);
    let drv_path = one(&mut instantiate);
    let out_path = one(nix_store().arg("--store").arg(store).args([
        "--query",
        "--outputs",
        &drv_path.to_string(),
    ]));
    derivation(drv_path, out_path)
}

/// Returns the closure of `path` in the store at `store`, as `nix-store --query --requisites`
/// lists it.
///
/// # Panics
///
/// Panics if `nix-store` fails.
#[must_use]
pub fn requisites(store: &Path, path: &StorePath) -> BTreeSet<StorePath> {
    printed(nix_store().arg("--store").arg(store).args([
        "--query",
        "--requisites",
        &path.to_string(),
    ]))
}

/// Returns every store path the store at `store` holds, as `nix path-info --all` lists them.
///
/// # Panics
///
/// Panics if `nix` fails.
#[must_use]
pub fn held(store: &Path) -> BTreeSet<StorePath> {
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
/// Panics if `nix-store` fails.
#[must_use]
pub fn add(path: &Path) -> StorePath {
    one(nix_store().arg("--add").arg(path))
}

/// Returns the `nix-store` command.
fn nix_store() -> Command {
    Command::new("nix-store")
}

/// Runs `command` and returns the one store path it prints.
fn one(command: &mut Command) -> StorePath {
    let mut printed = printed(command);
    let path = printed.pop_first().expect("a store path");
    assert!(
        printed.is_empty(),
        "{command:?} printed more than one store path"
    );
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
