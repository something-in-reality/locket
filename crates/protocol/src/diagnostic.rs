//! [`Diagnostic`], a journal entry of one of belmont's units, with its [`Priority`]: a `Format` on
//! the `diagnostic` topic, and `Display` as one line.

use std::fmt;

use identity::Format;
use jiff::Timestamp;
use log::Payload;
use serde::{Deserialize, Serialize};

/// A journal entry of one of belmont's units on a host, which the host forwards: the unit, the
/// entry's priority, the journal's time of it, and its message. Its author is the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    /// The systemd unit the entry is of, such as `belmont.service`.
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
    const TOPIC: &'static str = "diagnostic";
    type Author = identity::Host;
}

/// A syslog priority, as journald records an entry's `PRIORITY`, from 0, the most severe, to 7,
/// spelled as `journalctl --priority` reads it.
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
    /// Writes `<time> <unit> <priority>: <message>`, the time to the second and the message
    /// escaped onto one line.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:.0} {} {}: {}",
            self.time,
            self.unit,
            self.priority,
            self.message.escape_debug()
        )
    }
}
