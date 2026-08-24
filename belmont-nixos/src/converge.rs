//! The converge loop: fold the event topic to this host's newest Deploy and
//! its own newest Status, and each pass derive the observed outcome from the
//! generation on the disk and publish it exactly when the log does not already
//! say it. The fold is a task and the passes are another beside it: the fold
//! reads, the passes act. The Status is derived on every pass: no in-process
//! memory survives one, so a daemon killed by its own switch replays and
//! publishes what its predecessor never could.

use std::convert::Infallible;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Context, Result};
use belmont_log::{Dial, Fold, Latest, Log, Position, Record};
use identity::EndpointId;
use protocol::{Deploy, Event, Hash, Status, Topology, status::Outcome};
use tracing::{info, warn};

use crate::switch::{Switch, SwitchStatus};
use crate::watchdog;

/// The pace: how often a pass runs with nothing landing.
///
/// It carries the retry of a failed switch and the re-derivation of anything a
/// crash left undone. A record this host's fold reads wakes a pass of its own,
/// so an instruction is acted on as it lands and the pace is what a quiet log
/// leaves.
const TICK: Duration = Duration::from_mins(5);

/// The unit's `WatchdogSec=` bounds how long this daemon may go without
/// reporting itself alive, and every step of this loop reports
/// ([`crate::watchdog`]). The bound has to outlast the pace with room for a
/// round the log did not answer, which is the backoff between two dials.
const _: () = assert!(
    TICK.as_secs() * 3 <= protocol::Machine::declared().watchdog_seconds,
    "the daemon unit's watchdog is shorter than three converge ticks"
);

/// The state the fold writes and the passes beside it read.
type Shared = Arc<RwLock<State>>;

/// What woke a pass.
///
/// A failed switch is attempted again on a paced wake alone, which is the pace
/// itself holding the retry off: nothing reconstructs from a clock which wake
/// this was, and a busy log cannot drive an attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wake {
    /// This host's fold read a record.
    Record,
    /// [`TICK`] passed with none.
    Paced,
}

/// What ended a pass.
///
/// The machine is re-observed on every pass and the log is not: a systemctl
/// that refuses costs this pass, because the next one reads the disk and the
/// units again, and a log that refuses costs the round, which re-derives from
/// a fresh replay. It is the line the builder draws between a fetch that
/// blipped and a record the log would not take.
#[derive(Debug)]
enum Failure {
    /// The machine did not answer.
    Machine(anyhow::Error),
    /// The log did not take a record.
    Log(anyhow::Error),
}

/// This reader's name at the broker.
///
/// The fold commits no position and recovers by replay, so the name only has to
/// be its own.
const CONSUMER: &str = "converge";

/// What a pass writes outside the log: the newest Deploy's topology, held as
/// one watched value every consumer derives its own answer from.
///
/// The object service reads which hosts to ask and whether this host is one of
/// them; the dialer reads which hosts carry the log; the mesh endpoint reads
/// which peers reach this host. The topology is carried in each Deploy, so a
/// host added at runtime reaches every other one on its own first Deploy, and
/// the credential's bootstrap values serve a host with no topology yet.
#[derive(Debug)]
pub(crate) struct TopologyWatch {
    /// This host, whom every consumer reads the topology against.
    pub endpoint: EndpointId,
    /// The cluster's newest topology; `None` while no Deploy names one.
    pub topology: tokio::sync::watch::Sender<Option<Topology>>,
}

impl TopologyWatch {
    /// Writes the newest topology through.
    ///
    /// Every list is parsed before a Deploy reaches the fold, so a topology in
    /// hand is a topology of endpoint ids and the write is total.
    fn note(&self, state: &State) {
        self.topology.send(state.topology.get().cloned()).ok();
    }
}

/// The folded state: the log reduced to this host's newest Deploy, its own
/// newest Status, and the cluster's newest topology.
#[derive(Debug, PartialEq)]
struct State {
    /// This host's endpoint. An instruction naming anyone else folds to
    /// nothing; the topology is the cluster's and folds from every Deploy.
    endpoint: EndpointId,
    /// The newest Deploy naming this host.
    deploy: Latest<Deploy>,
    /// The newest Status from this host, which is what the log already records
    /// and what a pass decides against.
    status: Latest<Status>,
    /// The newest topology any Deploy names, kept apart from `deploy`.
    ///
    /// A Deploy that names no topology supersedes the switch without demoting
    /// the addresses.
    topology: Latest<Topology>,
}

impl State {
    /// Returns the state a fresh replay folds into.
    fn new(endpoint: EndpointId) -> Self {
        Self {
            endpoint,
            deploy: Latest::default(),
            status: Latest::default(),
            topology: Latest::default(),
        }
    }

    /// Folds one event in.
    ///
    /// Every record arrives from the log, at the offset the broker assigned it,
    /// so one record folds once however many times it is delivered.
    fn fold(&mut self, record: Record<Event>) {
        let (envelope, event) = record.into_parts();
        match event {
            Event::Deploy(deploy) => self.deploy(deploy, envelope),
            Event::Status(status) => self.status(status, envelope),
            Event::Head(_) | Event::Build(_) | Event::Refusal(_) => {}
        }
    }

    /// Folds one `Deploy` in, and the topology it carries.
    ///
    /// The topology is held apart, so a Deploy that names none supersedes the
    /// switch without demoting the addresses. It is also the cluster's rather
    /// than this host's: every Deploy of a revision carries the same one, so
    /// the newest to land decides whichever host it instructs. That is how a
    /// host the lock has just gained reaches every other one — on its own
    /// Deploy, moving no other host's digest.
    fn deploy(&mut self, deploy: Deploy, envelope: Record<()>) {
        if let Some(topology) = deploy.topology.clone() {
            self.topology
                .observe(Record::from_parts(envelope, topology));
        }
        if deploy.endpoint != self.endpoint {
            return;
        }
        self.deploy.observe(Record::from_parts(envelope, deploy));
    }

    /// Folds one `Status` in.
    fn status(&mut self, status: Status, envelope: Record<()>) {
        if status.endpoint != self.endpoint {
            return;
        }
        self.status.observe(Record::from_parts(envelope, status));
    }

    /// Returns whether the log already says `outcome` for the Deploy
    /// `digest` names from this host.
    fn already_published(&self, digest: &Hash, outcome: Outcome) -> bool {
        self.status
            .get()
            .is_some_and(|said| said.digest == *digest && said.outcome == outcome)
    }
}

/// Returns the daemon's one read of the log: this host's own Deploys, its own
/// Statuses, and the topology every Deploy carries.
///
/// The fold is the only writer of `state`; the passes beside it read.
fn reduce(state: Shared) -> Fold<Shared> {
    Fold::new(state).on::<Event>(|state: &mut Shared, record| {
        state.write().expect("this host's state").fold(record);
    })
}

/// Converges forever: dial, fold, and a pass per wake beside it.
pub(crate) async fn run<S: Switch>(
    dialer: Arc<dyn Dial>,
    switch: S,
    addresses: TopologyWatch,
) -> Infallible {
    belmont_log::rounds(&*dialer, "converge", |deploys| {
        round(&*dialer, &switch, &addresses, deploys)
    })
    .await
}

/// Runs one round: two connections of this loop's own, the fold, and the
/// passes beside it.
///
/// The fold's tail must never queue behind a publish: a [`Log`] is one
/// connection and is never shared, so `deploys` and the publisher this dials
/// beside it are two opens and never one handle twice.
async fn round<S: Switch>(
    dialer: &dyn Dial,
    switch: &S,
    addresses: &TopologyWatch,
    deploys: Log,
) -> Result<()> {
    let publisher = dialer.dial().await.map_err(anyhow::Error::from_boxed)?;
    let state: Shared = Arc::new(RwLock::new(State::new(addresses.endpoint)));
    let fold = reduce(state.clone());
    let mut at = fold.position();
    info!(endpoint = %addresses.endpoint, "folding the event topic");
    tokio::select! {
        result = fold.follow(&deploys, CONSUMER) => Ok(result?),
        result = passes(&state, &mut at, switch, &publisher, addresses) => result,
    }
}

/// Runs a pass per wake, forever, over the state the fold beside it writes.
///
/// A wake is a record this host's fold read or [`TICK`] with none, and the
/// pass is told which, because the pace is what holds a retry off. The first
/// pass waits for the replay, so nothing reads an empty fold as a host with no
/// instruction.
///
/// A machine that refuses is warned and re-observed on the next pass; only the
/// log ends the round. Each pass reports this daemon alive to its supervisor.
async fn passes<S: Switch>(
    state: &Shared,
    at: &mut Position,
    switch: &S,
    publisher: &Log,
    addresses: &TopologyWatch,
) -> Result<()> {
    at.replayed().await?;
    let mut pace = tokio::time::interval_at(tokio::time::Instant::now() + TICK, TICK);
    // A long pass must not be followed by a burst of catch-up ticks.
    pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The replay is what the first pass acts on, so it is a record wake: a
    // failed switch a fresh round inherits waits for the pace, however often
    // the round re-derives.
    let mut wake = Wake::Record;
    loop {
        match pass(state, switch, publisher, addresses, wake).await {
            Ok(()) => {}
            Err(Failure::Machine(e)) => {
                let refused: &dyn std::error::Error = e.as_ref();
                warn!(
                    error = refused,
                    "the machine did not answer; the next pass observes again"
                );
            }
            Err(Failure::Log(e)) => return Err(e),
        }
        watchdog::alive();
        wake = tokio::select! {
            _ = pace.tick() => Wake::Paced,
            result = at.changed() => {
                result?;
                Wake::Record
            }
        };
    }
}

/// Runs one pass: write the addresses, observe, publish on difference, act.
async fn pass<S: Switch>(
    state: &Shared,
    switch: &S,
    publisher: &Log,
    addresses: &TopologyWatch,
    wake: Wake,
) -> Result<(), Failure> {
    // The topology is carried in each Deploy and written through before any
    // switch work, so the addresses are current even while a deploy is
    // mid-flight.
    addresses.note(&state.read().expect("this host's state"));

    // No Deploy yet: genesis's business is the disk, and this pass has nothing
    // to derive an outcome from.
    let Some(deploy) = state
        .read()
        .expect("this host's state")
        .deploy
        .get()
        .cloned()
    else {
        return Ok(());
    };
    let closure = &deploy.store_path;
    let status = switch.status(closure).await.map_err(Failure::Machine)?;

    if status == SwitchStatus::Running {
        // Mid-mutation, and the running unit outranks the disk:
        // switch-to-configuration sets /run/current-system inside activate,
        // ahead of the units it starts and restarts, so the generation
        // already reads as the deployed closure while the switch is still
        // working. Judgment waits for the pass that sees the unit gone.
        // Nothing is observed yet, and nothing unobservable is published, so
        // the outcome set stays {Switched, Failed}.
        return Ok(());
    }

    if switch.current().as_ref() == Some(closure) {
        // Converged, however that came to be: this process's own launch, a
        // predecessor the switch killed, a crash between activate and
        // publish. The derivation cannot tell them apart, which is the point.
        // A unit that failed after the generation flipped is a partial
        // activation: switched, with the failure as diagnostic detail.
        let detail = match &status {
            SwitchStatus::Failed(failure) => {
                format!("switched; the activation reported a failure: {failure}")
            }
            SwitchStatus::Clear | SwitchStatus::Dead | SwitchStatus::Running => "switched".into(),
        };
        publish_status(state, &deploy, Outcome::Switched, &detail, publisher).await?;
        // A dead attempt still loaded turns every later activation's exit
        // code to 4; nothing is running here, so clear what is loaded.
        if status != SwitchStatus::Clear {
            switch.clear().await.map_err(Failure::Machine)?;
        }
        return Ok(());
    }

    if let SwitchStatus::Failed(detail) = &status {
        // The unit's result and journal tail, captured before any clear
        // destroys them and published once per (digest, outcome). Retries that
        // fail the same way add journal, not records.
        publish_status(state, &deploy, Outcome::Failed, detail, publisher).await?;
        // The pace carries the retry: an attempt is due on a paced wake and on
        // no other, so the record reporting the failure cannot drive one and
        // neither can a round that re-derived a moment ago.
        if wake == Wake::Paced {
            info!(store_path = %deploy.store_path, "retrying the failed switch");
            switch.start(closure).await.map_err(Failure::Machine)?;
        }
        return Ok(());
    }

    // Due and unattempted: a fresh Deploy, a rebooted machine, or an attempt
    // an operator cleared. Launch now, on any wake; only re-tries are
    // paced.
    info!(store_path = %deploy.store_path, "switching");
    switch.start(closure).await.map_err(Failure::Machine)?;
    Ok(())
}

/// Publishes the observed outcome when the fold does not already say it.
///
/// Identity is (digest, outcome): the detail is diagnostic, not a new record,
/// so a retry failing with a fresh journal republishes nothing.
async fn publish_status(
    state: &Shared,
    deploy: &Deploy,
    outcome: Outcome,
    detail: &str,
    publisher: &Log,
) -> Result<(), Failure> {
    let event = {
        let state = state.read().expect("this host's state");
        if state.already_published(&deploy.digest, outcome) {
            return Ok(());
        }
        Event::from(Status {
            endpoint: state.endpoint,
            digest: deploy.digest,
            outcome,
            detail: detail.to_owned(),
        })
    };
    // The guard above is the fold's, so a status published and not yet read
    // back is published again and the two records fold to the one state they
    // carry.
    publisher
        .publish(&event)
        .await
        .context("publishing status")
        .map_err(Failure::Log)?;
    match outcome {
        Outcome::Switched => info!(store_path = %deploy.store_path, "converged"),
        Outcome::Failed => {
            warn!(store_path = %deploy.store_path, detail = %detail, "converge failed");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use belmont_log::{Published, fixture};
    use protocol::{Digest, Rev, StorePath};

    use super::*;

    // Returns the endpoint id derived from the one-byte key `n`.
    fn endpoint(n: u8) -> EndpointId {
        identity::SecretKey::from_bytes(&[n; 32]).public()
    }

    // Returns the revision `n` names.
    fn rev(n: u8) -> Rev {
        format!("{n:02x}").repeat(20).parse().expect("a revision")
    }

    // Returns the digest of generation `n`, as a Deploy names it.
    fn digest(n: u8) -> Hash {
        Hash::from([n; 32])
    }

    // Returns the toplevel of generation `n`.
    fn toplevel(n: u8) -> StorePath {
        format!("/nix/store/{}-toplevel", Digest::from([n; Digest::LEN]))
            .parse()
            .expect("a store path")
    }

    // Returns a Deploy instructing `host` to converge on generation `n`.
    fn deploy(host: u8, n: u8) -> Deploy {
        Deploy {
            endpoint: endpoint(host),
            rev: rev(n),
            digest: digest(n),
            store_path: toplevel(n),
            apps: vec![],
            topology: None,
            closure: Hash::from([n; 32]),
        }
    }

    // Returns `host`'s Status for generation `n`.
    fn status(host: u8, n: u8, outcome: Outcome) -> Status {
        Status {
            endpoint: endpoint(host),
            digest: digest(n),
            outcome,
            detail: String::new(),
        }
    }

    // Scripted observations, recording what the pass asked of it. The whole
    // systemd surface sits behind five fields.
    #[derive(Default)]
    struct FakeSwitch {
        current: Option<StorePath>,
        status: SwitchStatus,
        // What the machine refuses every read with, where it refuses at all.
        refuses: Option<&'static str>,
        started: Mutex<Vec<StorePath>>,
        cleared: Mutex<u32>,
    }

    impl Switch for FakeSwitch {
        fn current(&self) -> Option<StorePath> {
            self.current.clone()
        }

        async fn status(&self, _closure: &StorePath) -> Result<SwitchStatus> {
            match self.refuses {
                Some(words) => Err(anyhow::anyhow!("{words}")),
                None => Ok(self.status.clone()),
            }
        }

        async fn clear(&self) -> Result<()> {
            *self.cleared.lock().unwrap() += 1;
            Ok(())
        }

        async fn start(&self, closure: &StorePath) -> Result<()> {
            self.started.lock().unwrap().push(closure.clone());
            Ok(())
        }
    }

    // Returns a handle on `broker`.
    async fn scratch(broker: &fixture::Broker) -> Log {
        Log::open(broker.at()).await.unwrap()
    }

    // Returns every Status the log holds, in order. This is what a pass is
    // asserted to have published.
    async fn statuses(log: &Log) -> Vec<Status> {
        log.replay::<Event>()
            .await
            .unwrap()
            .into_iter()
            .filter_map(|record| match record.payload {
                Event::Status(status) => Some(status),
                Event::Head(_) | Event::Build(_) | Event::Deploy(_) | Event::Refusal(_) => None,
            })
            .collect()
    }

    // Returns a watch over the topology, with the receiver to read it back.
    fn addresses() -> (
        TopologyWatch,
        tokio::sync::watch::Receiver<Option<Topology>>,
    ) {
        let (topology, watching) = tokio::sync::watch::channel(None);
        (
            TopologyWatch {
                endpoint: endpoint(b'a'),
                topology,
            },
            watching,
        )
    }

    // Returns the envelope of a record at `offset`.
    fn envelope(offset: u64) -> Record<()> {
        Record {
            offset,
            published: Published::micros(100 + offset),
            payload: (),
        }
    }

    // Returns the fold `round` runs, as a task of its own, with the position
    // and the publisher a pass takes. The tests drive the passes one at a
    // time, so the position is consulted only where a test waits for the fold
    // to read a record the pass beside it published.
    async fn folding(broker: &fixture::Broker) -> (Shared, Position, Log) {
        let state: Shared = Arc::new(RwLock::new(State::new(endpoint(b'a'))));
        let fold = reduce(state.clone());
        let at = fold.position();
        let log = scratch(broker).await;
        tokio::spawn(async move { fold.follow(&log, CONSUMER).await });
        at.replayed().await.expect("the fold's replay");
        (state, at, scratch(broker).await)
    }

    // Waits for this host's fold to hold what a pass beside it published.
    async fn folded(state: &Shared, at: &mut Position, ready: impl Fn(&State) -> bool) {
        while !ready(&state.read().expect("this host's state")) {
            at.changed().await.expect("the fold beside the pass");
        }
    }

    // Folds one Deploy into the shared state, as the log's delivery does.
    fn deployed(state: &Shared, deploy: Deploy, at: Record<()>) {
        state.write().expect("this host's state").deploy(deploy, at);
    }

    // Folds one Status into the shared state, as the log's delivery does.
    fn observed(state: &Shared, status: Status, at: Record<()>) {
        state.write().expect("this host's state").status(status, at);
    }

    #[test]
    fn shuffled_replay_folds_to_this_hosts_newest_records() {
        let deploys = [
            (deploy(b'a', 1), 0),
            (deploy(b'b', 2), 1),
            (deploy(b'a', 3), 2),
            (deploy(b'b', 4), 3),
        ];
        let published = [
            (status(b'a', 1, Outcome::Switched), 0),
            (status(b'b', 2, Outcome::Failed), 1),
            (status(b'a', 1, Outcome::Failed), 2),
        ];

        let mut ordered = State::new(endpoint(b'a'));
        for (d, offset) in &deploys {
            ordered.deploy(d.clone(), envelope(*offset));
        }
        for (s, offset) in &published {
            ordered.status(s.clone(), envelope(*offset));
        }

        let mut shuffled = State::new(endpoint(b'a'));
        for (d, offset) in deploys.iter().rev().chain(&deploys) {
            shuffled.deploy(d.clone(), envelope(*offset));
        }
        for (s, offset) in published.iter().rev().chain(&published) {
            shuffled.status(s.clone(), envelope(*offset));
        }

        assert_eq!(ordered, shuffled);
        assert_eq!(ordered.deploy.get().unwrap().store_path, toplevel(3));
        assert_eq!(ordered.status.get().unwrap().outcome, Outcome::Failed);
    }

    #[test]
    fn records_naming_another_host_fold_to_nothing() {
        let mut state = State::new(endpoint(b'a'));
        state.deploy(deploy(b'b', 1), envelope(7));
        state.status(status(b'b', 1, Outcome::Switched), envelope(7));
        assert_eq!(state.deploy.get(), None);
        assert_eq!(state.status.get(), None);
    }

    // The topology is the cluster's, so it folds from a Deploy instructing
    // anyone. A host the lock has just gained is named by its own Deploy and
    // by nobody else's, and every other host's membership has to learn it
    // there or refuse the newcomer forever.
    #[test]
    fn the_topology_folds_from_a_deploy_instructing_another_host() {
        let mut state = State::new(endpoint(b'a'));
        let joining = Deploy {
            topology: Some(Topology {
                log: vec![endpoint(1)],
                object: Vec::new(),
                member: vec![endpoint(b'a'), endpoint(b'b')],
            }),
            ..deploy(b'b', 1)
        };
        state.deploy(joining, envelope(7));
        assert_eq!(state.deploy.get(), None);
        assert_eq!(
            state.topology.get().map(|topology| topology.member.clone()),
            Some(vec![endpoint(b'a'), endpoint(b'b')])
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn converged_pass_with_its_status_published_publishes_nothing() {
        let broker = fixture::Broker::start();
        let (addresses, _watching) = addresses();
        let switch = FakeSwitch {
            current: Some(toplevel(1)),
            ..FakeSwitch::default()
        };
        let (state, _at, publisher) = folding(&broker).await;
        deployed(&state, deploy(b'a', 1), envelope(0));
        observed(
            &state,
            Status {
                detail: "switched".into(),
                ..status(b'a', 1, Outcome::Switched)
            },
            envelope(0),
        );

        pass(&state, &switch, &publisher, &addresses, Wake::Record)
            .await
            .unwrap();
        assert_eq!(statuses(&publisher).await, []);
        assert_eq!(*switch.started.lock().unwrap(), Vec::<StorePath>::new());
    }

    // A pass publishes the outcome and does not wait for it, so a pass that
    // runs before this host's fold reads the record publishes it again. Every
    // such record carries the one (digest, outcome) the host observed, so the
    // duplicates fold to one state; and once the fold holds the record the
    // guard is derived from it and no pass publishes another.
    #[tokio::test(flavor = "multi_thread")]
    async fn duplicate_outcomes_fold_to_one_state() {
        let broker = fixture::Broker::start();
        let (addresses, _watching) = addresses();
        let switch = FakeSwitch {
            current: Some(toplevel(1)),
            ..FakeSwitch::default()
        };
        let (state, mut at, publisher) = folding(&broker).await;
        deployed(&state, deploy(b'a', 1), envelope(0));

        for _ in 0..3 {
            pass(&state, &switch, &publisher, &addresses, Wake::Record)
                .await
                .unwrap();
        }
        let seen = statuses(&publisher).await;
        assert!(!seen.is_empty(), "the pass published no outcome at all");
        for status in &seen {
            assert_eq!(status.outcome, Outcome::Switched);
            assert_eq!(status.digest, digest(1));
        }

        // The one state those records fold to, which is what the next pass
        // reads its guard off.
        folded(&state, &mut at, |state| {
            state.already_published(&digest(1), Outcome::Switched)
        })
        .await;
        let recorded = statuses(&publisher).await.len();
        for _ in 0..3 {
            pass(&state, &switch, &publisher, &addresses, Wake::Record)
                .await
                .unwrap();
        }
        assert_eq!(statuses(&publisher).await.len(), recorded);
    }

    // The predecessor switched and died before publishing. The restarted daemon
    // replays the log as it stands, observes current == deployed, and publishes
    // the Switched its predecessor never could.
    #[tokio::test(flavor = "multi_thread")]
    async fn crashed_predecessor_s_switch_is_derived_not_lost() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        log.publish_all([
            &Event::from(deploy(b'a', 1)),
            &Event::from(Status {
                detail: "switched".into(),
                ..status(b'a', 1, Outcome::Switched)
            }),
            &Event::from(deploy(b'a', 2)),
        ])
        .await
        .unwrap();

        // The restarted daemon: a fresh replay, the disk already switched.
        let (state, _at, publisher) = folding(&broker).await;
        let switch = FakeSwitch {
            current: Some(toplevel(2)),
            ..FakeSwitch::default()
        };
        let (addresses, _watching) = addresses();
        pass(&state, &switch, &publisher, &addresses, Wake::Record)
            .await
            .unwrap();

        let seen = statuses(&publisher).await;
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1].digest, digest(2));
        assert_eq!(seen[1].outcome, Outcome::Switched);
    }

    // The pace carries the retry: an attempt is due on a paced wake and on no
    // other. A record wake, which is this host's fold reading the very failure
    // the pass published, publishes and starts nothing; the paced wake behind it
    // is the attempt. The failure is published once per (digest, outcome)
    // whichever wake reaches it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_switch_is_retried_on_a_paced_wake_and_on_no_other() {
        let broker = fixture::Broker::start();
        let (addresses, _watching) = addresses();
        let switch = FakeSwitch {
            current: Some(toplevel(1)),
            status: SwitchStatus::Failed(
                "belmont-switch-2.service: result=exit-code status=1".into(),
            ),
            ..FakeSwitch::default()
        };
        let (state, mut at, publisher) = folding(&broker).await;
        deployed(&state, deploy(b'a', 2), envelope(1));

        // The record wakes publish the failure and start nothing.
        for _ in 0..2 {
            pass(&state, &switch, &publisher, &addresses, Wake::Record)
                .await
                .unwrap();
        }
        let seen = statuses(&publisher).await;
        assert!(!seen.is_empty(), "the pass published no failure at all");
        for status in &seen {
            assert_eq!(status.outcome, Outcome::Failed);
            assert_eq!(status.digest, digest(2));
            assert!(
                status.detail.contains("result=exit-code"),
                "{}",
                status.detail
            );
        }
        assert_eq!(*switch.started.lock().unwrap(), Vec::<StorePath>::new());

        // The paced wake is the attempt.
        pass(&state, &switch, &publisher, &addresses, Wake::Paced)
            .await
            .unwrap();
        assert_eq!(*switch.started.lock().unwrap(), [toplevel(2)]);

        // The duplicates those record wakes published fold to the one state
        // the host observed, and no further wake of either kind publishes
        // another.
        folded(&state, &mut at, |state| {
            state.already_published(&digest(2), Outcome::Failed)
        })
        .await;
        let recorded = statuses(&publisher).await.len();
        for wake in [Wake::Record, Wake::Paced] {
            pass(&state, &switch, &publisher, &addresses, wake)
                .await
                .unwrap();
        }
        assert_eq!(statuses(&publisher).await.len(), recorded);
        assert_eq!(switch.started.lock().unwrap().len(), 2);
    }

    // The machine is re-observed on every pass and the log is not, so a
    // systemctl that refuses ends this pass and the loop above it warns and
    // derives again, where a log that refuses tears the round down and replays
    // the whole topic.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_machine_that_refuses_ends_the_pass_and_not_the_round() {
        let broker = fixture::Broker::start();
        let (addresses, _watching) = addresses();
        let switch = FakeSwitch {
            current: Some(toplevel(1)),
            refuses: Some("Failed to list units: Connection timed out"),
            ..FakeSwitch::default()
        };
        let (state, _at, publisher) = folding(&broker).await;
        deployed(&state, deploy(b'a', 2), envelope(1));

        let refused = pass(&state, &switch, &publisher, &addresses, Wake::Paced)
            .await
            .expect_err("the machine refused");
        let Failure::Machine(e) = &refused else {
            panic!("expected a machine refusal, got {refused:?}");
        };
        assert!(e.to_string().contains("Connection timed out"), "{e}");
        assert_eq!(statuses(&publisher).await, []);
        assert_eq!(*switch.started.lock().unwrap(), Vec::<StorePath>::new());
    }

    // Acting is prompt and only retries are paced, so a fresh instruction
    // launches on any wake.
    #[tokio::test(flavor = "multi_thread")]
    async fn due_closure_launches_and_publishes_nothing_yet() {
        let broker = fixture::Broker::start();
        let (addresses, _watching) = addresses();
        let switch = FakeSwitch {
            current: Some(toplevel(1)),
            ..FakeSwitch::default()
        };
        let (state, _at, publisher) = folding(&broker).await;
        deployed(&state, deploy(b'a', 2), envelope(1));

        pass(&state, &switch, &publisher, &addresses, Wake::Record)
            .await
            .unwrap();
        assert_eq!(statuses(&publisher).await, []);
        assert_eq!(*switch.started.lock().unwrap(), [toplevel(2)]);
    }

    // Mid-mutation is not an outcome. A running unit publishes nothing and
    // launches nothing, and the outcome set stays {Switched, Failed}.
    #[tokio::test(flavor = "multi_thread")]
    async fn running_switch_defers_the_pass() {
        let broker = fixture::Broker::start();
        let (addresses, _watching) = addresses();
        let switch = FakeSwitch {
            current: Some(toplevel(1)),
            status: SwitchStatus::Running,
            ..FakeSwitch::default()
        };
        let (state, _at, publisher) = folding(&broker).await;
        deployed(&state, deploy(b'a', 2), envelope(1));

        pass(&state, &switch, &publisher, &addresses, Wake::Record)
            .await
            .unwrap();
        assert_eq!(statuses(&publisher).await, []);
        assert_eq!(*switch.started.lock().unwrap(), Vec::<StorePath>::new());
    }

    // The generation flips inside the activation, ahead of the units it starts,
    // so a running switch is observed beside a disk that already reads as
    // converged. The running unit wins. The Status the log ends up with is
    // derived after the unit is gone, here a partial activation whose failure
    // is carried as the Switched's detail.
    #[tokio::test(flavor = "multi_thread")]
    async fn switch_running_past_the_generation_flip_defers_the_status() {
        let broker = fixture::Broker::start();
        let (addresses, _watching) = addresses();
        let (state, _at, publisher) = folding(&broker).await;
        deployed(&state, deploy(b'a', 2), envelope(1));

        let activating = FakeSwitch {
            current: Some(toplevel(2)),
            status: SwitchStatus::Running,
            ..FakeSwitch::default()
        };
        pass(&state, &activating, &publisher, &addresses, Wake::Record)
            .await
            .unwrap();
        assert_eq!(statuses(&publisher).await, []);
        assert_eq!(*activating.cleared.lock().unwrap(), 0);

        // The unit exits 4: a unit failed to start after the generation
        // flipped. The pass that sees the dead unit derives the failure.
        let partial = FakeSwitch {
            current: Some(toplevel(2)),
            status: SwitchStatus::Failed(
                "belmont-switch-2.service: result=exit-code status=4".into(),
            ),
            ..FakeSwitch::default()
        };
        pass(&state, &partial, &publisher, &addresses, Wake::Record)
            .await
            .unwrap();
        let seen = statuses(&publisher).await;
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].outcome, Outcome::Switched);
        assert!(seen[0].detail.contains("status=4"), "{}", seen[0].detail);
    }

    // A dead attempt left in memory turns every later activation's exit code to
    // 4, so a converged pass clears it.
    #[tokio::test(flavor = "multi_thread")]
    async fn converged_pass_clears_the_failed_instances() {
        let broker = fixture::Broker::start();
        let (addresses, _watching) = addresses();
        let switch = FakeSwitch {
            current: Some(toplevel(2)),
            status: SwitchStatus::Dead,
            ..FakeSwitch::default()
        };
        let (state, _at, publisher) = folding(&broker).await;
        deployed(&state, deploy(b'a', 2), envelope(1));
        observed(&state, status(b'a', 2, Outcome::Switched), envelope(0));

        pass(&state, &switch, &publisher, &addresses, Wake::Record)
            .await
            .unwrap();
        assert_eq!(statuses(&publisher).await, []);
        assert_eq!(*switch.cleared.lock().unwrap(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn addresses_are_set_from_the_first_deploy() {
        let broker = fixture::Broker::start();
        let (addresses, watching) = addresses();
        let switch = FakeSwitch::default();
        let (state, _at, publisher) = folding(&broker).await;

        pass(&state, &switch, &publisher, &addresses, Wake::Record)
            .await
            .unwrap();
        assert!(watching.borrow().is_none());

        deployed(
            &state,
            Deploy {
                topology: Some(Topology {
                    log: vec![endpoint(1)],
                    object: vec![endpoint(b'a'), endpoint(2)],
                    member: vec![endpoint(b'a'), endpoint(1), endpoint(2)],
                }),
                ..deploy(b'a', 1)
            },
            envelope(0),
        );
        pass(&state, &switch, &publisher, &addresses, Wake::Record)
            .await
            .unwrap();
        assert_eq!(
            *watching.borrow(),
            Some(Topology {
                log: vec![endpoint(1)],
                object: vec![endpoint(b'a'), endpoint(2)],
                member: vec![endpoint(b'a'), endpoint(1), endpoint(2)],
            })
        );

        // A newer instruction that says nothing about topology supersedes
        // the switch without demoting the addresses.
        deployed(&state, deploy(b'a', 2), envelope(5));
        pass(&state, &switch, &publisher, &addresses, Wake::Record)
            .await
            .unwrap();
        assert_eq!(
            watching.borrow().as_ref().map(|t| t.log.clone()),
            Some(vec![endpoint(1)])
        );
        assert_eq!(
            state
                .read()
                .expect("this host's state")
                .deploy
                .get()
                .unwrap()
                .store_path,
            toplevel(2)
        );
    }
}
