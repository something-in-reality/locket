//! The fold: the event topic reduced to what a pass derives from. What main
//! is at, what has been attempted, what each host has been told, and which
//! revisions this builder has already refused.
//!
//! Handlers are a fold and never a transition: they see every record the topic
//! holds, in any order a redelivery can produce, so a restarted builder
//! reaches the same state from the same log.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use belmont_log::{Fold, Latest, Record};
use identity::EndpointId;
use protocol::{Deploy, Event, Hash, Rev, build::Outcome};

/// The state the fold writes and the pass beside it reads.
pub(crate) type Shared = Arc<RwLock<State>>;

/// The first wait before a digest whose newest record is a failure is
/// attempted again, measured from the moment this builder's fold first read
/// that record.
const RETRY: Duration = Duration::from_mins(5);

/// The longest that wait grows to, however many attempts have failed.
const RETRY_MAX: Duration = Duration::from_hours(1);

/// The builder's whole state, derived from the log.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct State {
    /// The newest `Head`: what main is at, as the log records it rather than
    /// as git last answered.
    head: Latest<Rev>,
    /// Every digest the log has a `Build` record for.
    builds: BTreeMap<Hash, Attempts>,
    /// Each host's newest `Deploy`, whole.
    ///
    /// A projection down to the digest cannot notice that any other field of
    /// the record has gone stale, and the topology a `Deploy` carries is
    /// derived from a declaration that moves without moving any digest.
    instructed: BTreeMap<EndpointId, Latest<Deploy>>,
    /// The revisions already refused. A refusal is published once for a
    /// revision, and heals when the repo moves.
    refused: BTreeSet<Rev>,
}

/// What the log records of one digest.
#[derive(Debug, Default, PartialEq)]
struct Attempts {
    /// The newest attempt and its outcome. The retry's wait runs from the
    /// moment the fold first read this record, so a busy log cannot drive a
    /// retry early.
    newest: Latest<Outcome>,
    /// The offset of every attempt that ended in a failure, which is what the
    /// retry's wait grows with.
    ///
    /// Keyed by offset, so the count is a function of the log: one record
    /// folded twice, redelivered or folded by the pass that published it and
    /// again when the log hands it back, folds to the count one delivery
    /// reaches.
    failures: BTreeSet<u64>,
}

/// Returns the builder's one read of the log: the cluster's own events, in one
/// order.
///
/// The fold is the only writer of `state`; the pass beside it reads.
pub(crate) fn reduce(state: Shared) -> Fold<Shared> {
    Fold::new(state).on::<Event>(|state: &mut Shared, record| {
        state.write().expect("the builder's state").fold(record);
    })
}

impl State {
    /// Folds one event in.
    ///
    /// Every record arrives from the log, at the offset the broker assigned it,
    /// so one record folds once however many times it is delivered.
    fn fold(&mut self, record: Record<Event>) {
        let (envelope, event) = record.into_parts();
        match event {
            Event::Head(head) => self.head.observe(Record::from_parts(envelope, head.rev)),
            Event::Build(build) => self.build(build, envelope),
            Event::Deploy(deploy) => self.deploy(deploy, envelope),
            Event::Refusal(refusal) => {
                self.refused.insert(refusal.rev);
            }
            Event::Status(_) => {}
        }
    }

    /// Folds one `Build` in, keyed by the digest it attempted.
    fn build(&mut self, build: protocol::Build, envelope: Record<()>) {
        self.builds
            .entry(build.digest)
            .or_default()
            .record(Record::from_parts(envelope, build.outcome));
    }

    /// Folds one `Deploy` in, keyed by the host it instructs.
    fn deploy(&mut self, deploy: Deploy, envelope: Record<()>) {
        self.instructed
            .entry(deploy.endpoint)
            .or_default()
            .observe(Record::from_parts(envelope, deploy));
    }

    /// Returns what main is at, as the log records it.
    pub(crate) fn head_rev(&self) -> Option<&Rev> {
        self.head.get()
    }

    /// Returns whether this builder has already refused `rev`.
    pub(crate) fn refused(&self, rev: &Rev) -> bool {
        self.refused.contains(rev)
    }

    /// Returns `endpoint`'s newest instruction.
    ///
    /// The instruction is what says a host is done, and it says so about every
    /// field it carries. A build record with no instruction behind it means
    /// the ingest or the publish did not finish, and reading it as done would
    /// strand that host.
    pub(crate) fn instructed(&self, endpoint: &EndpointId) -> Option<&Deploy> {
        self.instructed.get(endpoint).and_then(Latest::get)
    }

    /// Returns whether `digest` is work now.
    ///
    /// A digest with no record, or one whose newest record is a build with no
    /// instruction behind it, is work; a digest whose newest record is a
    /// failure is work once the wait has run from the moment this fold first
    /// read that record. How long the wait is, is a function of the log; when
    /// it started is this builder's own monotonic clock, so no reading of a
    /// broker's clock enters and a restart lengthens the wait rather than
    /// shortening it.
    pub(crate) fn due(&self, digest: &Hash) -> bool {
        let Some(attempts) = self.builds.get(digest) else {
            return true;
        };
        let (Some(outcome), Some(elapsed)) = (attempts.newest.get(), attempts.newest.elapsed())
        else {
            return true;
        };
        match outcome {
            Outcome::Built => true,
            Outcome::Failed => {
                let failures = u32::try_from(attempts.failures.len()).unwrap_or(u32::MAX);
                elapsed >= wait(failures)
            }
        }
    }
}

impl Attempts {
    /// Folds one attempt in, keyed by its offset.
    fn record(&mut self, attempt: Record<Outcome>) {
        if attempt.payload == Outcome::Failed {
            self.failures.insert(attempt.offset);
        }
        self.newest.observe(attempt);
    }
}

/// Returns how long a digest waits before another attempt.
///
/// The first wait doubling with every failure the log records, to a ceiling.
///
/// A transient failure heals promptly and a permanent one settles into a slow
/// knock.
fn wait(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(u32::BITS - 1);
    RETRY.saturating_mul(1u32 << doublings).min(RETRY_MAX)
}

#[cfg(test)]
mod tests {
    use belmont_log::Published;

    use super::*;

    // Returns the digest of the one-byte input `n`.
    fn digest(n: u8) -> Hash {
        Hash::new(&[n])
    }

    // Returns the endpoint id derived from the one-byte key `n`.
    fn endpoint(n: u8) -> EndpointId {
        identity::SecretKey::from_bytes(&[n; 32]).public()
    }

    // Returns the revision `n` names.
    fn revision(n: u8) -> Rev {
        format!("{n:02x}").repeat(20).parse().expect("a revision")
    }

    fn folded() -> State {
        State::default()
    }

    // Returns the envelope of a record at `at`, its offset standing for its
    // publication time.
    fn at(at: u64) -> Record<()> {
        Record {
            offset: at,
            published: Published::micros(at),
            payload: (),
        }
    }

    // Folds one `Build` record in, at the offset its publication time stands
    // for.
    fn record(state: &mut State, digest: &Hash, outcome: Outcome, ts: u64) {
        state.fold(Record::from_parts(
            at(ts),
            Event::from(protocol::Build {
                endpoint: endpoint(1),
                rev: revision(1),
                digest: *digest,
                outcome,
                transcript: None,
            }),
        ));
    }

    #[test]
    fn digest_with_no_record_is_work() {
        let state = folded();
        assert!(state.due(&digest(1)));
    }

    // A crash between the build and the Deploy would otherwise strand the host
    // forever, and rebuilding costs a nix store hit.
    #[test]
    fn built_digest_with_no_instruction_is_work_again() {
        let mut state = folded();
        record(&mut state, &digest(1), Outcome::Built, 100);
        assert!(state.due(&digest(1)));

        let endpoint = endpoint(7);
        state.deploy(
            Deploy {
                endpoint,
                rev: revision(1),
                digest: digest(1),
                store_path: "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-toplevel"
                    .parse()
                    .expect("a store path"),
                apps: Vec::new(),
                topology: None,
                closure: Hash::from([0xcc; 32]),
            },
            at(100),
        );
        assert_eq!(
            state.instructed(&endpoint).map(|deploy| deploy.digest),
            Some(digest(1))
        );
    }

    // The wait runs on this builder's own monotonic clock from the moment its
    // fold read the failure, so neither another host's records nor any wall
    // clock — a suspended VM, an NTP step, a dead RTC — can bring the retry
    // forward or hold it off forever.
    #[tokio::test(start_paused = true)]
    async fn failed_digest_waits_out_the_record_it_read() {
        let mut state = folded();
        record(&mut state, &digest(1), Outcome::Failed, 1_000);
        assert!(!state.due(&digest(1)));

        tokio::time::advance(wait(1) / 2).await;
        assert!(!state.due(&digest(1)));
        tokio::time::advance(wait(1) / 2).await;
        assert!(state.due(&digest(1)));
    }

    // The wait settles at the ceiling, so a permanently broken host is a slow
    // knock rather than a hot loop.
    #[test]
    fn wait_doubles_with_every_failure() {
        assert_eq!(wait(0), RETRY);
        assert_eq!(wait(1), RETRY);
        assert_eq!(wait(2), 2 * RETRY);
        assert_eq!(wait(3), 4 * RETRY);
        assert_eq!(wait(u32::MAX), RETRY_MAX);
    }

    // A newest record wins by offset whatever order it arrives in, and one
    // record folded twice folds to the state one delivery reaches. Idempotence
    // is unconditional: the state is a function of the log and not of the
    // reading.
    #[test]
    fn redelivery_and_disorder_fold_to_the_same_state() {
        let mut state = folded();
        record(&mut state, &digest(1), Outcome::Failed, 100);
        record(&mut state, &digest(1), Outcome::Built, 200);
        assert!(state.due(&digest(1)));

        let mut state = folded();
        record(&mut state, &digest(1), Outcome::Built, 200);
        record(&mut state, &digest(1), Outcome::Failed, 100);
        assert!(state.due(&digest(1)));

        // One failure record, delivered once and delivered again: the failure
        // set is keyed by offset, so the count and the wait it grows are the
        // log's.
        let mut once = folded();
        record(&mut once, &digest(2), Outcome::Failed, 1_000);
        let mut again = folded();
        record(&mut again, &digest(2), Outcome::Failed, 1_000);
        record(&mut again, &digest(2), Outcome::Failed, 1_000);
        assert_eq!(once, again);
    }

    // A redelivered record is the record already held, so the wait it started
    // keeps running: a busy tail cannot hold a retry off forever by handing
    // the same failure back.
    #[tokio::test(start_paused = true)]
    async fn redelivery_does_not_restart_the_wait() {
        let mut state = folded();
        record(&mut state, &digest(2), Outcome::Failed, 1_000);

        tokio::time::advance(wait(1) / 2).await;
        record(&mut state, &digest(2), Outcome::Failed, 1_000);
        assert!(!state.due(&digest(2)));

        tokio::time::advance(wait(1) / 2).await;
        assert!(state.due(&digest(2)));
    }

    #[test]
    fn refused_revision_is_known_from_the_log() {
        let rev = revision(3);
        let mut state = folded();
        assert!(!state.refused(&rev));
        state.fold(Record::from_parts(
            at(0),
            Event::from(protocol::Refusal {
                rev,
                detail: "unresolved".into(),
            }),
        ));
        assert!(state.refused(&rev));
    }

    #[test]
    fn head_is_the_newest_revision_the_log_records() {
        let revs = [revision(1), revision(2)];
        let mut state = folded();
        state.fold(Record::from_parts(
            at(1),
            Event::from(protocol::Head { rev: revs[0] }),
        ));
        state.fold(Record::from_parts(
            at(0),
            Event::from(protocol::Head { rev: revs[1] }),
        ));
        assert_eq!(state.head_rev(), Some(&revs[0]));
    }
}
