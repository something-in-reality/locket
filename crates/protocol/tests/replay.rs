//! A recorded log, replayed: each topic's records folded in the log's order, and every decision
//! held to the answer the log records. The log is `tests/replay/log.toml`.

use std::collections::BTreeSet;

use identity::{Cluster, EndpointId, Host, Id, Name};
use jiff::Timestamp;
use log::{Offset, Record};
use nix::StorePath;
use protocol::admission::Admission;
use protocol::{
    Change, Closure, Declaration, Deploy, Deploys, Outcome, Progress, Status, Statuses,
};
use serde::Deserialize;
use tokio::sync::watch;

/// The recorded log.
const RECORDED: &str = include_str!("replay/log.toml");

/// The id of a cluster, whose admission answers who writes a topic: no process it signed is
/// connected, so the newest declaration's topology decides alone.
const CLUSTER: &str = "d252a4666ac7d8850a67a5c03e803fc0686e0feafdc3456fbc6633c39f117ee7";

/// The recorded log: each topic's records, and the decisions they replay to.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Replay {
    declaration: Vec<Recorded<Declaration>>,
    deploy: Vec<Recorded<RecordedDeploy>>,
    status: Vec<Recorded<RecordedStatus>>,
    decisions: Decisions,
    retry: Vec<Retry>,
    unbuilt: Vec<Unbuilt>,
    writes: Vec<Writes>,
    plan: Vec<Plan>,
    outcome: Vec<Outcomes>,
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

/// A `Deploy`'s payload: the system's closure, or the build's error.
#[derive(Debug, Deserialize)]
struct RecordedDeploy {
    host: Id<Host>,
    declaration: u64,
    closure: Option<Closure>,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RecordedStatus {
    system: StorePath,
    error: Option<String>,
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
    missing: Vec<Missing>,
}

/// A host running `running` switches to `system` and its `closure`, or stays.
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

/// The hosts `builder` has yet to build after the record at `at`, in order.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Unbuilt {
    at: u64,
    builder: Id<Host>,
    hosts: Vec<Id<Host>>,
}

/// The closures `host` tags.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Tags {
    host: Id<Host>,
    closures: BTreeSet<Closure>,
}

/// One host the newest declaration names, by the offsets of its `Deploy` for that declaration,
/// its newest successful `Status`, and its failed switch to its target since that `Deploy`, and
/// its progress toward its target.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostAnswers {
    host: Name,
    deployed: Option<u64>,
    running: Option<u64>,
    failure: Option<u64>,
    progress: String,
}

/// What the newest declaration's topology decides.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TopologyAnswers {
    hosts: BTreeSet<Id<Host>>,
    providers: BTreeSet<Id<Host>>,
}

/// Whether `endpoint` writes `topic` after the record at `at`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Writes {
    at: u64,
    endpoint: EndpointId,
    topic: String,
    writes: bool,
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

/// One line of a plan: the host, how its system changes, whether `belmont apply` waits for it,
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

/// Returns the result an optional error records.
fn result<T>(error: Option<&String>, ok: impl FnOnce() -> T) -> Result<T, String> {
    error.cloned().map_or_else(|| Ok(ok()), Err)
}

/// The folds of the recorded log.
struct Folds {
    declaration: Option<Record<Declaration>>,
    deploys: Deploys,
    statuses: Statuses,
}

impl Replay {
    fn read() -> Replay {
        toml::from_str(RECORDED).expect("the recorded log")
    }

    /// Returns each topic folded up to the record at `at`, every record delivered twice: once in
    /// the log's order, then again, as a reconnecting subscription redelivers it.
    fn folds(&self, at: u64) -> Folds {
        let declarations = self
            .declaration
            .iter()
            .map(|recorded| recorded.record(Declaration::clone));
        let deploys = self.deploy.iter().map(|recorded| {
            recorded.record(|payload| Deploy {
                host: payload.host,
                declaration: Offset::from(payload.declaration),
                result: result(payload.error.as_ref(), || {
                    payload.closure.expect("a closure")
                }),
            })
        });
        let statuses = self.status.iter().map(|recorded| {
            recorded.record(|payload| {
                Status::new(
                    nix::test_utils::system(payload.system.clone()),
                    result(payload.error.as_ref(), || ()),
                )
            })
        });
        Folds {
            declaration: twice(declarations, at, |newest, record| *newest = Some(record)),
            deploys: twice(deploys, at, Deploys::insert),
            statuses: twice(statuses, at, Statuses::insert),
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
fn converge(folds: &Folds, switch: &[Switch], missing: &[Missing]) {
    let declaration = folds.declaration.as_ref().expect("a declaration");
    for case in switch {
        let running = nix::test_utils::system(case.running.clone());
        let switched = folds
            .deploys
            .switch(declaration, &folds.statuses, case.host, &running)
            .map(|(system, closure)| (system.store_path().clone(), closure));
        let expected = case.system.clone().zip(case.closure);
        assert_eq!(switched, expected, "{case:?}");
    }
    for case in missing {
        let status = Status::new(
            nix::test_utils::system(case.system.clone()),
            result(case.error.as_ref(), || ()),
        );
        let statuses = &folds.statuses;
        let missing = statuses.missing(case.host, &status, declaration, &folds.deploys);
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

// A failed switch stops converge until a newer Deploy of the target, which resets it once.
#[test]
fn failed_switch_retries_after_a_new_deploy() {
    let replay = Replay::read();
    assert!(!replay.retry.is_empty());
    for retry in &replay.retry {
        converge(&replay.folds(retry.at), &retry.switch, &retry.missing);
    }
}

// A host with no Deploy for the newest declaration is built by the builder it is assigned to; one
// with a Deploy for it, successful or failed, is built by none.
#[test]
fn builder_replays_to_the_known_answer() {
    let replay = Replay::read();
    assert!(!replay.unbuilt.is_empty());
    for case in &replay.unbuilt {
        let folds = replay.folds(case.at);
        let declaration = folds.declaration.as_ref().expect("a declaration");
        let unbuilt: Vec<Id<Host>> = folds
            .deploys
            .unbuilt(declaration, case.builder)
            .into_iter()
            .map(|(host, _)| host)
            .collect();
        assert_eq!(unbuilt, case.hosts, "{case:?}");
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
    let folds = replay.folds(replay.decisions.at);
    let declaration = folds.declaration.as_ref().expect("a declaration");
    for case in &replay.decisions.tags {
        let tags = folds.deploys.tags(declaration, case.host);
        assert_eq!(tags, case.closures, "{case:?}");
    }
}

// Each host the newest declaration names reads as `belmont` shows it: its `Deploy` for that
// declaration, the system it runs, its failed switch to its target since that `Deploy`, and its
// progress.
#[test]
fn hosts_replay_to_the_known_answer() {
    let replay = Replay::read();
    let folds = replay.folds(replay.decisions.at);
    let declaration = folds.declaration.as_ref().expect("a declaration");
    let offset = |record: Option<&Record<_>>| record.map(|record| u64::from(record.offset));
    let hosts: Vec<_> = declaration
        .payload
        .topology()
        .hosts()
        .iter()
        .map(|(name, &host)| {
            let deployed = folds.deploys.get(declaration, host);
            let target = declaration.payload.build(host).map(protocol::Build::system);
            let failure = deployed
                .zip(target.as_ref())
                .and_then(|(deploy, system)| folds.statuses.failure(host, system, deploy.offset));
            let progress = target.as_ref().map(|system| {
                let progress = folds
                    .statuses
                    .progress(host, system, declaration.offset, deployed);
                match progress {
                    Progress::Failed(failure) => failure.to_string(),
                    progress => progress.to_string(),
                }
            });
            (
                name.clone(),
                deployed.map(|deploy| u64::from(deploy.offset)),
                offset(folds.statuses.running(host)),
                offset(failure),
                progress.unwrap_or_default(),
            )
        })
        .collect();
    let expected: Vec<_> = replay
        .decisions
        .host
        .iter()
        .map(|case| {
            let progress = case.progress.clone();
            (
                case.host.clone(),
                case.deployed,
                case.running,
                case.failure,
                progress,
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
    assert_eq!(u64::from(declaration.offset), 11);
    let topology = declaration.payload.topology();
    let hosts: BTreeSet<Id<Host>> = topology.hosts().values().copied().collect();
    assert_eq!(hosts, answers.hosts);
    for host in &hosts {
        assert!(topology.name(*host).is_some(), "{host}");
    }
    assert_eq!(topology.providers(), answers.providers);
}

// `belmont apply` plans each host's change from the newest declaration to the one it appends,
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
                    awaited: folds.statuses.awaits(id, change, &system),
                    system: system.store_path().clone(),
                    heard: heard.map(named).collect(),
                }
            })
            .collect();
        assert_eq!(planned, case.host, "{case:?}");
    }
}

// The hosts `belmont apply` waits for stand together as failed once one failed, as converged once
// every one runs its system, and as converging otherwise.
#[test]
fn outcome_replays_to_the_known_answer() {
    let replay = Replay::read();
    assert!(!replay.outcome.is_empty());
    for case in &replay.outcome {
        let folds = replay.folds(case.at);
        let declaration = folds.declaration.as_ref().expect("a declaration");
        let progress: Vec<Progress> = case
            .hosts
            .iter()
            .map(|name| {
                let host = declaration.payload.topology().hosts()[name];
                let system = declaration.payload.build(host).expect("a build").system();
                let deploy = folds.deploys.get(declaration, host);
                let statuses = &folds.statuses;
                statuses.progress(host, &system, declaration.offset, deploy)
            })
            .collect();
        let outcome: Outcome = progress.iter().collect();
        assert_eq!(format!("{outcome:?}"), case.outcome, "{case:?}");
    }
}

// A host's admission answers who writes a topic from the newest declaration's topology: its own
// records by the roles, and a topic the declaration states by the hosts it names for it, so a
// host a newer declaration leaves out of a topic's writers writes it no longer.
#[test]
fn writers_replay_to_the_known_answer() {
    let replay = Replay::read();
    assert!(!replay.writes.is_empty());
    let cluster: Id<Cluster> = CLUSTER.parse().expect("an id");
    for case in &replay.writes {
        let admission = Admission::new(cluster);
        admission.set_declarations(watch::channel(replay.folds(case.at).declaration).1);
        let writes = admission.writes(&case.endpoint, &case.topic);
        assert_eq!(writes, case.writes, "{case:?}");
    }
}
