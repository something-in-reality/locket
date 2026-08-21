//! The converge loop: fold the event topic to this host's newest Deploy and
//! its own newest Status, and each pass derive the observed outcome from the
//! generation on the disk and publish it exactly when the log does not already
//! say it. The Status is derived on every pass: no in-process memory survives
//! one, so a daemon killed by its own switch replays and publishes what its
//! predecessor never could.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use belmont_log::{Fold, Latest, Log, Record, Trigger};
use identity::EndpointId;
use lock::Hash;
use object::Peers;
use protocol::{Event, event, status::Outcome};
use tracing::{info, trace, warn};

use crate::log::LogDialer;
use crate::retry::Backoff;
use crate::switch::Switch;

/// The pace: how often a pass runs with nothing new.
///
/// It carries the retry of a failed switch and the re-derivation of anything a
/// crash left undone. A failed switch is retried on the paced wakes alone, so
/// the batches other hosts' records drive cannot retry an attempt without
/// delay.
const TICK: Duration = Duration::from_mins(5);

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
    /// The two lists are read independently: one that does not parse is warned
    /// and skipped, the other is written anyway, and the pass's remaining work
    /// is blocked by neither.
    fn note(&self, state: &State) {
        let topology = state.topology.get();
        match topology.map(|t| Peers::new(t, self.endpoint)).transpose() {
            Ok(peers) => {
                self.peers.send(peers.unwrap_or_default()).ok();
            }
            Err(e) => warn!(
                error = format!("{e:#}"),
                "the Deploy's object list is malformed"
            ),
        }
        match topology.map(protocol::Topology::log_endpoints).transpose() {
            Ok(log) => {
                self.log.send(log.unwrap_or_default()).ok();
            }
            Err(e) => warn!(
                error = format!("{e:#}"),
                "the Deploy's log list is malformed"
            ),
        }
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
    topology: Latest<protocol::Topology>,
}

/// One Deploy naming this host, as the fold holds it: the generation to
/// converge on and the digest a Status reports it under.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Deploy {
    /// The build input's digest, parsed. A Deploy naming anything else names
    /// no build this host can report on.
    digest: Hash,
    /// The closure to converge on.
    store_path: String,
}

/// One Status this host published, as the fold holds it: the Deploy it
/// reports on and what this host came to on it.
#[derive(Debug, PartialEq, Eq)]
struct Status {
    /// The Deploy digest it reports on.
    digest: Hash,
    /// What this host came to.
    outcome: Outcome,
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

    /// Returns whether a record's `endpoint` field names this host.
    fn names_me(&self, endpoint: &[u8]) -> bool {
        endpoint == self.endpoint.as_bytes()
    }

    /// Folds one event in.
    ///
    /// The log's delivery and this daemon's own publish both arrive here: a
    /// publish answers with the position the broker assigned it, so folding
    /// what was just published is folding the record.
    fn fold(&mut self, record: Record<Event>) {
        let (envelope, event) = record.into_parts();
        match event.kind {
            Some(event::Kind::Deploy(deploy)) => self.deploy(deploy, envelope),
            Some(event::Kind::Status(status)) => self.status(&status, envelope),
            Some(event::Kind::Head(_) | event::Kind::Build(_) | event::Kind::Refusal(_)) => {}
            None => trace!(offset = envelope.offset, "an event this belmont predates"),
        }
    }

    /// Folds one `Deploy` in, and the topology it carries.
    ///
    /// The two are read independently: a Deploy whose digest does not parse
    /// still carries the addresses this host dials.
    fn deploy(&mut self, deploy: protocol::Deploy, envelope: Record<()>) {
        if !self.names_me(&deploy.endpoint) {
            return;
        }
        if let Some(topology) = deploy.topology {
            self.topology
                .observe(Record::from_parts(envelope, topology));
        }
        match Hash::try_from(deploy.digest.as_slice()) {
            Ok(digest) => self.deploy.observe(Record::from_parts(
                envelope,
                Deploy {
                    digest,
                    store_path: deploy.store_path,
                },
            )),
            Err(e) => warn!(
                offset = envelope.offset,
                error = format!("{e:#}"),
                "a deploy names no digest"
            ),
        }
    }

    /// Folds one `Status` in, its digest and outcome parsed.
    ///
    /// A Status naming a digest this daemon cannot read, or an outcome it does
    /// not know, reports nothing it can decide against, so it is warned about
    /// and dropped.
    fn status(&mut self, status: &protocol::Status, envelope: Record<()>) {
        if !self.names_me(&status.endpoint) {
            return;
        }
        let digest = match Hash::try_from(status.digest.as_slice()) {
            Ok(digest) => digest,
            Err(e) => {
                warn!(
                    offset = envelope.offset,
                    error = format!("{e:#}"),
                    "a status names no digest"
                );
                return;
            }
        };
        let Ok(outcome) = Outcome::try_from(status.outcome) else {
            warn!(
                offset = envelope.offset,
                outcome = status.outcome,
                "a status names no outcome"
            );
            return;
        };
        self.status
            .observe(Record::from_parts(envelope, Status { digest, outcome }));
    }

    /// Returns whether the log already says `outcome` for the Deploy
    /// `digest` names from this host.
    fn already_published(&self, digest: &Hash, outcome: Outcome) -> bool {
        self.status
            .get()
            .is_some_and(|said| said.digest == *digest && said.outcome == outcome)
    }
}

/// Returns the daemon's one read of the log: this host's own Deploys and its
/// own Statuses.
fn reduce(endpoint: EndpointId) -> Fold<State> {
    Fold::new(State::new(endpoint)).on::<Event>(State::fold)
}

/// Converges forever: dial, replay, follow with the pace, a pass per
/// trigger.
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
                error = format!("{e:#}"),
                "the converge round died; re-deriving"
            );
        }
        tokio::time::sleep(backoff.after(started.elapsed())).await;
    }
}

/// Runs one round: two connections of this loop's own, and the paced follow.
///
/// The fold's tail must never queue behind a publish.
async fn round<S: Switch>(dialer: &LogDialer, switch: &S, addresses: &TopologyWatch) -> Result<()> {
    let deploys = dialer.dial().await?;
    let publisher = dialer.dial().await?;
    info!(endpoint = %addresses.endpoint, "folding the event topic");
    reduce(addresses.endpoint)
        .follow(
            &deploys,
            CONSUMER,
            Some(TICK),
            async |state: &mut State, trigger| {
                pass(state, trigger, switch, &publisher, addresses).await
            },
        )
        .await
}

/// Runs one pass: write the addresses, observe, publish on difference, act.
///
/// Passes run at boot (the replay's head), on every batch of records, and on
/// [`TICK`].
async fn pass<S: Switch>(
    state: &mut State,
    trigger: Trigger,
    switch: &S,
    publisher: &Log,
    addresses: &TopologyWatch,
) -> Result<()> {
    // The topology is carried in each Deploy and written through before any
    // switch work, so the addresses are current even while a deploy is
    // mid-flight.
    addresses.note(state);

    // No Deploy yet: genesis's business is the disk, and this pass has nothing
    // to derive an outcome from.
    let Some(deploy) = state.deploy.get() else {
        return Ok(());
    };
    let deploy = deploy.clone();
    let closure = Path::new(&deploy.store_path);
    let status = switch.status(closure).await?;

    if status.running {
        // Mid-mutation, and the running unit outranks the disk:
        // switch-to-configuration sets /run/current-system inside activate,
        // ahead of the units it starts and restarts, so the generation
        // already reads as the deployed closure while the switch is still
        // working. Judgment waits for the pass that sees the unit gone.
        // Nothing is observed yet, and nothing unobservable is published, so
        // the outcome set stays {Switched, Failed}.
        return Ok(());
    }

    if switch.current().as_deref() == Some(closure) {
        // Converged, however that came to be: this process's own launch, a
        // predecessor the switch killed, a crash between activate and
        // publish. The derivation cannot tell them apart, which is the point.
        // A unit that failed after the generation flipped is a partial
        // activation: switched, with the failure as diagnostic detail.
        let detail = match &status.failed {
            Some(failure) => format!("switched; the activation reported a failure: {failure}"),
            None => "switched".into(),
        };
        publish_status(state, &deploy, Outcome::Switched, &detail, publisher).await?;
        // A dead attempt still loaded turns every later activation's exit
        // code to 4; nothing is running here, so clear the failed instances.
        if status.loaded {
            switch.clear().await?;
        }
        return Ok(());
    }

    if let Some(detail) = &status.failed {
        // The unit's result and journal tail, captured before any clear
        // destroys them and published once per (digest, outcome). Retries that
        // fail the same way add journal, not records.
        publish_status(state, &deploy, Outcome::Failed, detail, publisher).await?;
        if matches!(trigger, Trigger::ReplayComplete | Trigger::Tick) {
            info!(store_path = %deploy.store_path, "retrying the failed switch");
            switch.start(closure).await?;
        }
        return Ok(());
    }

    // Due and unattempted: a fresh Deploy, a rebooted machine, or an attempt
    // an operator cleared. Launch now, on any trigger; only re-tries are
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
    state: &mut State,
    deploy: &Deploy,
    outcome: Outcome,
    detail: &str,
    publisher: &Log,
) -> Result<()> {
    if state.already_published(&deploy.digest, outcome) {
        return Ok(());
    }
    let event = Event::from(protocol::Status::new(
        &state.endpoint,
        deploy.digest.as_bytes().to_vec(),
        outcome,
        detail,
    ));
    let at = publisher
        .publish(&event)
        .await
        .context("publishing status")?;
    match outcome {
        Outcome::Switched => info!(store_path = %deploy.store_path, "converged"),
        Outcome::Failed => {
            warn!(store_path = %deploy.store_path, detail = %detail, "converge failed");
        }
    }
    state.fold(Record::from_parts(at, event));
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use belmont_log::fixture;
    use protocol::Topology;

    use super::*;
    use crate::switch::SwitchStatus;

    // Returns the endpoint id derived from the one-byte key `n`.
    fn endpoint(n: u8) -> EndpointId {
        identity::SecretKey::from_bytes(&[n; 32]).public()
    }

    // Returns a Deploy instructing `host` to converge on generation `n`.
    fn deploy(host: u8, n: u8) -> protocol::Deploy {
        protocol::Deploy {
            endpoint: endpoint(host).as_bytes().to_vec(),
            rev: format!("rev-{n}"),
            digest: vec![n; 32],
            store_path: format!("/nix/store/{n}-toplevel"),
            apps: vec![],
            secrets: vec![],
            topology: None,
        }
    }

    // Returns `host`'s Status for generation `n`.
    fn status(host: u8, n: u8, outcome: Outcome) -> protocol::Status {
        protocol::Status::new(&endpoint(host), vec![n; 32], outcome, "")
    }

    // Returns what a published Status says, as a reader reads it.
    fn outcome(status: &protocol::Status) -> Outcome {
        Outcome::try_from(status.outcome).expect("a status outcome")
    }

    // Scripted observations, recording what the pass asked of it. The whole
    // systemd surface sits behind four fields.
    #[derive(Default)]
    struct FakeSwitch {
        current: Option<PathBuf>,
        status: SwitchStatus,
        started: Mutex<Vec<PathBuf>>,
        cleared: Mutex<u32>,
    }

    impl Switch for FakeSwitch {
        fn current(&self) -> Option<PathBuf> {
            self.current.clone()
        }

        async fn status(&self, _closure: &Path) -> Result<SwitchStatus> {
            Ok(self.status.clone())
        }

        async fn clear(&self) -> Result<()> {
            *self.cleared.lock().unwrap() += 1;
            Ok(())
        }

        async fn start(&self, closure: &Path) -> Result<()> {
            self.started.lock().unwrap().push(closure.to_owned());
            Ok(())
        }
    }

    // Returns a handle on `broker`.
    async fn scratch(broker: &fixture::Broker) -> Log {
        Log::open(broker.at()).await.unwrap()
    }

    // Returns every Status the log holds, in order. This is what a pass is
    // asserted to have published.
    async fn statuses(log: &Log) -> Vec<protocol::Status> {
        log.replay::<Event>()
            .await
            .unwrap()
            .into_iter()
            .filter_map(|record| match record.payload.kind {
                Some(event::Kind::Status(status)) => Some(status),
                Some(
                    event::Kind::Head(_)
                    | event::Kind::Build(_)
                    | event::Kind::Deploy(_)
                    | event::Kind::Refusal(_),
                )
                | None => None,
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
                endpoint: endpoint(9),
                peers: peers_tx,
                log: log_tx,
            },
            peers_rx,
            log_rx,
        )
    }

    // Returns the envelope of a record at `offset`.
    fn at(offset: u64) -> Record<()> {
        Record {
            offset,
            published: belmont_log::Published::micros(100 + offset),
            payload: (),
        }
    }

    // Returns the digest of generation `n`, as a Deploy names it.
    fn digest(n: u8) -> Hash {
        Hash::try_from([n; 32].as_slice()).expect("a digest")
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
            ordered.deploy(d.clone(), at(*offset));
        }
        for (s, offset) in &published {
            ordered.status(s, at(*offset));
        }

        let mut shuffled = State::new(endpoint(b'a'));
        for (d, offset) in deploys.iter().rev().chain(&deploys) {
            shuffled.deploy(d.clone(), at(*offset));
        }
        for (s, offset) in published.iter().rev().chain(&published) {
            shuffled.status(s, at(*offset));
        }

        assert_eq!(ordered, shuffled);
        assert_eq!(
            ordered.deploy.get().unwrap().store_path,
            "/nix/store/3-toplevel"
        );
        assert_eq!(ordered.status.get().unwrap().outcome, Outcome::Failed);
    }

    // An outcome this daemon does not know reports nothing it can decide
    // against: it is dropped at the fold, and the report before it stands.
    #[test]
    fn status_naming_no_outcome_folds_to_nothing() {
        let mut state = State::new(endpoint(b'a'));
        state.status(&status(b'a', 1, Outcome::Switched), at(0));
        state.status(
            &protocol::Status {
                outcome: 7,
                ..status(b'a', 1, Outcome::Failed)
            },
            at(1),
        );
        assert!(state.already_published(&digest(1), Outcome::Switched));
    }

    #[test]
    fn records_naming_another_host_fold_to_nothing() {
        let mut state = State::new(endpoint(b'a'));
        state.deploy(deploy(b'b', 1), at(7));
        state.status(&status(b'b', 1, Outcome::Switched), at(7));
        assert_eq!(state.deploy.get(), None);
        assert_eq!(state.status.get(), None);
    }

    #[tokio::test]
    async fn converged_pass_with_its_status_published_publishes_nothing() {
        let broker = fixture::Broker::start();
        let publisher = scratch(&broker).await;
        let (addresses, _, _) = addresses();
        let switch = FakeSwitch {
            current: Some("/nix/store/1-toplevel".into()),
            ..FakeSwitch::default()
        };
        let mut state = State::new(endpoint(b'a'));
        state.deploy(deploy(b'a', 1), at(0));
        state.status(
            &protocol::Status::new(&endpoint(b'a'), vec![1; 32], Outcome::Switched, "switched"),
            at(0),
        );

        pass(
            &mut state,
            Trigger::ReplayComplete,
            &switch,
            &publisher,
            &addresses,
        )
        .await
        .unwrap();
        assert_eq!(statuses(&publisher).await, []);
        assert_eq!(*switch.started.lock().unwrap(), Vec::<PathBuf>::new());
    }

    #[tokio::test]
    async fn unpublished_outcome_publishes_exactly_once() {
        let broker = fixture::Broker::start();
        let publisher = scratch(&broker).await;
        let (addresses, _, _) = addresses();
        let switch = FakeSwitch {
            current: Some("/nix/store/1-toplevel".into()),
            ..FakeSwitch::default()
        };
        let mut state = State::new(endpoint(b'a'));
        state.deploy(deploy(b'a', 1), at(0));

        for _ in 0..2 {
            pass(&mut state, Trigger::Batch, &switch, &publisher, &addresses)
                .await
                .unwrap();
        }
        let published = statuses(&publisher).await;
        assert_eq!(published.len(), 1);
        assert_eq!(outcome(&published[0]), Outcome::Switched);
        assert_eq!(published[0].digest, vec![1; 32]);
    }

    // The predecessor switched and died before publishing. The restarted daemon
    // replays the log as it stands, observes current == deployed, and publishes
    // the Switched its predecessor never could.
    #[tokio::test]
    async fn crashed_predecessor_s_switch_is_derived_not_lost() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        log.publish(&Event::from(deploy(b'a', 1))).await.unwrap();
        log.publish(&Event::from(protocol::Status::new(
            &endpoint(b'a'),
            vec![1; 32],
            Outcome::Switched,
            "switched",
        )))
        .await
        .unwrap();
        log.publish(&Event::from(deploy(b'a', 2))).await.unwrap();

        // The restarted daemon: a fresh replay, the disk already switched.
        let mut state = reduce(endpoint(b'a')).replay(&log).await.unwrap();
        let switch = FakeSwitch {
            current: Some("/nix/store/2-toplevel".into()),
            ..FakeSwitch::default()
        };
        let (addresses, _, _) = addresses();
        let publisher = scratch(&broker).await;
        pass(
            &mut state,
            Trigger::ReplayComplete,
            &switch,
            &publisher,
            &addresses,
        )
        .await
        .unwrap();

        let published = statuses(&publisher).await;
        assert_eq!(published.len(), 2);
        assert_eq!(published[1].digest, vec![2; 32]);
        assert_eq!(outcome(&published[1]), Outcome::Switched);
    }

    // The retry keys on the paced ticks alone, so the batches other hosts drive
    // cannot retry the attempt without delay.
    #[tokio::test]
    async fn failure_is_published_with_its_detail_and_retried_on_the_tick() {
        let broker = fixture::Broker::start();
        let publisher = scratch(&broker).await;
        let (addresses, _, _) = addresses();
        let switch = FakeSwitch {
            current: Some("/nix/store/1-toplevel".into()),
            status: SwitchStatus {
                failed: Some("belmont-switch-2.service: result=exit-code status=1".into()),
                loaded: true,
                running: false,
            },
            ..FakeSwitch::default()
        };
        let mut state = State::new(endpoint(b'a'));
        state.deploy(deploy(b'a', 2), at(1));

        // Batches publish the observation and pace the retry out.
        for _ in 0..2 {
            pass(&mut state, Trigger::Batch, &switch, &publisher, &addresses)
                .await
                .unwrap();
        }
        let published = statuses(&publisher).await;
        assert_eq!(published.len(), 1);
        assert_eq!(outcome(&published[0]), Outcome::Failed);
        assert!(
            published[0].detail.contains("result=exit-code"),
            "{}",
            published[0].detail
        );
        assert_eq!(*switch.started.lock().unwrap(), Vec::<PathBuf>::new());

        // The tick retries; the Status is already published, so once it stays.
        pass(&mut state, Trigger::Tick, &switch, &publisher, &addresses)
            .await
            .unwrap();
        assert_eq!(statuses(&publisher).await.len(), 1);
        assert_eq!(
            *switch.started.lock().unwrap(),
            [PathBuf::from("/nix/store/2-toplevel")]
        );
    }

    // Acting is prompt and only retries are paced, so a fresh instruction
    // launches on any trigger.
    #[tokio::test]
    async fn due_closure_launches_and_publishes_nothing_yet() {
        let broker = fixture::Broker::start();
        let publisher = scratch(&broker).await;
        let (addresses, _, _) = addresses();
        let switch = FakeSwitch {
            current: Some("/nix/store/1-toplevel".into()),
            ..FakeSwitch::default()
        };
        let mut state = State::new(endpoint(b'a'));
        state.deploy(deploy(b'a', 2), at(1));

        pass(&mut state, Trigger::Batch, &switch, &publisher, &addresses)
            .await
            .unwrap();
        assert_eq!(statuses(&publisher).await, []);
        assert_eq!(
            *switch.started.lock().unwrap(),
            [PathBuf::from("/nix/store/2-toplevel")]
        );
    }

    // Mid-mutation is not an outcome. A running unit publishes nothing and
    // launches nothing, and the outcome set stays {Switched, Failed}.
    #[tokio::test]
    async fn running_switch_defers_the_pass() {
        let broker = fixture::Broker::start();
        let publisher = scratch(&broker).await;
        let (addresses, _, _) = addresses();
        let switch = FakeSwitch {
            current: Some("/nix/store/1-toplevel".into()),
            status: SwitchStatus {
                running: true,
                loaded: true,
                failed: None,
            },
            ..FakeSwitch::default()
        };
        let mut state = State::new(endpoint(b'a'));
        state.deploy(deploy(b'a', 2), at(1));

        pass(&mut state, Trigger::Tick, &switch, &publisher, &addresses)
            .await
            .unwrap();
        assert_eq!(statuses(&publisher).await, []);
        assert_eq!(*switch.started.lock().unwrap(), Vec::<PathBuf>::new());
    }

    // The generation flips inside the activation, ahead of the units it starts,
    // so a running switch is observed beside a disk that already reads as
    // converged. The running unit wins. The Status the log ends up with is
    // derived after the unit is gone, here a partial activation whose failure
    // is carried as the Switched's detail.
    #[tokio::test]
    async fn switch_running_past_the_generation_flip_defers_the_status() {
        let broker = fixture::Broker::start();
        let publisher = scratch(&broker).await;
        let (addresses, _, _) = addresses();
        let mut state = State::new(endpoint(b'a'));
        state.deploy(deploy(b'a', 2), at(1));

        let activating = FakeSwitch {
            current: Some("/nix/store/2-toplevel".into()),
            status: SwitchStatus {
                running: true,
                loaded: true,
                failed: None,
            },
            ..FakeSwitch::default()
        };
        pass(
            &mut state,
            Trigger::Tick,
            &activating,
            &publisher,
            &addresses,
        )
        .await
        .unwrap();
        assert_eq!(statuses(&publisher).await, []);
        assert_eq!(*activating.cleared.lock().unwrap(), 0);

        // The unit exits 4: a unit failed to start after the generation
        // flipped. The pass that sees the dead unit derives the failure.
        let partial = FakeSwitch {
            current: Some("/nix/store/2-toplevel".into()),
            status: SwitchStatus {
                running: false,
                loaded: true,
                failed: Some("belmont-switch-2.service: result=exit-code status=4".into()),
            },
            ..FakeSwitch::default()
        };
        pass(&mut state, Trigger::Tick, &partial, &publisher, &addresses)
            .await
            .unwrap();
        let published = statuses(&publisher).await;
        assert_eq!(published.len(), 1);
        assert_eq!(outcome(&published[0]), Outcome::Switched);
        assert!(
            published[0].detail.contains("status=4"),
            "{}",
            published[0].detail
        );
    }

    // A dead attempt left in memory turns every later activation's exit code to
    // 4, so a converged pass clears it.
    #[tokio::test]
    async fn converged_pass_clears_the_failed_instances() {
        let broker = fixture::Broker::start();
        let publisher = scratch(&broker).await;
        let (addresses, _, _) = addresses();
        let switch = FakeSwitch {
            current: Some("/nix/store/2-toplevel".into()),
            status: SwitchStatus {
                loaded: true,
                running: false,
                failed: None,
            },
            ..FakeSwitch::default()
        };
        let mut state = State::new(endpoint(b'a'));
        state.deploy(deploy(b'a', 2), at(1));
        state.status(&status(b'a', 2, Outcome::Switched), at(0));

        pass(&mut state, Trigger::Tick, &switch, &publisher, &addresses)
            .await
            .unwrap();
        assert_eq!(statuses(&publisher).await, []);
        assert_eq!(*switch.cleared.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn malformed_object_list_leaves_the_log_addresses_written() {
        let broker = fixture::Broker::start();
        let publisher = scratch(&broker).await;
        let (addresses, peers_rx, log_rx) = addresses();
        let switch = FakeSwitch::default();
        let mut state = State::new(endpoint(b'a'));
        state.deploy(
            protocol::Deploy {
                topology: Some(Topology {
                    log: vec![endpoint(1).as_bytes().to_vec()],
                    object: vec![vec![7; 31]],
                }),
                ..deploy(b'a', 1)
            },
            at(0),
        );

        pass(&mut state, Trigger::Batch, &switch, &publisher, &addresses)
            .await
            .unwrap();
        assert_eq!(*log_rx.borrow(), [endpoint(1)]);
        assert!(!peers_rx.borrow().hosting());
        assert!(peers_rx.borrow().others().is_empty());
    }

    #[tokio::test]
    async fn addresses_are_set_from_the_first_deploy() {
        let broker = fixture::Broker::start();
        let publisher = scratch(&broker).await;
        let (addresses, peers_rx, log_rx) = addresses();
        let switch = FakeSwitch::default();
        let mut state = State::new(endpoint(b'a'));

        pass(
            &mut state,
            Trigger::ReplayComplete,
            &switch,
            &publisher,
            &addresses,
        )
        .await
        .unwrap();
        assert!(!peers_rx.borrow().hosting());
        assert!(log_rx.borrow().is_empty());

        state.deploy(
            protocol::Deploy {
                topology: Some(Topology::new(&[endpoint(1)], &[endpoint(9), endpoint(2)])),
                ..deploy(b'a', 1)
            },
            at(0),
        );
        pass(&mut state, Trigger::Batch, &switch, &publisher, &addresses)
            .await
            .unwrap();
        assert!(peers_rx.borrow().hosting());
        assert_eq!(
            peers_rx
                .borrow()
                .others()
                .iter()
                .map(|a| a.id)
                .collect::<Vec<_>>(),
            [endpoint(2)]
        );
        assert_eq!(*log_rx.borrow(), [endpoint(1)]);

        // A newer instruction that says nothing about topology supersedes
        // the switch without demoting the addresses.
        state.deploy(deploy(b'a', 2), at(5));
        pass(&mut state, Trigger::Batch, &switch, &publisher, &addresses)
            .await
            .unwrap();
        assert!(peers_rx.borrow().hosting());
        assert_eq!(*log_rx.borrow(), [endpoint(1)]);
        assert_eq!(
            state.deploy.get().unwrap().store_path,
            "/nix/store/2-toplevel"
        );
    }
}
