//! [`Progress`], a report of how far a host's way to a declared system has come.

use std::fmt;

use identity::{Format, Host, Id};
use log::{Offset, Payload};
use serde::{Deserialize, Serialize};

/// How far a host's way to the system a `Declaration` names for it has come: the host, the offset
/// of the `Declaration`, the [`Stage`], and the stage's [`Counts`] when its work is counted.
///
/// The host's builder reports the build, and a host without one its own; the host reports the
/// fetch, the switch and the confirmation. Each appends one when its stage changes and at coarse
/// steps within a stage, best-effort: a deployment never waits for one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    /// The host whose system it is.
    pub host: Id<Host>,
    /// The offset of the `Declaration` the host is moving toward.
    pub declaration: Offset,
    /// The stage under way.
    pub stage: Stage,
    /// How much of the stage's work is done, when it is counted.
    pub counts: Option<Counts>,
}

/// A stage of a host's way to a new system, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Stage {
    /// Building the system from its derivation: derivations built, as nix's `Builds` activity
    /// counts them.
    Build,
    /// Fetching the system's closure into nix's store: bytes of its NARs held.
    Fetch,
    /// Activating the system.
    Switch,
    /// Waiting for the host's process to reach the switch while it runs the system, as the next
    /// deploy reaches it, which confirms the switch.
    Confirm,
}

impl Stage {
    /// Every stage, in order.
    pub const ALL: [Stage; 4] = [Stage::Build, Stage::Fetch, Stage::Switch, Stage::Confirm];
}

/// How much of a stage's work is done: `done` of `total`, in `unit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    /// The work done.
    pub done: u64,
    /// The work in all, done included.
    pub total: u64,
    /// What the counts count.
    pub unit: Unit,
}

/// What [`Counts`] count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Unit {
    /// Derivations built.
    Derivations,
    /// Bytes.
    Bytes,
}

impl Counts {
    /// Returns `done` of `total` derivations.
    #[must_use]
    pub fn derivations(done: u64, total: u64) -> Self {
        Counts {
            done,
            total,
            unit: Unit::Derivations,
        }
    }

    /// Returns `done` of `total` bytes.
    #[must_use]
    pub fn bytes(done: u64, total: u64) -> Self {
        Counts {
            done,
            total,
            unit: Unit::Bytes,
        }
    }

    /// Returns the fraction of the work done, or `None` when there is none in all.
    #[must_use]
    pub fn fraction(&self) -> Option<f32> {
        (self.total > 0).then(|| (self.done as f64 / self.total as f64) as f32)
    }
}

impl Format for Progress {
    const NAME: &'static str = "a progress";
}

impl Payload for Progress {
    const TOPIC: &'static str = "progress";
}

impl fmt::Display for Stage {
    /// Writes the stage as one word: `build`, `fetch`, `switch` or `confirm`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Stage::Build => "build",
            Stage::Fetch => "fetch",
            Stage::Switch => "switch",
            Stage::Confirm => "confirm",
        })
    }
}

impl fmt::Display for Counts {
    /// Writes `<done> / <total>`: derivations as numbers, `14 / 112`; bytes in the binary unit of
    /// the total with one decimal, the unit after both, `1.2 / 2.9 GiB`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.unit {
            Unit::Derivations => write!(f, "{} / {}", self.done, self.total),
            Unit::Bytes => {
                const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
                let power = (0..UNITS.len() - 1)
                    .take_while(|power| self.total >> (10 * (power + 1)) > 0)
                    .count();
                let scale = (1_u64 << (10 * power)) as f64;
                let scaled = |bytes: u64| bytes as f64 / scale;
                write!(
                    f,
                    "{:.1} / {:.1} {}",
                    scaled(self.done),
                    scaled(self.total),
                    UNITS[power]
                )
            }
        }
    }
}

impl fmt::Display for Progress {
    /// Writes `<host> toward declaration <offset>: <stage>`, then the counts when known:
    /// `… : fetch 1.2 / 2.9 GiB`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} toward declaration {}: {}",
            self.host, self.declaration, self.stage
        )?;
        match &self.counts {
            Some(counts) => write!(f, " {counts}"),
            None => Ok(()),
        }
    }
}
