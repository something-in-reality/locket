//! [`Class`]: which of the two kinds of system a host has.

use schema::declaration::Platform;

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
