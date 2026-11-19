//! [`Status`], a host's record of the system it runs: a `Format` on the `status` topic, and
//! `Display` as one line. Its second version states the belmont the host runs, and the first,
//! [`v1::Status`], is kept beside it.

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
    /// The version of the belmont the host runs.
    pub belmont: Version,
}

impl Status {
    /// Returns the status of `system` with `result`, as this belmont reports it.
    #[must_use]
    pub fn new(system: System, result: Result<(), String>) -> Self {
        Status {
            system,
            result,
            belmont: crate::version(),
        }
    }
}

impl Format for Status {
    const NAME: &'static str = "a status";
    const VERSION: u32 = 2;

    fn encode_previous(&self) -> Vec<u8> {
        v1::Status::from(self).encode()
    }

    fn decode_previous(bytes: &[u8]) -> identity::Result<Self> {
        v1::Status::decode(bytes).map(Status::from)
    }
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

/// The first version of [`Status`](super::Status), which belmont wrote up to 0.52.0. Public for
/// `tests/golden.rs`, which holds its encoding and its conversions to their known answers.
pub mod v1 {
    use identity::Format;
    use log::Payload;
    use nix::System;
    use semver::Version;
    use serde::{Deserialize, Serialize};

    /// The belmont a status of this version is read as reporting: one older than every belmont
    /// that writes the second.
    const BELMONT: Version = Version::new(0, 51, 0);

    /// A host's record of the system it runs: the system it switched to, or the reason the switch
    /// failed.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Status {
        /// The system the host switched to, or tried to.
        pub system: System,
        /// Whether the switch succeeded, or why it failed.
        pub result: Result<(), String>,
    }

    impl Format for Status {
        const NAME: &'static str = "a status";
    }

    impl Payload for Status {
        const TOPIC: &'static str = "status";
    }

    impl From<Status> for super::Status {
        /// Returns the status as the second version holds it: reported by a belmont older than
        /// every one that writes the second.
        fn from(Status { system, result }: Status) -> Self {
            super::Status {
                system,
                result,
                belmont: BELMONT,
            }
        }
    }

    impl From<&super::Status> for Status {
        /// Returns what the first version states of `status`: its system and result.
        fn from(status: &super::Status) -> Self {
            Status {
                system: status.system.clone(),
                result: status.result.clone(),
            }
        }
    }
}
