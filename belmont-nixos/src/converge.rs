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
use belmont_log::{Fold, Latest, Log, Position, Record};
use identity::EndpointId;
use protocol::{Deploy, Event, Hash, Status, Topology, status::Outcome};
use tracing::{info, warn};

use crate::log::LogDialer;
use crate::switch::{Switch, SwitchStatus};

/// The pace: how often a pass runs with nothing landing.
///
/// It carries the retry of a failed switch and the re-derivation of anything a
/// crash left undone. A record this host's fold reads wakes a pass of its own,
/// so an instruction is acted on as it lands and the pace is what a quiet log
/// leaves.
const TICK: Duration = Duration::from_mins(5);

/// The wait before a failed switch is attempted again, measured from the
/// moment this host's fold first read the failure record.
///
/// The pace's own value: a failed switch is attempted again no sooner than a
/// paced wake reaches it, rather than on whichever wake ran the pass.
const RETRY: Duration = TICK;

/// The state the fold writes and the passes beside it read.
type Shared = Arc<RwLock<State>>;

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

    /// Returns whether a failed switch is due another attempt.
    ///
    /// Measured on this host's own monotonic clock from the moment its fold
    /// first read the newest Status, which in the branch that reads it is the
    /// failure itself.
    fn retry(&self) -> bool {
        self.status.elapsed().is_none_or(|since| since >= RETRY)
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
    dialer: Arc<LogDialer>,
    switch: S,
    addresses: TopologyWatch,
) -> Infallible {
    belmont_log::rounds(&*dialer, "converge", |deploys| {
        round(&dialer, &switch, &addresses, deploys)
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
    dialer: &LogDialer,
    switch: &S,
    addresses: &TopologyWatch,
    deploys: Log,
) -> Result<()> {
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
        pass(state, switch, publisher, addresses).await?;
        tokio::select! {
            _ = pace.tick() => {}
            result = at.changed() => result?,
        }
    }
}

/// Runs one pass: write the addresses, observe, publish on difference, act.
async fn pass<S: Switch>(
    state: &Shared,
    switch: &S,
    publisher: &Log,
    addresses: &TopologyWatch,
) -> Result<()> {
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
        publish_status(state, &deploy, Outcome::Switched, &detail, publisher).await?;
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
        publish_status(state, &deploy, Outcome::Failed, detail, publisher).await?;
        // The wait runs from the failure's own record, so a retry is due once
        // this host's fold holds that record and it has aged out: a pass that
        // published the failure and has not read it back has nothing to pace
        // from, and the fold's read is the wake that brings it here again.
        let due = {
            let state = state.read().expect("this host's state");
            state.already_published(&deploy.digest, Outcome::Failed) && state.retry()
        };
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
    // The guard above is the fold's, so a status published and not yet read
    // back is published again and the two records fold to the one state they
    // carry.
    publisher
        .publish(&event)
        .await
        .context("publishing status")?;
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

        pass(&state, &switch, &publisher, &addresses).await.unwrap();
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
            pass(&state, &switch, &publisher, &addresses).await.unwrap();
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
            pass(&state, &switch, &publisher, &addresses).await.unwrap();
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
        pass(&state, &switch, &publisher, &addresses).await.unwrap();

        let seen = statuses(&publisher).await;
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1].digest, digest(2));
        assert_eq!(seen[1].outcome, Outcome::Switched);
    }

    // The wait runs on this host's own monotonic clock from the moment its
    // fold read the failure, so a reading of any wall clock — a suspended VM,
    // an NTP step, a dead RTC — moves neither direction of it.
    #[tokio::test(start_paused = true)]
    async fn a_failed_switch_waits_out_the_status_it_read() {
        let mut state = State::new(endpoint(b'a'));

        // No status at all: nothing has been attempted, so nothing is paced.
        assert!(state.retry());

        state.status(status(b'a', 2, Outcome::Failed), envelope(1));
        assert!(!state.retry());

        tokio::time::advance(RETRY / 2).await;
        assert!(!state.retry());
        tokio::time::advance(RETRY / 2).await;
        assert!(state.retry());
    }

    // The retry keys on the failure's own record: until this host's fold holds
    // that record there is nothing to pace from, and once it does the wait
    // runs from it. Passes that publish the failure again before the fold
    // reads it carry the one failure, so they fold to one state and none of
    // them starts a switch.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_failure_is_not_retried_before_its_own_record_paces_the_wait() {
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

        // The failure is published, and nothing is retried on a record this
        // host has not read back.
        for _ in 0..2 {
            pass(&state, &switch, &publisher, &addresses).await.unwrap();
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

        // The one state those records fold to paces the wait, and the pass
        // that reads it publishes nothing more.
        folded(&state, &mut at, |state| {
            state.already_published(&digest(2), Outcome::Failed)
        })
        .await;
        let recorded = statuses(&publisher).await.len();
        pass(&state, &switch, &publisher, &addresses).await.unwrap();
        assert_eq!(statuses(&publisher).await.len(), recorded);
        assert_eq!(*switch.started.lock().unwrap(), Vec::<StorePath>::new());

        // A redelivery of the same failure is the record already held, so it
        // neither republishes nor restarts the wait.
        observed(
            &state,
            Status {
                detail: "belmont-switch-2.service: result=exit-code status=1".into(),
                ..status(b'a', 2, Outcome::Failed)
            },
            envelope(1),
        );
        pass(&state, &switch, &publisher, &addresses).await.unwrap();
        assert_eq!(statuses(&publisher).await.len(), recorded);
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

        pass(&state, &switch, &publisher, &addresses).await.unwrap();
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

        pass(&state, &switch, &publisher, &addresses).await.unwrap();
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
        pass(&state, &activating, &publisher, &addresses)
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
        pass(&state, &partial, &publisher, &addresses)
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

        pass(&state, &switch, &publisher, &addresses).await.unwrap();
        assert_eq!(statuses(&publisher).await, []);
        assert_eq!(*switch.cleared.lock().unwrap(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn addresses_are_set_from_the_first_deploy() {
        let broker = fixture::Broker::start();
        let (addresses, watching) = addresses();
        let switch = FakeSwitch::default();
        let (state, _at, publisher) = folding(&broker).await;

        pass(&state, &switch, &publisher, &addresses).await.unwrap();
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
        pass(&state, &switch, &publisher, &addresses).await.unwrap();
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
        pass(&state, &switch, &publisher, &addresses).await.unwrap();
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
