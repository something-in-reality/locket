//! [`Class`]: which of the two kinds of system a host has.

use schema::Name;
use schema::declaration::Platform;
use schema::nix::{NIX_DARWIN, NIXOS};

/// The class of a host's system, determined by its platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    Nixos,
    Darwin,
}

impl From<Platform> for Class {
    fn from(platform: Platform) -> Class {
        match platform {
            Platform::Aarch64Linux | Platform::X8664Linux | Platform::Other => Class::Nixos,
            Platform::Aarch64Darwin => Class::Darwin,
        }
    }
}

impl Class {
    /// Returns the component that switches a host to its system, and places its sealed files.
    pub(crate) fn switcher(self) -> Name {
        match self {
            Class::Nixos => NIXOS,
            Class::Darwin => NIX_DARWIN,
        }
    }
}
