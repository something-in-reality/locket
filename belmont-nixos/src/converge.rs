//! The converge loop: fold the event topic to this host's newest Deploy and
//! its own newest Status, and each pass derive the observed outcome from the
//! generation on the disk and publish it exactly when the log does not already
//! say it. The fold is a task and the passes are another beside it: the fold
//! reads, the passes act. The Status is derived on every pass: no in-process
//! memory survives one, so a daemon killed by its own switch replays and
//! publishes what its predecessor never could.

use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use belmont_log::{Fold, Latest, Log, Position, Published, Record};
use identity::EndpointId;
use object::Peers;
use protocol::{Deploy, Event, Hash, Status, Topology, status::Outcome};
use tracing::{info, warn};

use crate::log::LogDialer;
use crate::retry::Backoff;
use crate::switch::{Switch, SwitchStatus};

/// The pace: how often a pass runs with nothing landing.
///
/// It carries the retry of a failed switch and the re-derivation of anything a
/// crash left undone. A record this host's fold reads wakes a pass of its own,
/// so an instruction is acted on as it lands and the pace is what a quiet log
/// leaves.
const TICK: Duration = Duration::from_mins(5);

/// The wait before a failed switch is attempted again, measured from the
/// failure record's own publication time.
///
/// The pace's own value: a failed switch is attempted again no sooner than a
/// paced wake reaches it, derived from the log rather than from which wake ran
/// the pass.
const RETRY: Duration = TICK;

/// The state the fold writes and the passes beside it read.
type Shared = Arc<RwLock<State>>;

/// This reader's name at the broker.
///
/// The fold commits no position and recovers by replay, so the name only has to
/// be its own.
const CONSUMER: &str = "converge";

/// What a pass writes outside the log.
///
/// The newest Deploy's topology, held as watched values every consumer reads
/// at its own moment of use.
///
/// The topology is carried in each Deploy, so a host added at runtime
/// reconverges on its first one and the credential's bootstrap values serve a
/// host with no Deploy of its own.
pub(crate) struct TopologyWatch {
    /// Whose presence is read out of the Deploy's object list.
    pub endpoint: EndpointId,
    /// The object peers: the cache's read-through order, and what enables
    /// replication on this host.
    pub peers: tokio::sync::watch::Sender<Peers>,
    /// The log hosts every dial asks first; empty while no Deploy names one.
    pub log: tokio::sync::watch::Sender<Vec<EndpointId>>,
}

impl TopologyWatch {
    /// Writes the newest topology through.
    ///
    /// Both lists are parsed before a Deploy reaches the fold, so a topology in
    /// hand is a topology of endpoint ids and the write is total.
    fn note(&self, state: &State) {
        let topology = state.topology.get();
        self.peers
            .send(topology.map_or_else(Peers::default, |t| Peers::new(t, self.endpoint)))
            .ok();
        self.log
            .send(topology.map(|t| t.log.clone()).unwrap_or_default())
            .ok();
    }
}

/// The folded state: the log reduced to this host's newest Deploy and its own
/// newest Status.
#[derive(Debug, PartialEq)]
struct State {
    /// This host's endpoint. Records naming anyone else fold to nothing.
    endpoint: EndpointId,
    /// The newest Deploy naming this host.
    deploy: Latest<Deploy>,
    /// The newest Status from this host, which is what the log already records
    /// and what a pass decides against.
    status: Latest<Status>,
    /// The newest topology, kept apart from `deploy`.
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
    /// switch without demoting the addresses.
    fn deploy(&mut self, deploy: Deploy, envelope: Record<()>) {
        if deploy.endpoint != self.endpoint {
            return;
        }
        if let Some(topology) = deploy.topology.clone() {
            self.topology
                .observe(Record::from_parts(envelope, topology));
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

    /// Returns whether a failed switch is due another attempt.
    ///
    /// Measured from this host's newest Status, which in the branch that reads
    /// it is the failure itself.
    fn retry(&self, now: Published) -> bool {
        self.status
            .published()
            .is_none_or(|failed| now >= failed + RETRY)
    }
}

/// Returns the daemon's one read of the log: this host's own Deploys and its
/// own Statuses.
///
/// The fold is the only writer of `state`; the passes beside it read.
fn reduce(state: Shared) -> Fold<Shared> {
    Fold::new(state).on::<Event>(|state: &mut Shared, record| {
        state.write().expect("this host's state").fold(record);
    })
}

/// Converges forever: dial, fold, and a pass per wake beside it.
///
/// A dead connection or a failed pass tears the round down; the backoff waits
/// it out and the next round re-derives everything from a fresh replay.
/// Recovery and steady state are the same code.
pub(crate) async fn run<S: Switch>(
    dialer: &LogDialer,
    switch: &S,
    addresses: &TopologyWatch,
) -> Result<()> {
    let mut backoff = Backoff::new();
    loop {
        let started = Instant::now();
        if let Err(e) = round(dialer, switch, addresses).await {
            warn!(
                error = &*e as &dyn std::error::Error,
                "the converge round died; re-deriving"
            );
        }
        tokio::time::sleep(backoff.after(started.elapsed())).await;
    }
}

/// Runs one round: two connections of this loop's own, the fold, and the
/// passes beside it.
///
/// The fold's tail must never queue behind a publish: a [`Log`] is one
/// connection and is never shared, so two opens is the whole of it.
async fn round<S: Switch>(dialer: &LogDialer, switch: &S, addresses: &TopologyWatch) -> Result<()> {
    let deploys = dialer.dial().await?;
    let publisher = dialer.dial().await?;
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
/// A wake is a record this host's fold read or [`TICK`] with none. The first
/// pass waits for the replay, so nothing reads an empty fold as a host with no
/// instruction.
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
    loop {
        pass(state, at, switch, publisher, addresses).await?;
        tokio::select! {
            _ = pace.tick() => {}
            result = at.changed() => result?,
        }
    }
}

/// Runs one pass: write the addresses, observe, publish on difference, act.
async fn pass<S: Switch>(
    state: &Shared,
    at: &Position,
    switch: &S,
    publisher: &Log,
    addresses: &TopologyWatch,
) -> Result<()> {
    let now = Published::now()?;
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
    let status = switch.status(closure).await?;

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
        publish_status(state, at, &deploy, Outcome::Switched, &detail, publisher).await?;
        // A dead attempt still loaded turns every later activation's exit
        // code to 4; nothing is running here, so clear what is loaded.
        if status != SwitchStatus::Clear {
            switch.clear().await?;
        }
        return Ok(());
    }

    if let SwitchStatus::Failed(detail) = &status {
        // The unit's result and journal tail, captured before any clear
        // destroys them and published once per (digest, outcome). Retries that
        // fail the same way add journal, not records.
        publish_status(state, at, &deploy, Outcome::Failed, detail, publisher).await?;
        // The wait runs from the failure's own record, so a busy log cannot
        // retry an attempt without delay.
        let due = state.read().expect("this host's state").retry(now);
        if due {
            info!(store_path = %deploy.store_path, "retrying the failed switch");
            switch.start(closure).await?;
        }
        return Ok(());
    }

    // Due and unattempted: a fresh Deploy, a rebooted machine, or an attempt
    // an operator cleared. Launch now, on any wake; only re-tries are
    // paced.
    info!(store_path = %deploy.store_path, "switching");
    switch.start(closure).await?;
    Ok(())
}

/// Publishes the observed outcome exactly when the log does not already say
/// it.
///
/// Identity is (digest, outcome): the detail is diagnostic, not a new record,
/// so a retry failing with a fresh journal republishes nothing.
async fn publish_status(
    state: &Shared,
    at: &Position,
    deploy: &Deploy,
    outcome: Outcome,
    detail: &str,
    publisher: &Log,
) -> Result<()> {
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
    // The wait is what makes the next pass read this record rather than
    // publish it again, and what makes the retry's wait run from it.
    at.reach(
        publisher
            .publish(&event)
            .await
            .context("publishing status")?,
    )
    .await
    .context("waiting for this host's fold to read the status")?;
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

    use belmont_log::fixture;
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
    // systemd surface sits behind four fields.
    #[derive(Default)]
    struct FakeSwitch {
        current: Option<StorePath>,
        status: SwitchStatus,
        started: Mutex<Vec<StorePath>>,
        cleared: Mutex<u32>,
    }

    impl Switch for FakeSwitch {
        fn current(&self) -> Option<StorePath> {
            self.current.clone()
        }

        async fn status(&self, _closure: &StorePath) -> Result<SwitchStatus> {
            Ok(self.status.clone())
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

    // Returns a watch over the topology, with the receivers to read it
    // back.
    fn addresses() -> (
        TopologyWatch,
        tokio::sync::watch::Receiver<Peers>,
        tokio::sync::watch::Receiver<Vec<EndpointId>>,
    ) {
        let (peers_tx, peers_rx) = tokio::sync::watch::channel(Peers::default());
        let (log_tx, log_rx) = tokio::sync::watch::channel(Vec::new());
        (
            TopologyWatch {
                endpoint: endpoint(b'a'),
                peers: peers_tx,
                log: log_tx,
            },
            peers_rx,
            log_rx,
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
    // and the publisher a pass takes. The tests drive the passes one at a time.
    async fn folding(broker: &fixture::Broker) -> (Shared, Position, Log) {
        let state: Shared = Arc::new(RwLock::new(State::new(endpoint(b'a'))));
        let fold = reduce(state.clone());
        let at = fold.position();
        let log = scratch(broker).await;
        tokio::spawn(async move { fold.follow(&log, CONSUMER).await });
        at.replayed().await.expect("the fold's replay");
        (state, at, scratch(broker).await)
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

    #[tokio::test(flavor = "multi_thread")]
    async fn converged_pass_with_its_status_published_publishes_nothing() {
        let broker = fixture::Broker::start();
        let (addresses, _, _) = addresses();
        let switch = FakeSwitch {
            current: Some(toplevel(1)),
            ..FakeSwitch::default()
        };
        let (state, at, publisher) = folding(&broker).await;
        deployed(&state, deploy(b'a', 1), envelope(0));
        observed(
            &state,
            Status {
                detail: "switched".into(),
                ..status(b'a', 1, Outcome::Switched)
            },
            envelope(0),
        );

        pass(&state, &at, &switch, &publisher, &addresses)
            .await
            .unwrap();
        assert_eq!(statuses(&publisher).await, []);
        assert_eq!(*switch.started.lock().unwrap(), Vec::<StorePath>::new());
    }

    // A pass acts on the fold, so a pass that returned before its own Status
    // arrived would publish it again on the next.
    #[tokio::test(flavor = "multi_thread")]
    async fn unpublished_outcome_publishes_exactly_once() {
        let broker = fixture::Broker::start();
        let (addresses, _, _) = addresses();
        let switch = FakeSwitch {
            current: Some(toplevel(1)),
            ..FakeSwitch::default()
        };
        let (state, at, publisher) = folding(&broker).await;
        deployed(&state, deploy(b'a', 1), envelope(0));

        for _ in 0..3 {
            pass(&state, &at, &switch, &publisher, &addresses)
                .await
                .unwrap();
        }
        let seen = statuses(&publisher).await;
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].outcome, Outcome::Switched);
        assert_eq!(seen[0].digest, digest(1));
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
        let (state, at, publisher) = folding(&broker).await;
        let switch = FakeSwitch {
            current: Some(toplevel(2)),
            ..FakeSwitch::default()
        };
        let (addresses, _, _) = addresses();
        pass(&state, &at, &switch, &publisher, &addresses)
            .await
            .unwrap();

        let seen = statuses(&publisher).await;
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1].digest, digest(2));
        assert_eq!(seen[1].outcome, Outcome::Switched);
    }

    // The retry keys on the failure's own record, so the records other hosts
    // publish cannot retry the attempt without delay.
    #[tokio::test(flavor = "multi_thread")]
    async fn failure_is_published_and_retried_once_its_record_is_older_than_the_wait() {
        let broker = fixture::Broker::start();
        let (addresses, _, _) = addresses();
        let switch = FakeSwitch {
            current: Some(toplevel(1)),
            status: SwitchStatus::Failed(
                "belmont-switch-2.service: result=exit-code status=1".into(),
            ),
            ..FakeSwitch::default()
        };
        let (state, at, publisher) = folding(&broker).await;
        deployed(&state, deploy(b'a', 2), envelope(1));

        // The failure is published, and the record it just wrote paces the
        // retry out.
        for _ in 0..2 {
            pass(&state, &at, &switch, &publisher, &addresses)
                .await
                .unwrap();
        }
        let seen = statuses(&publisher).await;
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].outcome, Outcome::Failed);
        assert!(
            seen[0].detail.contains("result=exit-code"),
            "{}",
            seen[0].detail
        );
        assert_eq!(*switch.started.lock().unwrap(), Vec::<StorePath>::new());

        // The same failure, its record now older than the wait: the switch is
        // attempted again and nothing is republished.
        observed(
            &state,
            Status {
                detail: "belmont-switch-2.service: result=exit-code status=1".into(),
                ..status(b'a', 2, Outcome::Failed)
            },
            Record {
                offset: u64::MAX,
                published: Published::micros(0),
                payload: (),
            },
        );
        pass(&state, &at, &switch, &publisher, &addresses)
            .await
            .unwrap();
        assert_eq!(statuses(&publisher).await.len(), 1);
        assert_eq!(*switch.started.lock().unwrap(), [toplevel(2)]);
    }

    // Acting is prompt and only retries are paced, so a fresh instruction
    // launches on any wake.
    #[tokio::test(flavor = "multi_thread")]
    async fn due_closure_launches_and_publishes_nothing_yet() {
        let broker = fixture::Broker::start();
        let (addresses, _, _) = addresses();
        let switch = FakeSwitch {
            current: Some(toplevel(1)),
            ..FakeSwitch::default()
        };
        let (state, at, publisher) = folding(&broker).await;
        deployed(&state, deploy(b'a', 2), envelope(1));

        pass(&state, &at, &switch, &publisher, &addresses)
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
        let (addresses, _, _) = addresses();
        let switch = FakeSwitch {
            current: Some(toplevel(1)),
            status: SwitchStatus::Running,
            ..FakeSwitch::default()
        };
        let (state, at, publisher) = folding(&broker).await;
        deployed(&state, deploy(b'a', 2), envelope(1));

        pass(&state, &at, &switch, &publisher, &addresses)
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
        let (addresses, _, _) = addresses();
        let (state, at, publisher) = folding(&broker).await;
        deployed(&state, deploy(b'a', 2), envelope(1));

        let activating = FakeSwitch {
            current: Some(toplevel(2)),
            status: SwitchStatus::Running,
            ..FakeSwitch::default()
        };
        pass(&state, &at, &activating, &publisher, &addresses)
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
        pass(&state, &at, &partial, &publisher, &addresses)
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
        let (addresses, _, _) = addresses();
        let switch = FakeSwitch {
            current: Some(toplevel(2)),
            status: SwitchStatus::Dead,
            ..FakeSwitch::default()
        };
        let (state, at, publisher) = folding(&broker).await;
        deployed(&state, deploy(b'a', 2), envelope(1));
        observed(&state, status(b'a', 2, Outcome::Switched), envelope(0));

        pass(&state, &at, &switch, &publisher, &addresses)
            .await
            .unwrap();
        assert_eq!(statuses(&publisher).await, []);
        assert_eq!(*switch.cleared.lock().unwrap(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn addresses_are_set_from_the_first_deploy() {
        let broker = fixture::Broker::start();
        let (addresses, peers_rx, log_rx) = addresses();
        let switch = FakeSwitch::default();
        let (state, at, publisher) = folding(&broker).await;

        pass(&state, &at, &switch, &publisher, &addresses)
            .await
            .unwrap();
        assert!(!peers_rx.borrow().hosting());
        assert!(log_rx.borrow().is_empty());

        deployed(
            &state,
            Deploy {
                topology: Some(Topology {
                    log: vec![endpoint(1)],
                    object: vec![endpoint(b'a'), endpoint(2)],
                }),
                ..deploy(b'a', 1)
            },
            envelope(0),
        );
        pass(&state, &at, &switch, &publisher, &addresses)
            .await
            .unwrap();
        assert!(peers_rx.borrow().hosting());
        assert_eq!(peers_rx.borrow().others(), [endpoint(2)]);
        assert_eq!(*log_rx.borrow(), [endpoint(1)]);

        // A newer instruction that says nothing about topology supersedes
        // the switch without demoting the addresses.
        deployed(&state, deploy(b'a', 2), envelope(5));
        pass(&state, &at, &switch, &publisher, &addresses)
            .await
            .unwrap();
        assert!(peers_rx.borrow().hosting());
        assert_eq!(*log_rx.borrow(), [endpoint(1)]);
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
