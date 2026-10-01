//! [`System`]: the nix system a host builds for.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// A nix system belmont builds for: an architecture on Linux, as nix spells the pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum System {
    /// 64-bit x86 Linux, `x86_64-linux`.
    #[serde(rename = "x86_64-linux")]
    X86_64Linux,
    /// 64-bit ARM Linux, `aarch64-linux`.
    #[serde(rename = "aarch64-linux")]
    Aarch64Linux,
}

impl System {
    /// Every system belmont builds for.
    pub const ALL: [System; 2] = [System::X86_64Linux, System::Aarch64Linux];

    /// Returns the system as nix spells it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            System::X86_64Linux => "x86_64-linux",
            System::Aarch64Linux => "aarch64-linux",
        }
    }
}

impl FromStr for System {
    type Err = Error;

    /// Parses `x86_64-linux` or `aarch64-linux`.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] when the text names any other system.
    fn from_str(text: &str) -> Result<Self> {
        System::ALL
            .into_iter()
            .find(|system| system.as_str() == text)
            .ok_or_else(|| Error::value("`x86_64-linux` or `aarch64-linux`", text))
    }
}

impl fmt::Display for System {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}
