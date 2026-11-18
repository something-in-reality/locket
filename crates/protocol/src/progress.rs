//! [`Progress`]: how far one host has come toward the system a `Declaration` names for it, the
//! decision [`Statuses::progress`] reads from the folds of the `deploy` and `status` topics.
//! `belmont apply` reports each change of it, and `belmont` shows it for each host.

use std::fmt;

use identity::{Host, Id};
use log::{Offset, Record};
use nix::System;

use crate::deploy::Deploy;
use crate::fold::Statuses;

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
    /// Returns how far `host` has come toward `system`, which the `Declaration` at `declaration`
    /// names for it: running it, as its newest successful `Status` reports; failed to switch to
    /// it, as a `Status` newer than the declaration reports; or built or failed to build, as
    /// `deploy`, its `Deploy` for the declaration ([`Deploys::get`](crate::Deploys::get)),
    /// reports.
    #[must_use]
    pub fn progress(
        &self,
        host: Id<Host>,
        system: &System,
        declaration: Offset,
        deploy: Option<&Record<Deploy>>,
    ) -> Progress {
        if self
            .running(host)
            .is_some_and(|status| status.payload.system == *system)
        {
            return Progress::Running;
        }
        let switched = self
            .get(host)
            .filter(|status| status.offset > declaration && status.payload.system == *system);
        if let Some(Err(error)) = switched.map(|status| &status.payload.result) {
            return Progress::Failed(Failure::Switch(error.clone()));
        }
        match deploy.map(|deploy| deploy.payload.result.as_ref().err()) {
            Some(None) => Progress::Built,
            Some(Some(error)) => Progress::Failed(Failure::Build(error.clone())),
            None => Progress::Pending,
        }
    }
}

impl Progress {
    /// Returns whether the host has reached the end of its way: running the system, or failed.
    #[must_use]
    pub fn is_final(&self) -> bool {
        matches!(self, Progress::Running | Progress::Failed(_))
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
