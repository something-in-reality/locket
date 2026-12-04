//! A recorded log, replayed: each topic's records folded in the log's order, and every decision
//! held to the answer the log records. The log is `tests/replay/log.toml`.

use std::collections::BTreeSet;

use control::admission::Admission;
use control::job::{Building, Job, Jobs, Run, Runs, State, Target};
use control::{
    Change, Closure, Counts, Declaration, Folds, Outcome, Phase, Progress, Progresses, Source,
    Stage, Status, Statuses,
};
use identity::{EndpointId, Host, Id, Locket, Name};
use jiff::Timestamp;
use log::{Offset, Record, Topic};
use nix::{Platform, StorePath};
use serde::Deserialize;
use tokio::sync::watch;

/// The recorded log.
const RECORDED: &str = include_str!("replay/log.toml");

/// The id of a locket, whose admission answers who appends to a topic: no operator is admitted, so
/// the newest declaration's topology decides alone.
const CLUSTER: &str = "d252a4666ac7d8850a67a5c03e803fc0686e0feafdc3456fbc6633c39f117ee7";

/// The recorded log: each topic's records, and the decisions they replay to.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Replay {
    declaration: Vec<Recorded<Declaration>>,
    job: Vec<Recorded<RecordedJob>>,
    run: Vec<Recorded<RecordedRun>>,
    status: Vec<Recorded<RecordedStatus>>,
    progress: Vec<Recorded<RecordedProgress>>,
    decisions: Decisions,
    retry: Vec<Retry>,
    unbuilt: Vec<Unbuilt>,
    appends: Vec<Appends>,
    plan: Vec<Plan>,
    outcome: Vec<Outcomes>,
    progressed: Vec<Progressed>,
}

/// A record: the log's fields beside its payload's.
#[derive(Debug, Deserialize)]
struct Recorded<T> {
    offset: u64,
    time: Timestamp,
    author: EndpointId,
    #[serde(flatten)]
    payload: T,
}

impl<T> Recorded<T> {
    /// Returns the record, its payload converted.
    fn record<P>(&self, payload: impl FnOnce(&T) -> P) -> Record<P> {
        Record {
            offset: Offset::from(self.offset),
            time: self.time,
            author: self.author,
            payload: payload(&self.payload),
        }
    }
}

/// A submitted `Job`'s payload: its platform and its targets.
#[derive(Debug, Deserialize)]
struct RecordedJob {
    platform: Platform,
    targets: Vec<RecordedTarget>,
}

/// A target: the derivation's paths and the closure of its `.drv` file.
#[derive(Debug, Deserialize)]
struct RecordedTarget {
    drv_path: StorePath,
    out_path: StorePath,
    closure: Closure,
}

/// A `Run`'s payload: taken, or finished with the outputs' closures or the build's error.
#[derive(Debug, Deserialize)]
struct RecordedRun {
    job: u64,
    closures: Option<Vec<Closure>>,
    error: Option<String>,
}

impl RecordedJob {
    fn job(&self) -> Job {
        let targets = self.targets.iter().map(|target| Target {
            derivation: nix::test_utils::derivation(
                target.drv_path.clone(),
                target.out_path.clone(),
            ),
            closure: target.closure,
        });
        Job::Submitted {
            platform: self.platform,
            targets: targets.collect(),
        }
    }
}

impl RecordedRun {
    fn run(&self) -> Run {
        let finished = |result| State::Finished {
            log: iroh_blobs::Hash::new(b"log"),
            result,
        };
        let state = match (&self.closures, &self.error) {
            (Some(closures), _) => finished(Ok(closures.clone())),
            (None, Some(error)) => finished(Err(error.clone())),
            (None, None) => State::Taken,
        };
        Run {
            job: Offset::from(self.job),
            state,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RecordedStatus {
    system: StorePath,
    error: Option<String>,
}

/// A `Progress`'s payload: the stage and the counts by their words.
#[derive(Debug, Deserialize)]
struct RecordedProgress {
    host: Id<Host>,
    declaration: u64,
    stage: String,
    counts: Option<RecordedCounts>,
}

#[derive(Debug, Deserialize)]
struct RecordedCounts {
    done: u64,
    total: u64,
}

impl RecordedProgress {
    fn progress(&self) -> Progress {
        let stage = Stage::ALL
            .into_iter()
            .find(|stage| stage.to_string() == self.stage);
        let counts = self.counts.as_ref().map(|counts| Counts {
            done: counts.done,
            total: counts.total,
        });
        Progress {
            host: self.host,
            declaration: Offset::from(self.declaration),
            stage: stage.expect("a stage"),
            counts,
        }
    }
}

/// What the decisions answer over the whole log.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Decisions {
    /// The offset of the last record the decisions read.
    at: u64,
    switch: Vec<Switch>,
    missing: Vec<Missing>,
    names: Vec<Names>,
    tags: Vec<Tags>,
    host: Vec<HostAnswers>,
    topology: TopologyAnswers,
}

/// Converge's decisions over the log up to the record at `at`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Retry {
    at: u64,
    switch: Vec<Switch>,
    #[serde(default)]
    missing: Vec<Missing>,
}

/// A host running `running` moves to `system`: from `closure`, which a run built, or without one
/// by building it itself; or stays.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Switch {
    host: Id<Host>,
    running: StorePath,
    system: Option<StorePath>,
    closure: Option<Closure>,
}

/// Whether the log is missing a `Status` of `system`, failed with `error` or successful.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Missing {
    host: Id<Host>,
    system: StorePath,
    error: Option<String>,
    missing: bool,
}

/// Whether the newest declaration names `system` for a host.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Names {
    system: StorePath,
    named: bool,
}

/// The `.drv` files of the targets `locket deploy` submits with the declaration at `declared`
/// after the record at `at`, in order.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Unbuilt {
    at: u64,
    declared: u64,
    targets: Vec<StorePath>,
}

/// The closures `host` tags.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Tags {
    host: Id<Host>,
    closures: BTreeSet<Closure>,
}

/// One host the newest declaration names, by the offsets of the run that built its system, its
/// newest successful `Status`, and its failed switch to its target, and its phase toward its
/// target.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostAnswers {
    host: Name,
    built: Option<u64>,
    running: Option<u64>,
    failure: Option<u64>,
    phase: String,
}

/// What the newest declaration's topology decides.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TopologyAnswers {
    hosts: BTreeSet<Id<Host>>,
    providers: BTreeSet<EndpointId>,
}

/// Whether `endpoint` appends to `topic` after the record at `at`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Appends {
    at: u64,
    endpoint: EndpointId,
    topic: Topic,
    appends: bool,
}

/// The plan of the declaration at `declared` against the one at `newest`, or against none, with
/// the folds as they stand after the record at `at`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    at: u64,
    declared: u64,
    newest: Option<u64>,
    host: Vec<Planned>,
}

/// One line of a plan: the host, how its system changes, whether `locket deploy` waits for it,
/// and the hosts it then hears of it.
#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Planned {
    host: Name,
    change: String,
    system: StorePath,
    awaited: bool,
    heard: BTreeSet<Name>,
}

/// How `hosts` stand together after the record at `at`, each toward the system the newest
/// declaration names for it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Outcomes {
    at: u64,
    hosts: Vec<Name>,
    outcome: String,
}

/// The `Progress` that tells how far each of `host`'s way has come after the record at `at`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Progressed {
    at: u64,
    host: Vec<HostProgress>,
}

/// The offset of the `Progress` that tells how far `host`'s way has come, or none.
#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct HostProgress {
    host: Name,
    offset: Option<u64>,
}

/// Returns the result an optional error records.
fn result<T>(error: Option<&String>, ok: impl FnOnce() -> T) -> Result<T, String> {
    error.cloned().map_or_else(|| Ok(ok()), Err)
}

/// The recorded log, folded.
struct Folded {
    declaration: Option<Record<Declaration>>,
    jobs: Jobs,
    runs: Runs,
    statuses: Statuses,
    progresses: Progresses,
}

impl Folded {
    /// Returns the folds the decisions read, holding these.
    fn folds(&self) -> Folds {
        Folds::new(
            watch::channel(self.declaration.clone()).1,
            watch::channel(self.jobs.clone()).1,
            watch::channel(self.runs.clone()).1,
            watch::channel(self.statuses.clone()).1,
        )
    }
}

impl Replay {
    fn read() -> Replay {
        toml::from_str(RECORDED).expect("the recorded log")
    }

    /// Returns each topic folded up to the record at `at`, every record delivered twice: once in
    /// the log's order, then again, as a reconnecting subscription redelivers it.
    fn folds(&self, at: u64) -> Folded {
        let declarations = self
            .declaration
            .iter()
            .map(|recorded| recorded.record(Declaration::clone));
        let jobs = self
            .job
            .iter()
            .map(|recorded| recorded.record(RecordedJob::job));
        let runs = self
            .run
            .iter()
            .map(|recorded| recorded.record(RecordedRun::run));
        let statuses = self.status.iter().map(|recorded| {
            recorded.record(|payload| {
                Status::new(
                    nix::test_utils::system(payload.system.clone()),
                    result(payload.error.as_ref(), || ()),
                )
            })
        });
        let progresses = self
            .progress
            .iter()
            .map(|recorded| recorded.record(RecordedProgress::progress));
        Folded {
            declaration: twice(declarations, at, |newest, record| *newest = Some(record)),
            jobs: twice(jobs, at, Jobs::insert),
            runs: twice(runs, at, Runs::insert),
            statuses: twice(statuses, at, Statuses::insert),
            progresses: twice(progresses, at, Progresses::insert),
        }
    }
}

/// Returns the fold with `f` of `records` up to the offset `at`, in order, then of every such
/// record again.
fn twice<T: Clone, S: Default>(
    records: impl Iterator<Item = Record<T>>,
    at: u64,
    mut f: impl FnMut(&mut S, Record<T>),
) -> S {
    let at = Offset::from(at);
    let records: Vec<_> = records.filter(|record| record.offset <= at).collect();
    let mut folded = S::default();
    for record in records.iter().cloned().chain(records.iter().cloned()) {
        f(&mut folded, record);
    }
    folded
}

/// Holds converge's decisions over `folds` to `switch` and `missing`.
fn converge(folded: &Folded, switch: &[Switch], missing: &[Missing]) {
    let held = folded.folds();
    let folds = held.borrow();
    for case in switch {
        let running = nix::test_utils::system(case.running.clone());
        let next = folds
            .next(case.host, &running, false)
            .map(|(system, source)| {
                let closure = match source {
                    Source::Closure(closure) => Some(closure),
                    Source::Build(build) => {
                        assert_eq!(build.system(), system, "{case:?}");
                        None
                    }
                };
                (system.store_path().clone(), closure)
            });
        let expected = case.system.clone().map(|system| (system, case.closure));
        assert_eq!(next, expected, "{case:?}");
    }
    for case in missing {
        let status = Status::new(
            nix::test_utils::system(case.system.clone()),
            result(case.error.as_ref(), || ()),
        );
        let missing = folds.missing(case.host, &status);
        assert_eq!(missing, case.missing, "{case:?}");
    }
}

#[test]
fn converge_replays_to_the_known_answer() {
    let replay = Replay::read();
    let decisions = &replay.decisions;
    converge(
        &replay.folds(decisions.at),
        &decisions.switch,
        &decisions.missing,
    );
}

// A host waits for the run that builds its system; a failed switch stops converge until a newer
// declaration or run, which retries it once; a host that builds its own system moves to it from
// the declaration alone.
#[test]
fn failed_switch_retries_after_a_new_declaration() {
    let replay = Replay::read();
    assert!(!replay.retry.is_empty());
    for retry in &replay.retry {
        converge(&replay.folds(retry.at), &retry.switch, &retry.missing);
    }
}

// `locket deploy` submits each build of a platform with a builder that no job built, queued or
// runs, or whose job failed, one job per platform.
#[test]
fn unbuilt_replays_to_the_known_answer() {
    let replay = Replay::read();
    assert!(!replay.unbuilt.is_empty());
    for case in &replay.unbuilt {
        let mut declared = replay.declaration.iter();
        let declared = declared.find(|recorded| recorded.offset == case.declared);
        let declared = &declared.expect("a declaration").payload;
        let jobs = replay.folds(case.at).folds().borrow().unbuilt(declared);
        let targets = jobs.iter().flat_map(|job| match job {
            Job::Submitted { targets, .. } => targets.as_slice(),
            Job::Withdrawn { .. } => &[],
        });
        let targets: Vec<_> = targets.map(|t| t.derivation.drv_path().clone()).collect();
        assert!(jobs.len() <= 1, "{case:?}");
        assert_eq!(targets, case.targets, "{case:?}");
    }
}

// An installation or a build goes on while the newest declaration names its system for a host,
// and ends once it names the system for none: a removed host's, and a system of the declaration
// before.
#[test]
fn named_systems_replay_to_the_known_answer() {
    let replay = Replay::read();
    let folds = replay.folds(replay.decisions.at);
    let declaration = folds.declaration.as_ref().expect("a declaration");
    assert!(!replay.decisions.names.is_empty());
    for case in &replay.decisions.names {
        let system = nix::test_utils::system(case.system.clone());
        assert_eq!(declaration.payload.names(&system), case.named, "{case:?}");
    }
}

#[test]
fn tags_replay_to_the_known_answer() {
    let replay = Replay::read();
    let held = replay.folds(replay.decisions.at).folds();
    let folds = held.borrow();
    for case in &replay.decisions.tags {
        let tags = folds.tags(case.host);
        assert_eq!(tags, case.closures, "{case:?}");
    }
}

// Each host the newest declaration names reads as `locket status` shows it: the run that built its
// system, the system it runs, its failed switch to its target, and its phase.
#[test]
fn hosts_replay_to_the_known_answer() {
    let replay = Replay::read();
    let held = replay.folds(replay.decisions.at).folds();
    let folds = held.borrow();
    let offset = |record: Option<&Record<_>>| record.map(|record| u64::from(record.offset));
    let hosts: Vec<_> = folds
        .declaration()
        .expect("a declaration")
        .payload
        .topology()
        .hosts()
        .iter()
        .map(|(name, &host)| {
            let phase = folds.phase(host).map(|phase| match phase {
                Phase::Failed(failure) => failure.to_string(),
                phase => phase.to_string(),
            });
            (
                name.clone(),
                match folds.build(host) {
                    Some(Building::Built { run, .. }) => Some(u64::from(run.offset)),
                    _ => None,
                },
                offset(folds.running(host)),
                offset(folds.failure(host)),
                phase.unwrap_or_default(),
            )
        })
        .collect();
    let expected: Vec<_> = replay
        .decisions
        .host
        .iter()
        .map(|case| {
            (
                case.host.clone(),
                case.built,
                case.running,
                case.failure,
                case.phase.clone(),
            )
        })
        .collect();
    assert_eq!(hosts, expected);
}

#[test]
fn topology_replays_to_the_known_answer() {
    let replay = Replay::read();
    let folds = replay.folds(replay.decisions.at);
    let answers = &replay.decisions.topology;
    let declaration = folds.declaration.as_ref().expect("a declaration");
    assert_eq!(u64::from(declaration.offset), 18);
    let topology = declaration.payload.topology();
    let hosts: BTreeSet<Id<Host>> = topology.hosts().values().copied().collect();
    assert_eq!(hosts, answers.hosts);
    for host in &hosts {
        assert!(topology.name(*host).is_some(), "{host}");
    }
    assert_eq!(topology.providers(), answers.providers);
}

// `locket deploy` plans each host's change from the newest declaration to the one it appends,
// waits for each host that changes, is new, or runs another system than its unchanged own, and
// hears each such host and its builder.
#[test]
fn plan_replays_to_the_known_answer() {
    let replay = Replay::read();
    assert!(!replay.plan.is_empty());
    let declaration = |offset: u64| {
        let mut recorded = replay.declaration.iter();
        let recorded = recorded.find(|recorded| recorded.offset == offset);
        recorded.expect("a declaration").payload.clone()
    };
    for case in &replay.plan {
        let folds = replay.folds(case.at);
        let declared = declaration(case.declared);
        let newest = case.newest.map(declaration);
        let plan = declared.plan(newest.as_ref());
        let planned: Vec<_> = plan
            .into_iter()
            .map(|(host, id, change, system)| {
                let heard = declared.heard(id).filter(|_| change != Change::Removed);
                let named = |heard| declared.topology().name(heard).expect("a host").clone();
                Planned {
                    host,
                    change: change.to_string(),
                    awaited: folds.folds().borrow().awaits(id, change, &system),
                    system: system.store_path().clone(),
                    heard: heard.map(named).collect(),
                }
            })
            .collect();
        assert_eq!(planned, case.host, "{case:?}");
    }
}

// The hosts `locket deploy` waits for stand together as failed once one failed, as converged once
// every one runs its system, and as converging otherwise.
#[test]
fn outcome_replays_to_the_known_answer() {
    let replay = Replay::read();
    assert!(!replay.outcome.is_empty());
    for case in &replay.outcome {
        let held = replay.folds(case.at).folds();
        let folds = held.borrow();
        let phases: Vec<Phase> = case
            .hosts
            .iter()
            .map(|name| {
                let declaration = folds.declaration().expect("a declaration");
                let host = declaration.payload.topology().hosts()[name];
                folds.phase(host).expect("a build")
            })
            .collect();
        let outcome: Outcome = phases.iter().collect();
        assert_eq!(format!("{outcome:?}"), case.outcome, "{case:?}");
    }
}

// Admission answers who appends to a topic from the newest declaration's topology: the hosts' own
// records by the roles, and every other topic by no host.
#[test]
fn appenders_replay_to_the_known_answer() {
    let replay = Replay::read();
    assert!(!replay.appends.is_empty());
    let locket: Id<Locket> = CLUSTER.parse().expect("an id");
    for case in &replay.appends {
        let mut admission = Admission::new(locket);
        let folded = replay.folds(case.at);
        admission.declare(&folded.declaration.expect("a declaration").payload);
        let appends = admission.appends(&case.endpoint, &case.topic);
        assert_eq!(appends, case.appends, "{case:?}");
    }
}

// How far a host's way has come is its furthest `Progress` toward the newest declaration, from the
// host or its builder, by stage and then offset: a record of an earlier stage appended late, one
// toward another declaration, and one from another author tell nothing, and a host that runs its
// system has none.
#[test]
fn progress_replays_to_the_known_answer() {
    let replay = Replay::read();
    assert!(!replay.progressed.is_empty());
    for case in &replay.progressed {
        let folded = replay.folds(case.at);
        let held = folded.folds();
        let folds = held.borrow();
        let declaration = folds.declaration().expect("a declaration");
        let hosts = declaration.payload.topology().hosts();
        let progressed: Vec<HostProgress> = case
            .host
            .iter()
            .map(|expected| {
                let progress = folds.progress(&folded.progresses, hosts[&expected.host]);
                HostProgress {
                    host: expected.host.clone(),
                    offset: progress.map(|record| u64::from(record.offset)),
                }
            })
            .collect();
        assert_eq!(progressed, case.host, "after {}", case.at);
    }
}
