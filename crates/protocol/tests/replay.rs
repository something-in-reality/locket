//! A recorded log, replayed: each topic's records folded in the log's order, and every decision
//! held to the answer the log records. The log is `tests/replay/log.toml`.

use std::collections::BTreeSet;

use identity::{EndpointId, Host, Id, Name};
use jiff::Timestamp;
use log::{Access, Offset, Record};
use nix::{FlakeRef, StorePath, System};
use object::Closure;
use protocol::{Declaration, Deploy, Deploys, Newest, Provision, Status, Statuses, Topology};
use serde::Deserialize;

/// The recorded log.
const RECORDED: &str = include_str!("replay/log.toml");

/// The recorded log: each topic's records, and the decisions they replay to.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Replay {
    declaration: Vec<Recorded<RecordedDeclaration>>,
    deploy: Vec<Recorded<RecordedDeploy>>,
    status: Vec<Recorded<RecordedStatus>>,
    provision: Vec<Recorded<RecordedProvision>>,
    decisions: Decisions,
    retry: Vec<Retry>,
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

#[derive(Debug, Deserialize)]
struct RecordedDeclaration {
    source: StorePath,
    closure: Closure,
    belmont: FlakeRef,
    topology: Topology,
}

/// A `Deploy`'s payload: a system and its closure, or the build's error.
#[derive(Debug, Deserialize)]
struct RecordedDeploy {
    host: Id<Host>,
    declaration: u64,
    system: Option<StorePath>,
    closure: Option<Closure>,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RecordedStatus {
    system: StorePath,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RecordedProvision {
    declaration: u64,
    error: Option<String>,
}

/// What the decisions answer over the whole log.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Decisions {
    /// The offset of the last record the decisions read.
    at: u64,
    provisioned: bool,
    switch: Vec<Switch>,
    missing: Vec<Missing>,
    built: Vec<Built>,
    keep: Vec<Keep>,
    overview: Vec<Overview>,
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

/// Whether `host`'s system at `out_path` for the declaration at `declaration` is built.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Built {
    host: Id<Host>,
    declaration: u64,
    out_path: StorePath,
    built: bool,
}

/// The closures `holder` keeps.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Keep {
    holder: Id<Host>,
    closures: BTreeSet<Closure>,
}

/// One host's overview, by the offsets of its newest `Deploy`, its newest successful `Status`
/// and its held failed switch.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Overview {
    host: Name,
    declared: Option<u64>,
    running: Option<u64>,
    failed: Option<u64>,
}

/// What the newest declaration's topology decides.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TopologyAnswers {
    admitted: BTreeSet<EndpointId>,
    holders: BTreeSet<Id<Host>>,
    writes: Vec<Writes>,
}

/// Whether `endpoint` writes `topic`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Writes {
    endpoint: EndpointId,
    topic: String,
    writes: bool,
}

/// Returns the result an optional error records.
fn result<T>(error: Option<&String>, ok: impl FnOnce() -> T) -> Result<T, String> {
    error.cloned().map_or_else(|| Ok(ok()), Err)
}

/// The folds of the recorded log.
struct Folds {
    declarations: Newest<Declaration>,
    deploys: Deploys,
    statuses: Statuses,
    provisions: Newest<Provision>,
}

impl Replay {
    fn read() -> Replay {
        toml::from_str(RECORDED).expect("the recorded log")
    }

    /// Returns each topic folded up to the record at `at`, every record delivered twice: once in
    /// the log's order, then again, as a reconnecting subscription redelivers it.
    fn folds(&self, at: u64) -> Folds {
        let declarations = self.declaration.iter().map(|recorded| {
            recorded.record(|payload| Declaration {
                source: payload.source.clone(),
                closure: payload.closure,
                belmont: payload.belmont.clone(),
                topology: payload.topology.clone(),
            })
        });
        let deploys = self.deploy.iter().map(|recorded| {
            recorded.record(|payload| Deploy {
                host: payload.host,
                declaration: Offset::from(payload.declaration),
                result: result(payload.error.as_ref(), || {
                    (
                        System::from(payload.system.clone().expect("a system")),
                        payload.closure.expect("a closure"),
                    )
                }),
            })
        });
        let statuses = self.status.iter().map(|recorded| {
            recorded.record(|payload| Status {
                system: System::from(payload.system.clone()),
                result: result(payload.error.as_ref(), || ()),
            })
        });
        let provisions = self.provision.iter().map(|recorded| {
            recorded.record(|payload| Provision {
                declaration: Offset::from(payload.declaration),
                result: result(payload.error.as_ref(), || ()),
            })
        });
        Folds {
            declarations: twice(declarations, at),
            deploys: twice(deploys, at),
            statuses: twice(statuses, at),
            provisions: twice(provisions, at),
        }
    }
}

/// Returns the fold of `records` up to the offset `at`, in order, then of every such record again.
fn twice<T: Clone, S: Default + Extend<Record<T>>>(
    records: impl Iterator<Item = Record<T>>,
    at: u64,
) -> S {
    let at = Offset::from(at);
    let records: Vec<_> = records.filter(|record| record.offset <= at).collect();
    let mut folded = S::default();
    folded.extend(records.iter().cloned());
    folded.extend(records);
    folded
}

/// Holds converge's decisions over `folds` to `switch` and `missing`.
fn converge(folds: &Folds, switch: &[Switch], missing: &[Missing]) {
    for case in switch {
        let running = System::from(case.running.clone());
        let switched = protocol::switch(&folds.deploys, &folds.statuses, case.host, &running)
            .map(|(system, closure)| (system.store_path().clone(), *closure));
        let expected = case.system.clone().zip(case.closure);
        assert_eq!(switched, expected, "{case:?}");
    }
    for case in missing {
        let status = Status {
            system: System::from(case.system.clone()),
            result: result(case.error.as_ref(), || ()),
        };
        let missing = protocol::missing(&folds.deploys, &folds.statuses, case.host, &status);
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

// A failed switch stops converge until a newer Deploy of the system, which re-arms it once.
#[test]
fn failed_switch_retries_after_a_new_deploy() {
    let replay = Replay::read();
    assert!(!replay.retry.is_empty());
    for retry in &replay.retry {
        converge(&replay.folds(retry.at), &retry.switch, &retry.missing);
    }
}

#[test]
fn builder_replays_to_the_known_answer() {
    let replay = Replay::read();
    let folds = replay.folds(replay.decisions.at);
    for case in &replay.decisions.built {
        let declaration = Offset::from(case.declaration);
        let built = protocol::built(&folds.deploys, case.host, declaration, &case.out_path);
        assert_eq!(built, case.built, "{case:?}");
    }
}

#[test]
fn keep_replays_to_the_known_answer() {
    let replay = Replay::read();
    let folds = replay.folds(replay.decisions.at);
    for case in &replay.decisions.keep {
        let keep = protocol::keep(
            &folds.declarations,
            &folds.deploys,
            &folds.statuses,
            case.holder,
        );
        assert_eq!(keep, case.closures, "{case:?}");
    }
}

#[test]
fn overview_replays_to_the_known_answer() {
    let replay = Replay::read();
    let folds = replay.folds(replay.decisions.at);
    let overview = protocol::overview(&folds.declarations, &folds.deploys, &folds.statuses);
    let offsets: Vec<_> = overview
        .iter()
        .map(|(name, overview)| {
            let offset = |offset: Offset| u64::from(offset);
            (
                (*name).clone(),
                overview.declared.map(|deploy| offset(deploy.offset)),
                overview.running.map(|status| offset(status.offset)),
                overview.failed.map(|status| offset(status.offset)),
            )
        })
        .collect();
    let expected: Vec<_> = replay
        .decisions
        .overview
        .iter()
        .map(|case| (case.host.clone(), case.declared, case.running, case.failed))
        .collect();
    assert_eq!(offsets, expected);
    for (name, overview) in &overview {
        let topology = &folds
            .declarations
            .get()
            .expect("a declaration")
            .payload
            .topology;
        assert_eq!(topology.hosts()[*name], overview.host);
    }
}

#[test]
fn provisioner_replays_to_the_known_answer() {
    let replay = Replay::read();
    let folds = replay.folds(replay.decisions.at);
    assert_eq!(
        protocol::provisioned(&folds.declarations, &folds.provisions),
        replay.decisions.provisioned
    );
}

#[test]
fn topology_replays_to_the_known_answer() {
    let replay = Replay::read();
    let folds = replay.folds(replay.decisions.at);
    let answers = &replay.decisions.topology;
    let declaration = folds.declarations.get().expect("a declaration");
    assert_eq!(u64::from(declaration.offset), 11);
    let topology = &declaration.payload.topology;
    assert_eq!(topology.admitted(), answers.admitted);
    assert_eq!(topology.holders(), answers.holders);
    let access = Access::from(topology);
    for case in &answers.writes {
        assert_eq!(
            access.writes(case.endpoint, &case.topic),
            case.writes,
            "{case:?}"
        );
    }
}
