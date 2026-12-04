//! A build job, the one way anything is built: `locket deploy` submits each host's system and
//! `locket build` what it is given as a [`Job`] ([`Job::submit`]), one builder of its platform takes it and reports
//! how it ran as [`Run`]s, and the folds of both topics ([`Jobs`], [`Runs`]) decide what a builder
//! takes next ([`next`]), what it took and has yet to finish ([`held`]), whether a job waits on
//! another of its platform ([`running`]), and where the build of a derivation stands
//! ([`building`]).
//!
//! A job names derivations the submitter evaluated, each with the closure of its `.drv` file,
//! which the submitter provides as blobs until the job ends. A
//! builder takes a job by appending its `Taken` run conditional on the `run` topic's newest
//! record, so of builders racing for one job one takes it and every other's append conflicts. It
//! builds each derivation, adds the outputs' closures and the build log to its blob store, and
//! appends the `Finished` run, the outputs' closures or why the build failed. A withdrawn job is
//! not taken, and a builder running it leaves it.
//!
//! A builder is the core's unit `builder` on a host, Linux or a Mac; it takes jobs of its host's
//! platform alone, with no emulation, and runs one at a time. A job of a platform no builder has
//! is refused.

use std::collections::{BTreeMap, BTreeSet};

use identity::{EndpointId, Format};
use iroh_blobs::Hash;
use log::{Offset, Payload, Record, Topic};
use nix::{Derivation, Platform, StorePath};
use serde::{Deserialize, Serialize};

use crate::closure::Closure;
use crate::declaration::Declaration;
use crate::error::{Error, Result};

/// A record of the `job` topic, which an operator appends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Job {
    /// Build each of `targets` on a builder of `platform`.
    Submitted {
        /// The platform the derivations build on.
        platform: Platform,
        /// The derivations, in the order the submitter named them.
        targets: Vec<Target>,
    },
    /// The submitter withdrew the job at `job`: no builder takes it, and one running it leaves it.
    Withdrawn {
        /// The offset of the `Submitted` record.
        job: Offset,
    },
}

/// A derivation a job builds, and the closure of its `.drv` file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    /// The derivation.
    pub derivation: Derivation<StorePath>,
    /// The closure of its `.drv` file, which the submitter provides.
    pub closure: Closure,
}

impl Format for Job {
    const NAME: &'static str = "a job";
}

impl Payload for Job {
    const TOPIC: Topic = Topic::from_static("job");
}

impl Job {
    /// Returns the job that builds `targets` on `platform`, submitted under `declaration`, the
    /// newest `Declaration`.
    ///
    /// # Errors
    ///
    /// [`Error::NoBuilder`] if `declaration` has no builder of `platform`
    /// ([`Declaration::builders`]).
    pub fn submit(
        declaration: &Declaration,
        platform: Platform,
        targets: Vec<Target>,
    ) -> Result<Job> {
        if declaration.builders(platform).next().is_none() {
            return Err(Error::NoBuilder { platform });
        }
        Ok(Job::Submitted { platform, targets })
    }
}

/// A record of the `run` topic, which a builder appends: how the job at `job` runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    /// The offset of the job's `Submitted` record.
    pub job: Offset,
    /// Where the run stands.
    pub state: State,
}

/// Where a job's run stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    /// The builder that appended it took the job.
    Taken,
    /// The builder finished the job.
    Finished {
        /// The blob holding the build log, every derivation's lines in order.
        log: Hash,
        /// The closure of each target's output, in the job's order, or why the build failed.
        result: Result<Vec<Closure>, String>,
    },
}

impl Format for Run {
    const NAME: &'static str = "a run";
}

impl Payload for Run {
    const TOPIC: Topic = Topic::from_static("run");
}

/// The `job` topic folded: each submitted job by its offset, and the withdrawn ones.
#[derive(Debug, Clone, Default)]
pub struct Jobs {
    submitted: BTreeMap<Offset, Record<Job>>,
    withdrawn: BTreeSet<Offset>,
}

impl Jobs {
    /// Folds `record` in.
    pub fn insert(&mut self, record: Record<Job>) {
        match record.payload {
            Job::Submitted { .. } => {
                self.submitted.insert(record.offset, record);
            }
            Job::Withdrawn { job } => {
                self.withdrawn.insert(job);
            }
        }
    }

    /// Returns the job submitted at `job`, with its platform and targets, unless it is withdrawn.
    #[must_use]
    pub fn open(&self, job: Offset) -> Option<(&Record<Job>, Platform, &[Target])> {
        if self.withdrawn.contains(&job) {
            return None;
        }
        let record = self.submitted.get(&job)?;
        match &record.payload {
            Job::Submitted { platform, targets } => Some((record, *platform, targets)),
            Job::Withdrawn { .. } => None,
        }
    }

    /// Returns whether the job at `job` is withdrawn.
    #[must_use]
    pub fn is_withdrawn(&self, job: Offset) -> bool {
        self.withdrawn.contains(&job)
    }
}

/// The `run` topic folded: each job's run, its taker the first to append for it, and the topic's
/// newest record, which a take is conditional on.
#[derive(Debug, Clone, Default)]
pub struct Runs {
    runs: BTreeMap<Offset, Taken>,
    newest: Option<Offset>,
}

/// One job's run: the builder that took it, and its `Finished` record once appended.
#[derive(Debug, Clone)]
pub struct Taken {
    /// The builder's endpoint.
    pub builder: EndpointId,
    /// The `Finished` record, once the builder appended it.
    pub finished: Option<Record<Run>>,
}

impl Runs {
    /// Folds `record` in: the first run of a job names its taker, and the taker's first
    /// `Finished` its end.
    pub fn insert(&mut self, record: Record<Run>) {
        self.newest = self.newest.max(Some(record.offset));
        let job = record.payload.job;
        match &record.payload.state {
            State::Taken => {
                self.runs.entry(job).or_insert(Taken {
                    builder: record.author,
                    finished: None,
                });
            }
            State::Finished { .. } => {
                if let Some(taken) = self.runs.get_mut(&job)
                    && taken.builder == record.author
                    && taken.finished.is_none()
                {
                    taken.finished = Some(record);
                }
            }
        }
    }

    /// Returns the run of the job at `job`, if a builder took it.
    #[must_use]
    pub fn get(&self, job: Offset) -> Option<&Taken> {
        self.runs.get(&job)
    }

    /// Returns the log's blob and the outputs' closures of each job `builder` finished, oldest
    /// first; a failed job's closures are empty.
    pub fn finished(
        &self,
        builder: EndpointId,
    ) -> impl DoubleEndedIterator<Item = (Hash, &[Closure])> {
        let finished = self
            .runs
            .values()
            .filter(move |taken| taken.builder == builder);
        finished.filter_map(|taken| match &taken.finished.as_ref()?.payload.state {
            State::Finished { log, result } => {
                Some((*log, result.as_ref().map_or(&[][..], Vec::as_slice)))
            }
            State::Taken => None,
        })
    }

    /// Returns the offset of the topic's newest record, which a take is conditional on.
    #[must_use]
    pub fn newest(&self) -> Option<Offset> {
        self.newest
    }
}

/// Returns the oldest open job of `platform` no builder has taken: the one a builder of the
/// platform takes next.
#[must_use]
pub fn next<'a>(
    jobs: &'a Jobs,
    runs: &Runs,
    platform: Platform,
) -> Option<(&'a Record<Job>, &'a [Target])> {
    jobs.submitted.keys().find_map(|&job| {
        let (record, of, targets) = jobs.open(job)?;
        (of == platform && runs.get(job).is_none()).then_some((record, targets))
    })
}

/// Returns whether a builder runs an open job of `platform`, taken and unfinished: a builder
/// takes one job at a time, so a job of the platform no builder has taken waits for it.
#[must_use]
pub fn running(jobs: &Jobs, runs: &Runs, platform: Platform) -> bool {
    jobs.submitted.keys().any(|&job| {
        let open = jobs.open(job).is_some_and(|(_, of, _)| of == platform);
        open && runs.get(job).is_some_and(|taken| taken.finished.is_none())
    })
}

/// Returns each open job `builder` took and has yet to finish, oldest first: what it runs again
/// after its daemon starts.
#[must_use]
pub fn held<'a>(
    jobs: &'a Jobs,
    runs: &Runs,
    builder: EndpointId,
) -> Vec<(&'a Record<Job>, &'a [Target])> {
    let held = jobs.submitted.keys().filter_map(|&job| {
        let (record, _, targets) = jobs.open(job)?;
        let taken = runs.get(job)?;
        (taken.builder == builder && taken.finished.is_none()).then_some((record, targets))
    });
    held.collect()
}

/// Where the build of one derivation stands, from the jobs that target it ([`building`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Building<'a> {
    /// An open job targets it and no builder has taken it.
    Queued,
    /// A builder took an open job that targets it and has yet to finish.
    Running {
        /// The builder's endpoint.
        builder: EndpointId,
    },
    /// A run built it.
    Built {
        /// The `Finished` run.
        run: &'a Record<Run>,
        /// The closure of its output.
        closure: Closure,
    },
    /// The newest job that targets it failed.
    Failed {
        /// The `Finished` run.
        run: &'a Record<Run>,
        /// Why.
        error: &'a str,
    },
}

/// Returns where the build of the derivation of `drv_path` stands, or `None` if no job targets
/// it.
///
/// The newest run that built it decides, by any job of any submitter, since a derivation's output
/// is the same whichever job built it; without one, the newest open job that targets it: queued,
/// running or failed. A withdrawn job is ignored.
#[must_use]
pub fn building<'a>(jobs: &'a Jobs, runs: &'a Runs, drv_path: &StorePath) -> Option<Building<'a>> {
    let targeting = jobs.submitted.keys().rev().filter_map(|&job| {
        let (_, _, targets) = jobs.open(job)?;
        let index = targets
            .iter()
            .position(|t| t.derivation.drv_path() == drv_path)?;
        Some((job, index))
    });
    let mut newest = None;
    for (job, index) in targeting {
        let taken = runs.get(job);
        let finished = taken.and_then(|taken| taken.finished.as_ref());
        let state = match (taken, finished) {
            (None, _) => Building::Queued,
            (Some(taken), None) => Building::Running {
                builder: taken.builder,
            },
            (Some(_), Some(run)) => match &run.payload.state {
                State::Finished {
                    result: Ok(closures),
                    ..
                } => {
                    let Some(&closure) = closures.get(index) else {
                        continue;
                    };
                    return Some(Building::Built { run, closure });
                }
                State::Finished {
                    result: Err(error), ..
                } => Building::Failed { run, error },
                State::Taken => continue,
            },
        };
        newest.get_or_insert(state);
    }
    newest
}

#[cfg(test)]
mod tests {
    use identity::SecretKey;

    use super::*;

    /// Returns the record of `payload` at `offset` by the endpoint of key `key`.
    fn record<T>(offset: u64, key: u8, payload: T) -> Record<T> {
        Record {
            offset: Offset::from(offset),
            time: "2026-12-03T09:00:00Z".parse().expect("a time"),
            author: SecretKey::from_bytes(&[key; 32]).public(),
            payload,
        }
    }

    /// Returns a job of `platform` with no targets.
    fn submitted(platform: Platform) -> Job {
        Job::Submitted {
            platform,
            targets: Vec::new(),
        }
    }

    // A builder takes the oldest open job of its platform no builder took; a withdrawn job and
    // another platform's are left. The first take of a job names its taker: a later take loses,
    // and only the taker's `Finished` ends the run.
    #[test]
    fn a_builder_takes_the_oldest_open_job_of_its_platform() {
        let mut jobs = Jobs::default();
        jobs.insert(record(0, 1, submitted(Platform::X86_64Linux)));
        jobs.insert(record(1, 1, submitted(Platform::Aarch64Linux)));
        jobs.insert(record(2, 1, submitted(Platform::Aarch64Linux)));
        jobs.insert(record(3, 1, submitted(Platform::Aarch64Linux)));
        jobs.insert(record(
            4,
            1,
            Job::Withdrawn {
                job: Offset::from(1),
            },
        ));
        let mut runs = Runs::default();
        let next = |jobs: &Jobs, runs: &Runs| {
            next(jobs, runs, Platform::Aarch64Linux).map(|(record, _)| u64::from(record.offset))
        };
        assert_eq!(next(&jobs, &runs), Some(2));

        let taken = |job: u64| Run {
            job: Offset::from(job),
            state: State::Taken,
        };
        runs.insert(record(5, 7, taken(2)));
        runs.insert(record(6, 8, taken(2)));
        assert_eq!(next(&jobs, &runs), Some(3));
        assert!(running(&jobs, &runs, Platform::Aarch64Linux));
        assert!(!running(&jobs, &runs, Platform::X86_64Linux));
        assert_eq!(runs.newest(), Some(Offset::from(6)));
        let builder = SecretKey::from_bytes(&[7; 32]).public();
        let other = SecretKey::from_bytes(&[8; 32]).public();
        assert_eq!(
            runs.get(Offset::from(2)).map(|taken| taken.builder),
            Some(builder)
        );
        assert_eq!(held(&jobs, &runs, builder).len(), 1);
        assert!(held(&jobs, &runs, other).is_empty());

        let finished = Run {
            job: Offset::from(2),
            state: State::Finished {
                log: Hash::new(b"log"),
                result: Ok(Vec::new()),
            },
        };
        runs.insert(record(7, 8, finished.clone()));
        assert!(
            runs.get(Offset::from(2))
                .is_some_and(|taken| taken.finished.is_none())
        );
        runs.insert(record(8, 7, finished));
        assert!(
            runs.get(Offset::from(2))
                .is_some_and(|taken| taken.finished.is_some())
        );
        assert!(held(&jobs, &runs, builder).is_empty());
        assert!(!running(&jobs, &runs, Platform::Aarch64Linux));
        assert_eq!(runs.finished(builder).count(), 1);
        assert_eq!(runs.finished(other).count(), 0);
    }

    // A job and a run decode from what they encode.
    #[test]
    fn a_job_and_a_run_round_trip() {
        let job = submitted(Platform::Aarch64Linux);
        assert_eq!(Job::decode(&job.encode()).expect("a job"), job);
        let run = Run {
            job: Offset::from(3),
            state: State::Finished {
                log: Hash::new(b"log"),
                result: Err(String::from("exit 1")),
            },
        };
        assert_eq!(Run::decode(&run.encode()).expect("a run"), run);
    }
}
