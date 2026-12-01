//! What `belmont apply` plans and reports, each a decision over the folds.
//!
//! [`Declaration::plan`] is how each host's system changes, a [`Change`], from the newest
//! `Declaration` to the one `apply` appends; [`Statuses::awaits`] the hosts it then waits for,
//! and [`Declaration::heard`] the hosts whose diagnostics it hears. [`Progress`] is how far one
//! host has come toward the system a `Declaration` names for it, which [`Ref::progress`]
//! reads from the folds of the `deploy` and `status` topics: `apply` reports each change of it,
//! and `belmont` shows it for each host. An [`Outcome`] is how the hosts `apply` waits for stand
//! together.

use std::fmt;

use identity::{Host, Id, Name};
use nix::System;

use crate::declaration::{Build, Declaration};
use crate::fold::{Ref, Statuses};

/// How a host's system changes from the newest `Declaration` the log holds to the one
/// `belmont apply` appends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// The host's system is the one the log's declaration names.
    Unchanged,
    /// The host's system is another than the one the log's declaration names.
    Changes,
    /// The log's declaration names no system for the host.
    New,
    /// The log's declaration names a system for a host the declaration no longer names.
    Removed,
}

impl fmt::Display for Change {
    /// Writes the change as one word: `unchanged`, `changes`, `new` or `removed`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Change::Unchanged => "unchanged",
            Change::Changes => "changes",
            Change::New => "new",
            Change::Removed => "removed",
        })
    }
}

impl Declaration {
    /// Returns the plan of this declaration against `newest`, the log's newest: each host this
    /// declaration builds a system for, with its name, its system and how it changes, and each
    /// host `newest` builds for that this declaration lacks, as removed with the system `newest`
    /// names; in the order of the hosts' names.
    #[must_use]
    pub fn plan(&self, newest: Option<&Declaration>) -> Vec<(Name, Id<Host>, Change, System)> {
        let held = |host| newest.and_then(|newest| newest.build(host));
        let mut plan: Vec<_> = self
            .systems()
            .map(|(name, host, system)| {
                let change = match held(host).map(Build::system) {
                    None => Change::New,
                    Some(held) if held == system => Change::Unchanged,
                    Some(_) => Change::Changes,
                };
                (name.clone(), host, change, system)
            })
            .collect();
        let removed = newest.into_iter().flat_map(Declaration::systems);
        let removed = removed.filter(|(_, host, _)| self.build(*host).is_none());
        plan.extend(
            removed.map(|(name, host, system)| (name.clone(), host, Change::Removed, system)),
        );
        plan.sort_by(|one, two| one.0.cmp(&two.0));
        plan
    }

    /// Returns each host this declaration builds a system for, by the name its topology gives
    /// it, with its id and the system.
    fn systems(&self) -> impl Iterator<Item = (&Name, Id<Host>, System)> {
        let hosts = self.topology().hosts().iter();
        hosts.filter_map(|(name, &host)| Some((name, host, self.build(host)?.system())))
    }

    /// Returns the hosts whose records tell of `host`'s way to its system: the host, and the
    /// builder this declaration assigns it.
    pub fn heard(&self, host: Id<Host>) -> impl Iterator<Item = Id<Host>> {
        std::iter::once(host).chain(self.builder(host))
    }
}

/// How far a host has come toward the system the `Declaration` at an offset names for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// Neither a build for the declaration nor a switch to the system is reported.
    Pending,
    /// The host's builder reported the system built for the declaration.
    Built,
    /// The host reports it runs the system.
    Running,
    /// The build or the switch failed, with the error its record holds.
    Failed(Failure),
}

/// What failed on the way to a host's system, and the error its record holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The build, as the builder's `Deploy` reports it.
    Build(String),
    /// The switch, as the host's `Status` reports it.
    Switch(String),
}

impl Statuses {
    /// Returns whether `belmont apply` waits for `host`, whose `system` its plan names with
    /// `change`: a host that changes or is new, and an unchanged host whose newest successful
    /// `Status` names another system than its own, or none.
    #[must_use]
    pub fn awaits(&self, host: Id<Host>, change: Change, system: &System) -> bool {
        match change {
            Change::Removed => false,
            Change::Unchanged => self
                .running(host)
                .is_none_or(|status| status.payload.system != *system),
            Change::Changes | Change::New => true,
        }
    }
}

impl Ref<'_> {
    /// Returns whether `host` builds its own system, as a Mac does, and its process has appended
    /// no `Status`: nothing builds or switches the host until its process runs, and the process
    /// reports once it has.
    #[must_use]
    pub fn unreported(&self, host: Id<Host>) -> bool {
        let build = self
            .declaration()
            .and_then(|newest| newest.payload.build(host));
        let builds_itself = build.is_some_and(|build| build.builder.is_none());
        builds_itself && self.statuses().get(host).is_none()
    }

    /// Returns how far `host` has come toward the system the newest `Declaration` names for it,
    /// or none when it names none: running it, as its newest successful `Status` reports; failed
    /// to switch to it, as a `Status` newer than the declaration reports; or built or failed to
    /// build, as its `Deploy` ([`Ref::deploy`]) reports. A host that builds its own system has
    /// no `Deploy`, and is pending until its `Status`.
    #[must_use]
    pub fn progress(&self, host: Id<Host>) -> Option<Progress> {
        let declaration = self.declaration()?;
        let system = declaration.payload.build(host)?.system();
        if self
            .running(host)
            .is_some_and(|status| status.payload.system == system)
        {
            return Some(Progress::Running);
        }
        let switched = self
            .statuses()
            .get(host)
            .filter(|status| status.offset > declaration.offset && status.payload.system == system);
        if let Some(Err(error)) = switched.map(|status| &status.payload.result) {
            return Some(Progress::Failed(Failure::Switch(error.clone())));
        }
        let deploy = self.deploy(host);
        Some(
            match deploy.map(|deploy| deploy.payload.result.as_ref().err()) {
                Some(None) => Progress::Built,
                Some(Some(error)) => Progress::Failed(Failure::Build(error.clone())),
                None => Progress::Pending,
            },
        )
    }
}

impl Progress {
    /// Returns whether the host has reached the end of its way: running the system, or failed.
    #[must_use]
    pub fn is_final(&self) -> bool {
        matches!(self, Progress::Running | Progress::Failed(_))
    }
}

/// How the hosts `belmont apply` waits for stand together, by the progress of each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Every host runs its system.
    Converged,
    /// Some host neither runs its system nor failed, and none failed.
    Converging,
    /// A build or a switch failed.
    Failed,
}

impl<'a> FromIterator<&'a Progress> for Outcome {
    /// Returns failed when a build or a switch failed, converged when every host runs its
    /// system, and converging otherwise.
    fn from_iter<I: IntoIterator<Item = &'a Progress>>(progress: I) -> Self {
        let mut outcome = Outcome::Converged;
        for progress in progress {
            match progress {
                Progress::Failed(_) => return Outcome::Failed,
                Progress::Running => {}
                Progress::Pending | Progress::Built => outcome = Outcome::Converging,
            }
        }
        outcome
    }
}

impl fmt::Display for Progress {
    /// Writes the progress as one word: `pending`, `built`, `running` or `failed`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Progress::Pending => "pending",
            Progress::Built => "built",
            Progress::Running => "running",
            Progress::Failed(_) => "failed",
        })
    }
}

impl fmt::Display for Failure {
    /// Writes `build: <error>` or `switch: <error>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Build(error) => write!(f, "build: {error}"),
            Failure::Switch(error) => write!(f, "switch: {error}"),
        }
    }
}
