//! The release that a simulation's kernels load their components from ([`release`]).

use std::path::Path;

use schema::declaration::WASM;

use crate::error::Result;
use crate::nix::symlink;

/// Links each component in the directory `from` into `to`, a release that a simulation's kernels load their components
/// from.
pub fn release(from: &Path, to: &Path) -> Result<()> {
    fs_err::create_dir_all(to)?;
    for component in fs_err::read_dir(from)? {
        let component = component?;
        if component.path().join(WASM).exists() {
            let built = fs_err::canonicalize(component.path())?;
            symlink(&built, &to.join(component.file_name()))?;
        }
    }
    Ok(())
}
