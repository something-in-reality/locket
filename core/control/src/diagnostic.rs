//! [`Diagnostic`], a journal entry of one of locket's units, and its [`Priority`].

use std::fmt;

use identity::Format;
use jiff::Timestamp;
use log::{Payload, Topic};
use serde::{Deserialize, Serialize};

/// A journal entry of one of locket's units, forwarded by its host, which is its author.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    /// The systemd unit the entry is of, such as `locket.service`.
    pub unit: String,
    /// The entry's syslog priority.
    pub priority: Priority,
    /// The host's clock when the journal received the entry, to the microsecond.
    #[serde(with = "jiff::fmt::serde::timestamp::microsecond::required")]
    pub time: Timestamp,
    /// The entry's message.
    pub message: String,
}

impl Format for Diagnostic {
    const NAME: &'static str = "a diagnostic";
}

impl Payload for Diagnostic {
    const TOPIC: Topic = Topic::from_static("diagnostic");
}

/// A syslog priority, journald's `PRIORITY`, from 0, the most severe, to 7.
///
/// Spelled as `journalctl --priority` reads it.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    strum::Display,
    strum::EnumString,
    strum::FromRepr,
)]
#[repr(u8)]
pub enum Priority {
    /// The system is unusable.
    #[strum(serialize = "emerg")]
    Emergency = 0,
    /// Action must be taken immediately.
    #[strum(serialize = "alert")]
    Alert = 1,
    /// A critical condition.
    #[strum(serialize = "crit")]
    Critical = 2,
    /// An error.
    #[strum(serialize = "err")]
    Error = 3,
    /// A warning.
    #[strum(serialize = "warning")]
    Warning = 4,
    /// A normal but significant condition.
    #[strum(serialize = "notice")]
    Notice = 5,
    /// Information.
    #[strum(serialize = "info")]
    Informational = 6,
    /// A debugging message.
    #[strum(serialize = "debug")]
    Debug = 7,
}

impl fmt::Display for Diagnostic {
    /// Writes `<unit> <priority>: <message>`, the message escaped onto one line.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {}: {}",
            self.unit,
            self.priority,
            self.message.escape_debug()
        )
    }
}
