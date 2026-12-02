//! What `locket deploy` plans and reports.
//!
//! [`Declaration::plan`] gives each host's [`Change`] from the newest `Declaration` to the one
//! `deploy` appends; [`Ref::awaits`] the hosts `deploy` then waits for; [`Declaration::heard`] the
//! hosts whose diagnostics it hears. [`Ref::phase`] reads a host's [`Phase`] from the
//! folds, and an [`Outcome`] combines the phases of the hosts `deploy` waits for.

use std::fmt;

use identity::{Host, Id, Name};
use nix::System;

use crate::declaration::{Build, Declaration};
use crate::fold::Ref;

/// How a host's system changes from the newest `Declaration` the log holds to the one
/// `locket deploy` appends.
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
    /// Returns the plan of this declaration against `newest`, the log's newest, in the order of
    /// the hosts' names.
    ///
    /// Each host this declaration builds for appears with its name, system and [`Change`]; each
    /// host only `newest` builds for appears as removed, with `newest`'s system.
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

    /// Returns each host this declaration builds for, by name, with its id and system.
    fn systems(&self) -> impl Iterator<Item = (&Name, Id<Host>, System)> {
        let hosts = self.topology().hosts().iter();
        hosts.filter_map(|(name, &host)| Some((name, host, self.build(host)?.system())))
    }

    /// Returns the hosts whose records report `host`'s progress: the host and its builder.
    pub fn heard(&self, host: Id<Host>) -> impl Iterator<Item = Id<Host>> {
        std::iter::once(host).chain(self.builder(host))
    }
}

/// Where a host stands toward the system the `Declaration` at an offset names for it, as a
/// Kubernetes pod's phase: from its `Deploy` and its `Status`es alone. A host's [`Progress`]
/// tells how far within a phase it has come.
///
/// [`Progress`]: crate::Progress
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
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

impl Ref<'_> {
    /// Returns whether `locket deploy` waits for `host`, whose plan names `system` with `change`.
    ///
    /// `deploy` waits for a host that changes or is new, and for an unchanged host unless its
    /// newest successful `Status` names `system`.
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

    /// Returns whether `host` builds its own system, as a Mac does, and has appended no `Status`.
    ///
    /// Nothing builds or switches such a host until its process runs.
    #[must_use]
    pub fn unreported(&self, host: Id<Host>) -> bool {
        let build = self
            .declaration()
            .and_then(|newest| newest.payload.build(host));
        let builds_itself = build.is_some_and(|build| build.builder.is_none());
        builds_itself && self.statuses().get(host).is_none()
    }

    /// Returns where `host` stands toward the system the newest `Declaration` names for it, or
    /// `None` if it names none.
    ///
    /// The first that holds decides:
    ///
    /// 1. [`Phase::Running`] if its newest successful `Status` names the system.
    /// 2. [`Phase::Failed`] if its switch failed ([`Ref::failure`]).
    /// 3. [`Phase::Built`] or [`Phase::Failed`] as its `Deploy` reports ([`Ref::deploy`]).
    /// 4. [`Phase::Pending`] otherwise, as for a host that builds its own system.
    #[must_use]
    pub fn phase(&self, host: Id<Host>) -> Option<Phase> {
        let system = self.declaration()?.payload.build(host)?.system();
        if self
            .running(host)
            .is_some_and(|status| status.payload.system == system)
        {
            return Some(Phase::Running);
        }
        let failed = self.failure(host).map(|failure| &failure.payload.result);
        if let Some(Err(error)) = failed {
            return Some(Phase::Failed(Failure::Switch(error.clone())));
        }
        let deploy = self.deploy(host);
        Some(
            match deploy.map(|deploy| deploy.payload.result.as_ref().err()) {
                Some(None) => Phase::Built,
                Some(Some(error)) => Phase::Failed(Failure::Build(error.clone())),
                None => Phase::Pending,
            },
        )
    }
}

impl Phase {
    /// Returns whether the phase is final: running or failed.
    #[must_use]
    pub fn is_final(&self) -> bool {
        matches!(self, Phase::Running | Phase::Failed(_))
    }
}

/// The combined phase of the hosts `locket deploy` waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Every host runs its system.
    Converged,
    /// Some host neither runs its system nor failed, and none failed.
    Converging,
    /// A build or a switch failed.
    Failed,
}

impl<'a> FromIterator<&'a Phase> for Outcome {
    /// Returns `Failed` if any host failed, `Converged` if every host runs its system, and
    /// `Converging` otherwise.
    fn from_iter<I: IntoIterator<Item = &'a Phase>>(phases: I) -> Self {
        let mut outcome = Outcome::Converged;
        for phase in phases {
            match phase {
                Phase::Failed(_) => return Outcome::Failed,
                Phase::Running => {}
                Phase::Pending | Phase::Built => outcome = Outcome::Converging,
            }
        }
        outcome
    }
}

impl fmt::Display for Phase {
    /// Writes the phase as one word: `pending`, `built`, `running` or `failed`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Phase::Pending => "pending",
            Phase::Built => "built",
            Phase::Running => "running",
            Phase::Failed(_) => "failed",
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
