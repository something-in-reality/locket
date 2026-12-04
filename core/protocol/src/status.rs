//! [`Status`], a host's record of the system it runs.

use std::fmt;

use identity::Format;
use log::{Payload, Topic};
use nix::System;
use semver::Version;
use serde::{Deserialize, Serialize};

/// A host's record of the system it runs: the system it switched to or failed to, and its
/// locket's version, as a kubelet reports its own in its node's status. The host is its author.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// The system the host switched to, or tried to.
    pub system: System,
    /// Whether the switch succeeded, or why it failed.
    pub result: Result<(), String>,
    /// The version of the locket the host runs.
    pub locket: Version,
}

impl Status {
    /// Returns the status of `system` with `result`, at this locket's [`identity::VERSION`].
    ///
    /// # Panics
    ///
    /// Panics if [`identity::VERSION`] is not a semantic version; the flake passes one.
    #[must_use]
    pub fn new(system: System, result: Result<(), String>) -> Self {
        Status {
            system,
            result,
            locket: Version::parse(identity::VERSION).expect("the release version is a semver"),
        }
    }
}

impl Format for Status {
    const NAME: &'static str = "a status";
}

impl Payload for Status {
    const TOPIC: Topic = Topic::from_static("status");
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
