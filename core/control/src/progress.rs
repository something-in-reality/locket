//! [`Progress`], a report of how far a host's way to a declared system has come.

use std::fmt;

use identity::{Format, Host, Id};
use log::{Offset, Payload, Topic};
use serde::{Deserialize, Serialize};

/// How far a host's way to the system a `Declaration` names for it has come: the host, the offset
/// of the `Declaration`, the [`Stage`], and the stage's [`Counts`] when its work is counted.
///
/// The host appends one, the record's author, when its stage changes and at coarse steps within a
/// stage, best-effort: a deployment never waits for one. The build's progress is its builder's,
/// reported in the job's run ([`State::Progress`](crate::job::State::Progress)), which
/// [`Ref::progress`](crate::fold::Ref::progress) gives at [`Stage::Build`].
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
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, strum::Display,
)]
#[strum(serialize_all = "lowercase")]
pub enum Stage {
    /// Building the system from its derivation, counted in derivations built, as nix's `Builds`
    /// activity counts them; the builder's run reports it.
    Build,
    /// Fetching the system's closure into nix's store, counted in bytes of its NARs held.
    Fetch,
    /// Activating the system.
    Switch,
    /// Waiting for the host's daemon to reach the switch while it runs the system, as the next
    /// deploy reaches it, which confirms the switch.
    Confirm,
}

impl Stage {
    /// Every stage, in order.
    pub const ALL: [Stage; 4] = [Stage::Build, Stage::Fetch, Stage::Switch, Stage::Confirm];
}

/// How much of a stage's work is done: `done` of `total`, in the stage's unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    /// The work done.
    pub done: u64,
    /// The work in all, done included.
    pub total: u64,
}

impl Counts {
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
    const TOPIC: Topic = Topic::from_static("progress");
}

impl fmt::Display for Progress {
    /// Writes `<host> toward declaration <offset>: <stage>`, then the counts when known: a fetch's
    /// bytes in the binary unit of the total with one decimal, `fetch 1.2 / 2.9 GiB`, and any
    /// other stage's as numbers, `build 14 / 112`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} toward declaration {}: {}",
            self.host, self.declaration, self.stage
        )?;
        let Some(Counts { done, total }) = self.counts else {
            return Ok(());
        };
        if self.stage != Stage::Fetch {
            return write!(f, " {done} / {total}");
        }
        const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
        let power = (0..UNITS.len() - 1)
            .take_while(|power| total >> (10 * (power + 1)) > 0)
            .count();
        let scale = (1_u64 << (10 * power)) as f64;
        let scaled = |bytes: u64| bytes as f64 / scale;
        write!(
            f,
            " {:.1} / {:.1} {}",
            scaled(done),
            scaled(total),
            UNITS[power]
        )
    }
}
