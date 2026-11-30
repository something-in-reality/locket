//! [`System`]: a host's system, NixOS or darwin, by the store path of its toplevel.

use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::derivation::{Derivation, Output};
use crate::error::{Error, Result};
use crate::store_path::StorePath;

/// A host's system, of either class: the store path of its toplevel,
/// `config.system.build.toplevel`, which a switch activates on NixOS and on darwin alike.
///
/// A system comes from its derivation: [`Derivation::build`] returns the one it built, and
/// `From<&Derivation<System>>` the one a derivation names before it is built, as a record carries
/// it. serde reads and writes one in a record, and [`System::from_link`] reads the one a link
/// names, as [`System::CURRENT`] names the system the machine runs.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct System(StorePath);

impl System {
    /// The link to the system the machine runs, which activation writes on NixOS and nix-darwin.
    pub const CURRENT: &'static str = "/run/current-system";

    /// The link to the system a NixOS host booted.
    pub const BOOTED: &'static str = "/run/booted-system";

    /// Returns the system the link at `path` resolves to, every link on the way followed as
    /// [`std::fs::canonicalize`] follows it.
    ///
    /// # Errors
    ///
    /// [`Error::Link`] when the link fails to resolve, and [`Error::Value`] when it resolves to
    /// other than a store path.
    pub fn from_link(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let target = std::fs::canonicalize(path).map_err(|source| Error::Link {
            path: path.to_owned(),
            source,
        })?;
        Ok(System(target.to_string_lossy().parse()?))
    }

    /// Returns the toplevel's store path.
    #[must_use]
    pub fn store_path(&self) -> &StorePath {
        &self.0
    }
}

impl From<&Derivation<System>> for System {
    /// Returns the system `derivation` builds, which its out path identifies before the build.
    fn from(derivation: &Derivation<System>) -> Self {
        System(derivation.out_path().clone())
    }
}

impl Output for System {
    type Error = Error;

    /// Returns the system nix built from `derivation`.
    fn from_derivation(derivation: &Derivation<Self>) -> Result<Self> {
        Ok(System::from(derivation))
    }
}

impl fmt::Display for System {
    /// Writes the toplevel's store path.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_names_the_system_it_resolves_to() {
        let held = std::fs::read_dir("/nix/store")
            .expect("this machine's store")
            .map(|entry| entry.expect("an entry").path())
            .find(|path| path.to_string_lossy().parse::<StorePath>().is_ok())
            .expect("a store path");
        let directory = tempfile::tempdir().expect("a temporary directory");
        let link = directory.path().join("current-system");
        std::os::unix::fs::symlink(&held, &link).expect("a link");
        let system = System::from_link(&link).expect("a system");
        assert_eq!(std::path::PathBuf::from(system.store_path()), held);
        let dangling = directory.path().join("dangling");
        std::os::unix::fs::symlink(
            "/nix/store/00000000000000000000000000000000-absent",
            &dangling,
        )
        .expect("a link");
        let refused = System::from_link(&dangling);
        assert!(matches!(refused, Err(Error::Link { .. })), "{refused:?}");
        let file = directory.path().join("file");
        std::fs::write(&file, "").expect("a file");
        let elsewhere = System::from_link(&file);
        assert!(
            matches!(elsewhere, Err(Error::Value { .. })),
            "{elsewhere:?}"
        );
    }
}
