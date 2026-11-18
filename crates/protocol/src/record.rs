//! The records: [`Declaration`], with each host's [`Build`], [`Deploy`], [`Status`] and
//! [`Diagnostic`], each a `Format` on its own topic, and each `Display` as one line.

use std::collections::BTreeMap;
use std::fmt;

use identity::{EndpointId, Format, Host, Id, Name};
use jiff::Timestamp;
use log::{Offset, Payload};
use nix::{Derivation, System};
use object::Closure;
use serde::{Deserialize, Serialize};

use crate::topology::Topology;

/// The record of a published declaration, which a `belmont` process the cluster's key signed
/// appends: the cluster's topology, and the build of each host's system. The newest
/// `Declaration` is the cluster's declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declaration {
    /// The hosts and their roles.
    pub topology: Topology,
    /// The build of each host's system, by the host's name.
    pub builds: BTreeMap<Name, Build>,
}

/// One host's system as `belmont apply` evaluated it: the derivation, whose output is the system,
/// the derivation's closure in the object store, and the builder that builds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Build {
    /// The system's derivation: its `.drv` file and the toplevel it builds.
    pub derivation: Derivation<System>,
    /// The closure of the derivation's `.drv` file: every derivation and source the system is
    /// built from.
    pub closure: Closure,
    /// The builder that builds the system, or none when the cluster declares no builder.
    pub builder: Option<Name>,
}

impl Build {
    /// Returns the system the derivation builds.
    #[must_use]
    pub fn system(&self) -> System {
        System::from(self.derivation.out_path().clone())
    }
}

impl Format for Declaration {
    const NAME: &'static str = "a declaration";
    const VERSION: u32 = 2;
}

impl Declaration {
    /// Returns the build this declaration names for `host`, and the id of its builder, when the
    /// topology names both.
    #[must_use]
    pub fn build(&self, host: Id<Host>) -> Option<(&Build, Option<Id<Host>>)> {
        let hosts = self.topology.hosts();
        let name = self.topology.name(&EndpointId::from(host))?;
        let build = self.builds.get(name)?;
        let builder = build
            .builder
            .as_ref()
            .and_then(|name| hosts.get(name))
            .copied();
        Some((build, builder))
    }

    /// Returns each host whose build this declaration assigns to `builder`, with its build, in the
    /// order of the hosts' names. A build naming a host or a builder the topology lacks is
    /// assigned to none.
    pub(crate) fn assigned(&self, builder: Id<Host>) -> impl Iterator<Item = (Id<Host>, &Build)> {
        let hosts = self.topology.hosts();
        self.builds
            .iter()
            .filter(move |(_, build)| {
                build
                    .builder
                    .as_ref()
                    .and_then(|name| hosts.get(name))
                    .is_some_and(|id| *id == builder)
            })
            .filter_map(|(name, build)| Some((*hosts.get(name)?, build)))
    }
}

impl Payload for Declaration {
    const TOPIC: &'static str = "declaration";
}

/// A builder's report of one build: the host, the offset of the `Declaration` whose build of the
/// host's system it ran, and the closure of the system that `Declaration` names, or the build's
/// error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deploy {
    /// The host that runs the system.
    pub host: Id<Host>,
    /// The offset of the `Declaration` the system was built from.
    pub declaration: Offset,
    /// The closure of the built system, or why the build failed.
    pub result: Result<Closure, String>,
}

impl Format for Deploy {
    const NAME: &'static str = "a deploy";
    const VERSION: u32 = 2;
}

impl Payload for Deploy {
    const TOPIC: &'static str = "deploy";
}

/// A host's record of the system it runs: the system it switched to, or the reason the switch
/// failed. Its author is the host.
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

impl fmt::Display for Declaration {
    /// Writes `hosts <name>: <system> by <builder>, ...`, each build in the order of the hosts'
    /// names, `by none` for a build without a builder.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "hosts")?;
        for (index, (name, build)) in self.builds.iter().enumerate() {
            let separator = if index == 0 { " " } else { ", " };
            write!(f, "{separator}{name}: {} by ", build.derivation.out_path())?;
            match &build.builder {
                Some(builder) => write!(f, "{builder}")?,
                None => write!(f, "none")?,
            }
        }
        Ok(())
    }
}

impl fmt::Display for Deploy {
    /// Writes `<host> from declaration <offset>: <closure>`, or
    /// `<host> from declaration <offset> failed: <error>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} from declaration {}", self.host, self.declaration)?;
        match &self.result {
            Ok(closure) => write!(f, ": {closure}"),
            Err(error) => write!(f, " failed: {}", error.escape_debug()),
        }
    }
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
