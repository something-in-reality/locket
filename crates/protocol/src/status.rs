//! [`Status`], a host's record of the system it runs: a `Format` on the `status` topic, and
//! `Display` as one line.

use std::fmt;

use identity::Format;
use log::Payload;
use nix::System;
use semver::Version;
use serde::{Deserialize, Serialize};

/// A host's record of the system it runs: the system it switched to, or the reason the switch
/// failed, and the version of the belmont whose process appends it, as a kubelet reports its own
/// in its node's status. Its author is the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// The system the host switched to, or tried to.
    pub system: System,
    /// Whether the switch succeeded, or why it failed.
    pub result: Result<(), String>,
    /// The version of the belmont the host runs. Public for `tests/golden.rs`, which encodes a
    /// status at a fixed version.
    pub belmont: Version,
}

impl Status {
    /// Returns the status of `system` with `result`, as this belmont reports it: its version is
    /// the workspace's, which every crate of a build shares.
    ///
    /// # Panics
    ///
    /// Never: cargo refuses a package version that is not a semantic version.
    #[must_use]
    pub fn new(system: System, result: Result<(), String>) -> Self {
        Status {
            system,
            result,
            belmont: Version::parse(env!("CARGO_PKG_VERSION"))
                .expect("cargo's package version is a semver"),
        }
    }
}

impl Format for Status {
    const NAME: &'static str = "a status";
}

impl Payload for Status {
    const TOPIC: &'static str = "status";
}

impl fmt::Display for Status {
    /// Writes `running <system>`, or `failed to switch to <system>: <error>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.result {
            Ok(()) => write!(f, "running {}", self.system),
            Err(error) => write!(
                f,
                "failed to switch to {}: {}",
                self.system,
                error.escape_debug()
            ),
        }
    }
}
