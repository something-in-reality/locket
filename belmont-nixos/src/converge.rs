//! The converge duty — STATUS is a derivation, never a record. The fold
//! reduces the log to three observables: *deployed*, the newest DEPLOY fact
//! naming this host; *published*, the newest STATUS the log holds from it;
//! and, at each pass, *current* — the generation on the disk, read once the
//! switch unit is gone, because an activation flips the generation ahead of
//! the units it starts. A pass computes the observed outcome from (current,
//! deployed) and publishes exactly when it differs from published. No
//! in-process memory survives a pass: the daemon killed by its own switch —
//! the normal case — restarts, replays, observes current == deployed and
//! publishes the Switched its predecessor never could; a crash between
//! activate and publish heals the same way, because the fact was never a
//! side effect, only not-yet-derived.
//!
//! Passes run at boot (the replay's head), on every fact batch, and on the
//! pace [`TICK`] — the slow retry. A failed switch is retried on the paced
//! wakes alone, so the batches other hosts' facts drive can never hot-loop
//! an attempt; the pace is the backoff.
//!
//! The topology rides each fact: every pass writes the newest deploy's word
//! into [`Book`] — the peers the cache and replication read, the log
//! endpoints every dial reads — so a member added mid-life heals on its
//! first fact, and birth values serve only the factless host.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use belmont_log::{Fold, Log, Wake};
use mesh::EndpointId;
use object::Peers;
use protocol::{DEPLOY, Deploy, Outcome, STATUS, Status};
use tracing::{info, warn};

use crate::log::Reach;
use crate::retry::Backoff;
use crate::switch::Machine;

/// The pace: how often a pass runs with nothing new — the retry of a failed
/// switch, and the re-derivation of anything a crash left undone.
const TICK: Duration = Duration::from_secs(5 * 60);

/// This reader's name at the broker. The fold commits no position — its
/// recovery is the replay — so the name only has to be its own.
const CONSUMER: &str = "converge";

/// What a pass writes into the world beyond the log: the newest fact's
/// topology, held as watched values every consumer reads at its own moment
/// of use.
pub struct Book {
    /// Whose presence is read out of the fact's object list.
    pub us: EndpointId,
    /// The object peers — the cache's read-through order and replication's
    /// duty gate.
    pub peers: tokio::sync::watch::Sender<Peers>,
    /// The log hosts every dial asks first; empty while no fact names one.
    pub log: tokio::sync::watch::Sender<Vec<EndpointId>>,
}

impl Book {
    /// The newest word on the topology, written through. The two lists are
    /// independent facts, so each is read on its own: one that does not
    /// parse is warned and skipped, the other is written anyway, and the
    /// pass's remaining work is hostage to neither.
    fn note(&self, state: &State) {
        let topology = state.topology.as_ref().map(|(_, topology)| topology);
        match topology.map(|t| Peers::of(t, self.us)).transpose() {
            Ok(peers) => {
                self.peers.send(peers.unwrap_or_default()).ok();
            }
            Err(e) => warn!(
                error = format!("{e:#}"),
                "the fact's object list is mangled"
            ),
        }
        match topology.map(|t| t.log_endpoints()).transpose() {
            Ok(log) => {
                self.log.send(log.unwrap_or_default()).ok();
            }
            Err(e) => warn!(error = format!("{e:#}"), "the fact's log list is mangled"),
        }
    }
}

/// The folded state: the log reduced to this host's newest instruction and
/// its own newest published word.
#[derive(Debug, PartialEq)]
struct State {
    /// This member's name — facts naming anyone else fold to nothing.
    host: String,
    /// The newest Deploy naming this host, by log offset.
    deployed: Option<(u64, Deploy)>,
    /// The newest Status from this host, by log offset — what the log
    /// already says, against which a pass decides whether to speak.
    published: Option<(u64, Status)>,
    /// The newest word on the topology, kept apart from `deployed`: an
    /// instruction that says nothing about topology supersedes the switch
    /// without demoting the address book.
    topology: Option<(u64, protocol::Topology)>,
}

impl State {
    fn new(host: &str) -> Self {
        Self {
            host: host.to_string(),
            deployed: None,
            published: None,
            topology: None,
        }
    }

    fn deploy(&mut self, deploy: Deploy, offset: u64) {
        if deploy.host != self.host {
            return;
        }
        if let Some(topology) = &deploy.topology
            && self
                .topology
                .as_ref()
                .is_none_or(|(have, _)| offset > *have)
        {
            self.topology = Some((offset, topology.clone()));
        }
        if self
            .deployed
            .as_ref()
            .is_none_or(|(have, _)| offset > *have)
        {
            self.deployed = Some((offset, deploy));
        }
    }

    fn status(&mut self, status: Status, offset: u64) {
        if status.host == self.host
            && self
                .published
                .as_ref()
                .is_none_or(|(have, _)| offset >= *have)
        {
            self.published = Some((offset, status));
        }
    }

    /// Whether the log already says `outcome` for `closure` from this host.
    fn said(&self, closure: &str, outcome: Outcome) -> bool {
        self.published
            .as_ref()
            .is_some_and(|(_, s)| s.closure == closure && s.outcome() == outcome)
    }

    /// Fold a word this pass just gave, ahead of the log handing it back:
    /// the publish succeeded, so this *is* the log's newest — only its
    /// offset is still in flight, and anything later is genuinely later.
    fn spoke(&mut self, status: Status) {
        let next = self.published.as_ref().map_or(0, |(offset, _)| offset + 1);
        self.published = Some((next, status));
    }
}

fn reduce(host: &str) -> Fold<State> {
    Fold::new(State::new(host))
        .on::<Deploy>(DEPLOY, |state: &mut State, fact| {
            state.deploy(fact.message, fact.offset)
        })
        .on::<Status>(STATUS, |state: &mut State, fact| {
            state.status(fact.message, fact.offset)
        })
}

/// The duty, forever: dial, replay, follow with the pace, a pass per wake.
/// A dead connection or a failed pass tears the round down; the backoff
/// waits it out and the next round re-derives everything from a fresh
/// replay — recovery and steady state are the same code.
pub async fn run<M: Machine>(reach: &Reach, machine: &M, host: &str, book: &Book) -> Result<()> {
    let mut backoff = Backoff::new();
    loop {
        let started = Instant::now();
        if let Err(e) = round(reach, machine, host, book).await {
            warn!(
                error = format!("{e:#}"),
                "the converge round died — re-deriving"
            );
        }
        tokio::time::sleep(backoff.after(started.elapsed())).await;
    }
}

/// One round: two connections of this duty's own — the fold's tail must
/// never queue behind a publish — and the paced follow.
async fn round<M: Machine>(reach: &Reach, machine: &M, host: &str, book: &Book) -> Result<()> {
    let deploys = reach.dial().await?;
    let publisher = reach.dial().await?;
    info!(host = %host, "folding deploys");
    reduce(host)
        .follow(
            &deploys,
            CONSUMER,
            Some(TICK),
            async |state: &mut State, wake| pass(state, wake, machine, &publisher, book).await,
        )
        .await
}

/// One pass: write the address book, observe, publish on difference, act.
async fn pass<M: Machine>(
    state: &mut State,
    wake: Wake,
    machine: &M,
    publisher: &Log,
    book: &Book,
) -> Result<()> {
    // The topology rides each fact — written through before any switch
    // work, so the address book heals even while a deploy is mid-flight.
    book.note(state);

    // Factless: genesis's business is the disk, and this pass has no
    // instruction to derive an outcome from.
    let Some((_, deploy)) = &state.deployed else {
        return Ok(());
    };
    let deploy = deploy.clone();
    let closure = Path::new(&deploy.closure);
    let look = machine.look(closure).await?;

    if look.running {
        // Mid-mutation, and the running unit outranks the disk:
        // switch-to-configuration sets /run/current-system inside activate,
        // ahead of the units it starts and restarts, so the generation
        // already reads as the deployed closure while the switch is still
        // working. Judgment waits for the pass that sees the unit gone —
        // nothing is observed yet, and nothing unobservable rides the wire,
        // so the vocabulary stays {Switched, Failed}.
        return Ok(());
    }

    if machine.current().as_deref() == Some(closure) {
        // Converged — however that came to be: this process's own launch,
        // a predecessor the switch killed, a crash between activate and
        // publish. The derivation cannot tell them apart, which is the
        // point. A unit that failed *after* the generation flipped is a
        // partial activation — switched, with the failure as testimony.
        let detail = match &look.failed {
            Some(failure) => format!("switched; the activation reported a failure — {failure}"),
            None => "switched".into(),
        };
        speak(state, &deploy, Outcome::Switched, &detail, publisher).await?;
        // A dead attempt still loaded poisons every later activation's
        // exit code; nothing is running here, so sweep the corpses.
        if look.loaded {
            machine.sweep().await?;
        }
        return Ok(());
    }

    if let Some(detail) = &look.failed {
        // The unit's result and journal tail, captured before any sweep
        // destroys them; said once per (closure, outcome) — retries that
        // fail the same way add journal, not facts.
        speak(state, &deploy, Outcome::Failed, detail, publisher).await?;
        if matches!(wake, Wake::Head | Wake::Tick) {
            info!(closure = %deploy.closure, "retrying the failed switch");
            machine.start(closure).await?;
        }
        return Ok(());
    }

    // Due and unattempted — a fresh instruction, a rebooted machine, an
    // attempt an operator cleared: launch now, on any wake; only re-tries
    // are paced.
    info!(closure = %deploy.closure, "switching");
    machine.start(closure).await?;
    Ok(())
}

/// Publish the observed outcome exactly when the log does not already say
/// it. Identity is (closure, outcome): the detail is testimony, not a new
/// fact, so a retry failing with a fresh journal republishes nothing.
async fn speak(
    state: &mut State,
    deploy: &Deploy,
    outcome: Outcome,
    detail: &str,
    publisher: &Log,
) -> Result<()> {
    if state.said(&deploy.closure, outcome) {
        return Ok(());
    }
    let status = Status::of(&deploy.host, &deploy.closure, outcome, detail);
    publisher
        .publish(STATUS, &status)
        .await
        .context("publishing status")?;
    match outcome {
        Outcome::Switched => info!(closure = %deploy.closure, "converged"),
        _ => warn!(closure = %deploy.closure, detail = %detail, "converge failed"),
    }
    state.spoke(status);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use belmont_log::{At, ROOT_USER, fixture};
    use protocol::Topology;

    use super::*;
    use crate::switch::Look;

    fn deploy(host: &str, n: u8) -> Deploy {
        Deploy {
            host: host.into(),
            closure: format!("/nix/store/{n}-toplevel"),
            revision: format!("rev-{n}"),
            topology: None,
        }
    }

    /// A machine of scripted observations, recording what the pass asked of
    /// it — the whole systemd surface behind three fields.
    #[derive(Default)]
    struct Fake {
        current: Option<PathBuf>,
        look: Look,
        started: Mutex<Vec<PathBuf>>,
        swept: Mutex<u32>,
    }

    impl Machine for Fake {
        fn current(&self) -> Option<PathBuf> {
            self.current.clone()
        }

        async fn look(&self, _closure: &Path) -> Result<Look> {
            Ok(self.look.clone())
        }

        async fn sweep(&self) -> Result<()> {
            *self.swept.lock().unwrap() += 1;
            Ok(())
        }

        async fn start(&self, closure: &Path) -> Result<()> {
            self.started.lock().unwrap().push(closure.to_owned());
            Ok(())
        }
    }

    async fn scratch(broker: &fixture::Broker) -> Log {
        Log::open(
            At::Local(broker.addr.to_string()),
            ROOT_USER,
            fixture::Broker::CREDENTIAL,
        )
        .await
        .unwrap()
    }

    async fn statuses(log: &Log) -> Vec<Status> {
        log.replay(STATUS)
            .await
            .unwrap()
            .iter()
            .map(|event| event.decode::<Status>().unwrap())
            .collect()
    }

    fn book() -> (
        Book,
        tokio::sync::watch::Receiver<Peers>,
        tokio::sync::watch::Receiver<Vec<EndpointId>>,
    ) {
        let (peers_tx, peers_rx) = tokio::sync::watch::channel(Peers::default());
        let (log_tx, log_rx) = tokio::sync::watch::channel(Vec::new());
        (
            Book {
                us: endpoint(9),
                peers: peers_tx,
                log: log_tx,
            },
            peers_rx,
            log_rx,
        )
    }

    fn endpoint(n: u8) -> EndpointId {
        mesh::SecretKey::from_bytes(&[n; 32]).public()
    }

    /// Reversed and redelivered, with foreign hosts interleaved: the fold
    /// lands on the newest instruction and the newest own word.
    #[test]
    fn a_shuffled_replay_folds_to_the_newest_own_facts() {
        let deploys = [
            (deploy("a", 1), 0),
            (deploy("b", 2), 1),
            (deploy("a", 3), 2),
            (deploy("b", 4), 3),
        ];
        let words = [
            (
                Status::of("a", "/nix/store/1-toplevel", Outcome::Switched, ""),
                0,
            ),
            (
                Status::of("b", "/nix/store/2-toplevel", Outcome::Failed, ""),
                1,
            ),
            (
                Status::of("a", "/nix/store/1-toplevel", Outcome::Failed, ""),
                2,
            ),
        ];

        let mut ordered = State::new("a");
        for (d, offset) in &deploys {
            ordered.deploy(d.clone(), *offset);
        }
        for (s, offset) in &words {
            ordered.status(s.clone(), *offset);
        }

        let mut shuffled = State::new("a");
        for (d, offset) in deploys.iter().rev().chain(&deploys) {
            shuffled.deploy(d.clone(), *offset);
        }
        for (s, offset) in words.iter().rev().chain(&words) {
            shuffled.status(s.clone(), *offset);
        }

        assert_eq!(ordered, shuffled);
        assert_eq!(
            ordered.deployed.as_ref().unwrap().1.closure,
            "/nix/store/3-toplevel"
        );
        assert_eq!(
            ordered.published.as_ref().unwrap().1.outcome(),
            Outcome::Failed
        );
    }

    #[test]
    fn foreign_facts_fold_to_nothing() {
        let mut state = State::new("a");
        state.deploy(deploy("b", 1), 7);
        state.status(
            Status::of("b", "/nix/store/1-toplevel", Outcome::Switched, ""),
            7,
        );
        assert_eq!(state.deployed, None);
        assert_eq!(state.published, None);
    }

    /// The already-derived world: current is the deployed closure and the
    /// log already says Switched — a pass owes the wire nothing.
    #[tokio::test]
    async fn a_converged_pass_with_its_word_said_publishes_nothing() {
        let broker = fixture::Broker::start();
        let publisher = scratch(&broker).await;
        let (book, _, _) = book();
        let machine = Fake {
            current: Some("/nix/store/1-toplevel".into()),
            ..Fake::default()
        };
        let mut state = State::new("a");
        state.deploy(deploy("a", 1), 0);
        state.status(
            Status::of("a", "/nix/store/1-toplevel", Outcome::Switched, "switched"),
            0,
        );

        pass(&mut state, Wake::Head, &machine, &publisher, &book)
            .await
            .unwrap();
        assert_eq!(statuses(&publisher).await, []);
        assert_eq!(*machine.started.lock().unwrap(), Vec::<PathBuf>::new());
    }

    /// Observed ≠ published publishes once: the second pass reads its own
    /// word and rests — no fact batch has to hand it back first.
    #[tokio::test]
    async fn an_unsaid_outcome_publishes_exactly_once() {
        let broker = fixture::Broker::start();
        let publisher = scratch(&broker).await;
        let (book, _, _) = book();
        let machine = Fake {
            current: Some("/nix/store/1-toplevel".into()),
            ..Fake::default()
        };
        let mut state = State::new("a");
        state.deploy(deploy("a", 1), 0);

        for _ in 0..2 {
            pass(&mut state, Wake::Batch, &machine, &publisher, &book)
                .await
                .unwrap();
        }
        let said = statuses(&publisher).await;
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].outcome(), Outcome::Switched);
        assert_eq!(said[0].closure, "/nix/store/1-toplevel");
    }

    /// Cause B's lost fact, derived: the predecessor switched and died
    /// before publishing — the restarted daemon replays the log as it
    /// stands, observes current == deployed, and speaks the Switched its
    /// predecessor never could.
    #[tokio::test]
    async fn a_crashed_predecessor_s_switch_is_derived_not_lost() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        log.publish(DEPLOY, &deploy("a", 1)).await.unwrap();
        log.publish(
            STATUS,
            &Status::of("a", "/nix/store/1-toplevel", Outcome::Switched, "switched"),
        )
        .await
        .unwrap();
        log.publish(DEPLOY, &deploy("a", 2)).await.unwrap();

        // The restarted daemon: a fresh replay, the disk already switched.
        let mut state = reduce("a").replay(&log).await.unwrap();
        let machine = Fake {
            current: Some("/nix/store/2-toplevel".into()),
            ..Fake::default()
        };
        let (book, _, _) = book();
        let publisher = scratch(&broker).await;
        pass(&mut state, Wake::Head, &machine, &publisher, &book)
            .await
            .unwrap();

        let said = statuses(&publisher).await;
        assert_eq!(said.len(), 2);
        assert_eq!(said[1].closure, "/nix/store/2-toplevel");
        assert_eq!(said[1].outcome(), Outcome::Switched);
    }

    /// A failed unit rides the wire once, with its detail; the retry keys
    /// on the paced wakes alone, so the batches other hosts drive cannot
    /// hot-loop the attempt.
    #[tokio::test]
    async fn a_failure_is_published_with_its_detail_and_retried_on_the_tick() {
        let broker = fixture::Broker::start();
        let publisher = scratch(&broker).await;
        let (book, _, _) = book();
        let machine = Fake {
            current: Some("/nix/store/1-toplevel".into()),
            look: Look {
                failed: Some("belmont-switch-2.service: result=exit-code status=1".into()),
                loaded: true,
                running: false,
            },
            ..Fake::default()
        };
        let mut state = State::new("a");
        state.deploy(deploy("a", 2), 1);

        // Batches publish the observation and pace the retry out.
        for _ in 0..2 {
            pass(&mut state, Wake::Batch, &machine, &publisher, &book)
                .await
                .unwrap();
        }
        let said = statuses(&publisher).await;
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].outcome(), Outcome::Failed);
        assert!(
            said[0].detail.contains("result=exit-code"),
            "{}",
            said[0].detail
        );
        assert_eq!(*machine.started.lock().unwrap(), Vec::<PathBuf>::new());

        // The tick retries; the word is already said, so once it stays.
        pass(&mut state, Wake::Tick, &machine, &publisher, &book)
            .await
            .unwrap();
        assert_eq!(statuses(&publisher).await.len(), 1);
        assert_eq!(
            *machine.started.lock().unwrap(),
            [PathBuf::from("/nix/store/2-toplevel")]
        );
    }

    /// A fresh instruction launches on any wake — acting is prompt; only
    /// re-tries are paced — and nothing rides the wire until something is
    /// observed.
    #[tokio::test]
    async fn a_due_closure_launches_and_publishes_nothing_yet() {
        let broker = fixture::Broker::start();
        let publisher = scratch(&broker).await;
        let (book, _, _) = book();
        let machine = Fake {
            current: Some("/nix/store/1-toplevel".into()),
            ..Fake::default()
        };
        let mut state = State::new("a");
        state.deploy(deploy("a", 2), 1);

        pass(&mut state, Wake::Batch, &machine, &publisher, &book)
            .await
            .unwrap();
        assert_eq!(statuses(&publisher).await, []);
        assert_eq!(
            *machine.started.lock().unwrap(),
            [PathBuf::from("/nix/store/2-toplevel")]
        );
    }

    /// Mid-mutation is not an outcome: a running unit publishes nothing and
    /// launches nothing — the vocabulary stays {Switched, Failed}.
    #[tokio::test]
    async fn a_running_switch_rests_the_pass() {
        let broker = fixture::Broker::start();
        let publisher = scratch(&broker).await;
        let (book, _, _) = book();
        let machine = Fake {
            current: Some("/nix/store/1-toplevel".into()),
            look: Look {
                running: true,
                loaded: true,
                failed: None,
            },
            ..Fake::default()
        };
        let mut state = State::new("a");
        state.deploy(deploy("a", 2), 1);

        pass(&mut state, Wake::Tick, &machine, &publisher, &book)
            .await
            .unwrap();
        assert_eq!(statuses(&publisher).await, []);
        assert_eq!(*machine.started.lock().unwrap(), Vec::<PathBuf>::new());
    }

    /// The generation flips inside the activation, ahead of the units it
    /// starts, so a running switch is observed beside a disk that already
    /// reads as converged. The running unit wins: the pass publishes
    /// nothing, and the word the log ends up with is the one derived after
    /// the unit is gone — here a partial activation, whose failure rides as
    /// the Switched's testimony.
    #[tokio::test]
    async fn a_switch_running_past_the_generation_flip_defers_the_word() {
        let broker = fixture::Broker::start();
        let publisher = scratch(&broker).await;
        let (book, _, _) = book();
        let mut state = State::new("a");
        state.deploy(deploy("a", 2), 1);

        let activating = Fake {
            current: Some("/nix/store/2-toplevel".into()),
            look: Look {
                running: true,
                loaded: true,
                failed: None,
            },
            ..Fake::default()
        };
        pass(&mut state, Wake::Tick, &activating, &publisher, &book)
            .await
            .unwrap();
        assert_eq!(statuses(&publisher).await, []);
        assert_eq!(*activating.swept.lock().unwrap(), 0);

        // The unit exits 4 — a unit failed to start after the generation
        // flipped. The pass that sees the corpse derives the failure.
        let partial = Fake {
            current: Some("/nix/store/2-toplevel".into()),
            look: Look {
                running: false,
                loaded: true,
                failed: Some("belmont-switch-2.service: result=exit-code status=4".into()),
            },
            ..Fake::default()
        };
        pass(&mut state, Wake::Tick, &partial, &publisher, &book)
            .await
            .unwrap();
        let said = statuses(&publisher).await;
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].outcome(), Outcome::Switched);
        assert!(said[0].detail.contains("status=4"), "{}", said[0].detail);
    }

    /// Converged with a corpse loaded: the pass sweeps it, because a dead
    /// attempt left in memory poisons every later activation's exit code.
    #[tokio::test]
    async fn a_converged_pass_sweeps_the_corpses() {
        let broker = fixture::Broker::start();
        let publisher = scratch(&broker).await;
        let (book, _, _) = book();
        let machine = Fake {
            current: Some("/nix/store/2-toplevel".into()),
            look: Look {
                loaded: true,
                running: false,
                failed: None,
            },
            ..Fake::default()
        };
        let mut state = State::new("a");
        state.deploy(deploy("a", 2), 1);
        state.status(
            Status::of("a", "/nix/store/2-toplevel", Outcome::Switched, ""),
            0,
        );

        pass(&mut state, Wake::Tick, &machine, &publisher, &book)
            .await
            .unwrap();
        assert_eq!(statuses(&publisher).await, []);
        assert_eq!(*machine.swept.lock().unwrap(), 1);
    }

    /// One mangled list costs the book only that list: the log endpoints —
    /// what every dial reads — are written through beside an object list
    /// that does not parse.
    #[tokio::test]
    async fn a_mangled_object_list_leaves_the_log_book_written() {
        let broker = fixture::Broker::start();
        let publisher = scratch(&broker).await;
        let (book, peers_rx, log_rx) = book();
        let machine = Fake::default();
        let mut state = State::new("a");
        state.deploy(
            Deploy {
                topology: Some(Topology {
                    log: vec![endpoint(1).as_bytes().to_vec()],
                    object: vec![vec![7; 31]],
                }),
                ..deploy("a", 1)
            },
            0,
        );

        pass(&mut state, Wake::Batch, &machine, &publisher, &book)
            .await
            .unwrap();
        assert_eq!(*log_rx.borrow(), [endpoint(1)]);
        assert!(!peers_rx.borrow().hosting());
        assert!(peers_rx.borrow().others().is_empty());
    }

    /// The address book heals from factless to the fact's word: a member
    /// added mid-life reads its peers and its log out of its first fact.
    #[tokio::test]
    async fn the_book_heals_on_the_first_fact() {
        let broker = fixture::Broker::start();
        let publisher = scratch(&broker).await;
        let (book, peers_rx, log_rx) = book();
        let machine = Fake::default();
        let mut state = State::new("a");

        pass(&mut state, Wake::Head, &machine, &publisher, &book)
            .await
            .unwrap();
        assert!(!peers_rx.borrow().hosting());
        assert!(log_rx.borrow().is_empty());

        state.deploy(
            Deploy {
                topology: Some(Topology::of(&[endpoint(1)], &[endpoint(9), endpoint(2)])),
                ..deploy("a", 1)
            },
            0,
        );
        pass(&mut state, Wake::Batch, &machine, &publisher, &book)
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
        // the switch without demoting the address book.
        state.deploy(deploy("a", 2), 5);
        pass(&mut state, Wake::Batch, &machine, &publisher, &book)
            .await
            .unwrap();
        assert!(peers_rx.borrow().hosting());
        assert_eq!(*log_rx.borrow(), [endpoint(1)]);
        assert_eq!(
            state.deployed.as_ref().unwrap().1.closure,
            "/nix/store/2-toplevel"
        );
    }
}
