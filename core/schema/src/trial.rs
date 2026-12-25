//! What a host's controller and the program `locket-trial` tell each other of a switch to another system, as
//! files of JSON in the controller's folder.

use serde::{Deserialize, Serialize};

use crate::nix::StorePath;

/// The file with what the controller asks for, an [`Asked`]. The program removes it as the switch ends, so the
/// controller may ask for the same again.
pub const ASKED: &str = "asked";

/// The file with the system in which the controller was answered by another host, a [`StorePath`].
pub const ANSWERED: &str = "answered";

/// The program's file, a [`Trial`].
pub const TRIAL: &str = "trial";

/// The program's file with the system that the host last kept, as its path alone.
pub const KEPT: &str = "kept";

/// The system that a host is to switch to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asked {
    /// The serial of the declaration that names it.
    pub serial: u64,
    pub system: StorePath,
    /// Whether the host restarts into it.
    pub restarts: bool,
}

/// A switch, from when it begins until another does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trial {
    #[serde(flatten)]
    pub asked: Asked,
    /// The system to which the host goes back.
    pub from: StorePath,
    pub stage: Stage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    /// Nothing has changed yet.
    Begun,
    Activating,
    /// The host runs the system, and another host has yet to answer it.
    Waiting,
    /// The host boots the system from now on, and restarts into it. Another host has yet to answer it.
    Restarting,
    /// Another host has answered, and the host is to boot the system from now on, unless that failed so far, for
    /// this reason.
    Keeping(Option<String>),
    /// The host goes back, for this reason.
    Reverting(String),
    /// The host keeps the system, or went back for this reason.
    Ended(Option<String>),
}
