//! Test fixtures: derivations and systems at given store paths, with no evaluation and no build.
//!
//! The `test-utils` feature exports them, for tests of crates that hold nix's values; a build of a
//! program leaves the feature off.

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
