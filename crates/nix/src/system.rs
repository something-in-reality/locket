//! The systems belmont builds for.

use std::fmt;
use std::str::FromStr;

use crate::error::{Error, Result};

/// A nix system double.
///
/// Closed over what belmont builds. An evaluator has to take any double a
/// declaration writes; belmont holds two closures, so a system belmont cannot
/// build is a declaration refused where it is written rather than a build that
/// fails an hour later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum System {
    /// 64-bit x86, Linux.
    X86_64Linux,
    /// 64-bit ARM, Linux.
    Aarch64Linux,
}

impl System {
    /// Returns the double nix reads.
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

    fn from_str(text: &str) -> Result<Self> {
        [System::X86_64Linux, System::Aarch64Linux]
            .into_iter()
            .find(|system| system.as_str() == text)
            .ok_or_else(|| Error::value("`x86_64-linux` or `aarch64-linux`", text))
    }
}

impl fmt::Display for System {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl serde::Serialize for System {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_system_round_trips_as_the_double_nix_reads() {
        for system in [System::X86_64Linux, System::Aarch64Linux] {
            assert_eq!(
                system.to_string().parse::<System>().expect("round trip"),
                system
            );
            assert_eq!(
                serde_json::to_string(&system).expect("a double"),
                format!("\"{system}\"")
            );
        }
        assert_eq!(System::X86_64Linux.as_str(), "x86_64-linux");
        assert_eq!(System::Aarch64Linux.as_str(), "aarch64-linux");
    }

    // The set is closed: a double belmont does not build is refused where it
    // is written.
    #[test]
    fn a_system_belmont_does_not_build_is_refused() {
        for wrong in [
            "",
            "x86_64-darwin",
            "aarch64-darwin",
            "riscv64-linux",
            "x86_64",
        ] {
            let err = wrong.parse::<System>().expect_err(wrong).to_string();
            assert!(err.contains("`x86_64-linux` or `aarch64-linux`"), "{err}");
        }
    }
}
