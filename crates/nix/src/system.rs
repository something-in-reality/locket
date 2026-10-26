//! [`System`]: a NixOS system, by the store path of its toplevel.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::derivation::Output;
use crate::error::{Error, Result};
use crate::store_path::StorePath;

/// A NixOS system: the store path of its toplevel, `config.system.build.toplevel`, which switching
/// activates.
///
/// [`Derivation::build`](crate::Derivation::build) returns one, and records carry one. `Display`
/// and serde write the store path.
///
/// # Examples
///
/// ```
/// use nix::{Output, System};
///
/// let system = System::from_out_path(
///     "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-nixos-system-dev-3-26.11".parse()?,
/// )?;
/// assert_eq!(system.store_path().name(), "nixos-system-dev-3-26.11");
/// # Ok::<(), nix::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct System(StorePath);

impl System {
    /// Returns the toplevel's store path.
    #[must_use]
    pub fn store_path(&self) -> &StorePath {
        &self.0
    }
}

impl Output for System {
    type Error = Error;

    /// Returns the system whose toplevel nix built at `out_path`.
    fn from_out_path(out_path: StorePath) -> Result<Self> {
        Ok(System(out_path))
    }
}

impl fmt::Display for System {
    /// Writes the toplevel's store path.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}
