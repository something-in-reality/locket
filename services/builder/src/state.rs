//! The fold: the event topic reduced to what a pass derives from. What main
//! is at, what has been attempted, what each host has been told, and which
//! revisions this builder has already refused.
//!
//! Handlers are a fold and never a transition: they see every record the topic
//! holds, in any order a redelivery can produce, so a restarted builder
//! reaches the same state from the same log.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use belmont_log::{Fold, Latest, Published, Record, Trigger};
use identity::EndpointId;
use lock::{Hash, Rev};
use protocol::{Deploy, Event, Head, Refusal, build::Outcome, event};
use tracing::{trace, warn};

/// The first wait before a digest whose newest record is a failure is
/// attempted again, measured from that record's own publication time.
const RETRY: Duration = Duration::from_mins(5);

/// The longest that wait grows to, however many attempts have failed.
const RETRY_MAX: Duration = Duration::from_hours(1);

/// The builder's whole state, derived from the log.
#[derive(Debug, Default)]
pub(crate) struct State {
    /// The newest `Head`: what main is at, as the log records it rather than
    /// as git last answered.
    head: Latest<Rev>,
    /// Every digest the log has a `Build` record for.
    builds: BTreeMap<Hash, Attempts>,
    /// The digest each host's newest `Deploy` names.
    instructed: BTreeMap<EndpointId, Latest<Hash>>,
    /// The revisions already refused. A refusal is published once for a
    /// revision, and heals when the repo moves.
    refused: BTreeSet<Rev>,
}

/// What the log records of one digest.
#[derive(Debug, Default)]
struct Attempts {
    /// The newest attempt: its outcome, at the publication time the retry's
    /// wait is measured from, so a busy log cannot drive a retry early.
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
pub(crate) fn reduce() -> Fold<State> {
    Fold::new(State::default()).on::<Event>(State::fold)
}

impl State {
    /// Folds one event in.
    ///
    /// The log's delivery and a pass's own publish both arrive here: a publish
    /// answers with the position the broker assigned it, so folding what was
    /// just published is folding the record, and the delivery behind it folds
    /// to itself.
    pub(crate) fn fold(&mut self, record: Record<Event>) {
        let (envelope, event) = record.into_parts();
        match event.kind {
            Some(event::Kind::Head(head)) => self.head(&head, envelope),
            Some(event::Kind::Build(build)) => self.build(&build, envelope),
            Some(event::Kind::Deploy(deploy)) => self.deploy(&deploy, envelope),
            Some(event::Kind::Refusal(refusal)) => self.refusal(&refusal),
            Some(event::Kind::Status(_)) => {}
            None => trace!(offset = envelope.offset, "an event this belmont predates"),
        }
    }

    /// Folds one `Head` in.
    fn head(&mut self, head: &Head, envelope: Record<()>) {
        let Ok(rev) = head.rev.parse::<Rev>() else {
            warn!(offset = envelope.offset, rev = %head.rev, "a Head names no revision");
            return;
        };
        self.head.observe(Record::from_parts(envelope, rev));
    }

    /// Folds one `Build` in, keyed by the digest it attempted.
    fn build(&mut self, build: &protocol::Build, envelope: Record<()>) {
        let digest = match Hash::try_from(build.digest.as_slice()) {
            Ok(digest) => digest,
            Err(e) => {
                warn!(
                    offset = envelope.offset,
                    error = &e as &dyn std::error::Error,
                    "a Build names no digest"
                );
                return;
            }
        };
        let Ok(outcome) = Outcome::try_from(build.outcome) else {
            warn!(
                offset = envelope.offset,
                outcome = build.outcome,
                "a Build names no outcome"
            );
            return;
        };
        self.builds
            .entry(digest)
            .or_default()
            .record(Record::from_parts(envelope, outcome));
    }

    /// Folds one `Deploy` in, keyed by the host it instructs.
    fn deploy(&mut self, deploy: &Deploy, envelope: Record<()>) {
        let Ok(endpoint) = deploy.endpoint() else {
            warn!(offset = envelope.offset, "a Deploy names no endpoint");
            return;
        };
        let digest = match Hash::try_from(deploy.digest.as_slice()) {
            Ok(digest) => digest,
            Err(e) => {
                warn!(
                    offset = envelope.offset,
                    error = &e as &dyn std::error::Error,
                    "a Deploy names no digest"
                );
                return;
            }
        };
        self.instructed
            .entry(endpoint)
            .or_default()
            .observe(Record::from_parts(envelope, digest));
    }

    /// Folds one `Refusal` in.
    fn refusal(&mut self, refusal: &Refusal) {
        if let Ok(rev) = refusal.rev.parse::<Rev>() {
            self.refused.insert(rev);
        }
    }

    /// Returns what main is at, as the log records it.
    pub(crate) fn head_rev(&self) -> Option<&Rev> {
        self.head.get()
    }

    /// Returns whether this builder has already refused `rev`.
    pub(crate) fn refused(&self, rev: &Rev) -> bool {
        self.refused.contains(rev)
    }

    /// Returns whether `endpoint`'s newest instruction names `digest`.
    ///
    /// The instruction is what says a host is done. A build record with no
    /// instruction behind it means the ingest or the publish did not finish,
    /// and reading it as done would strand that host.
    pub(crate) fn instructed(&self, endpoint: &EndpointId, digest: &Hash) -> bool {
        self.instructed.get(endpoint).and_then(Latest::get) == Some(digest)
    }

    /// Returns whether `digest` is work on this trigger.
    ///
    /// A digest with no record, or one whose newest record is a build with no
    /// instruction behind it, is work now; a digest whose newest record is a
    /// failure is work on a paced wake alone, once the wait measured from that
    /// record's publication time has elapsed.
    ///
    /// `now` is this host's wall clock and the record's time is the broker's,
    /// so the wait a retry serves is off by the skew between the two. The
    /// waits are minutes; a builder whose clock sits within seconds of the
    /// log's paces as declared.
    pub(crate) fn due(&self, digest: &Hash, trigger: Trigger, now: Published) -> bool {
        let Some(attempts) = self.builds.get(digest) else {
            return true;
        };
        let (Some(outcome), Some(published)) = (attempts.newest.get(), attempts.newest.published())
        else {
            return true;
        };
        match outcome {
            Outcome::Built => true,
            Outcome::Failed => match trigger {
                Trigger::Batch => false,
                Trigger::ReplayComplete | Trigger::Tick => {
                    let failures = u32::try_from(attempts.failures.len()).unwrap_or(u32::MAX);
                    now >= published + wait(failures)
                }
            },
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
    use super::*;

    // Returns the digest of the one-byte input `n`.
    fn digest(n: u8) -> Hash {
        Hash::new(&[n])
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
                endpoint: Vec::new(),
                rev: String::new(),
                digest: digest.as_bytes().to_vec(),
                outcome: outcome.into(),
            }),
        ));
    }

    // An outcome this builder does not know is dropped rather than folded as
    // one it does: the failure before it stays the newest record and keeps
    // pacing the retry.
    #[test]
    fn build_naming_no_outcome_records_no_attempt() {
        let mut state = folded();
        record(&mut state, &digest(1), Outcome::Failed, 1_000);
        state.build(
            &protocol::Build {
                endpoint: Vec::new(),
                rev: String::new(),
                digest: digest(1).as_bytes().to_vec(),
                outcome: 7,
            },
            at(2_000),
        );
        assert!(!state.due(&digest(1), Trigger::Tick, Published::micros(999) + wait(1)));
        assert!(state.due(
            &digest(1),
            Trigger::Tick,
            Published::micros(1_000) + wait(1)
        ));
    }

    // A digest that is not 32 bytes reaches no entry a lookup can find, so it
    // is dropped at the fold rather than growing the map with the log.
    #[test]
    fn build_naming_no_digest_records_no_attempt() {
        let mut state = folded();
        state.build(
            &protocol::Build {
                endpoint: Vec::new(),
                rev: String::new(),
                digest: vec![7; 31],
                outcome: Outcome::Failed.into(),
            },
            at(1_000),
        );
        assert!(state.builds.is_empty());
    }

    #[test]
    fn digest_with_no_record_is_work_on_any_trigger() {
        let state = folded();
        for trigger in [Trigger::ReplayComplete, Trigger::Batch, Trigger::Tick] {
            assert!(state.due(&digest(1), trigger, Published::micros(0)));
        }
    }

    // A crash between the build and the Deploy would otherwise strand the host
    // forever, and rebuilding costs a nix store hit.
    #[test]
    fn built_digest_with_no_instruction_is_work_again() {
        let mut state = folded();
        record(&mut state, &digest(1), Outcome::Built, 100);
        assert!(state.due(&digest(1), Trigger::Batch, Published::micros(100)));

        let endpoint = identity::SecretKey::from_bytes(&[7; 32]).public();
        state.deploy(
            &Deploy {
                endpoint: endpoint.as_bytes().to_vec(),
                rev: String::new(),
                digest: digest(1).as_bytes().to_vec(),
                store_path: String::new(),
                apps: Vec::new(),
                secrets: Vec::new(),
                topology: None,
            },
            at(100),
        );
        assert!(state.instructed(&endpoint, &digest(1)));
        assert!(!state.instructed(&endpoint, &digest(2)));
    }

    // The wait is never spent on the batches other hosts' records drive, and a
    // paced wake acts only once the wait measured from the record's own
    // publication time has elapsed.
    #[test]
    fn failed_digest_waits_for_a_paced_wake() {
        let mut state = folded();
        record(&mut state, &digest(1), Outcome::Failed, 1_000);
        let due = Published::micros(1_000) + wait(1);

        assert!(!state.due(&digest(1), Trigger::Batch, Published::micros(u64::MAX)));
        assert!(!state.due(&digest(1), Trigger::Tick, Published::micros(999) + wait(1)));
        assert!(state.due(&digest(1), Trigger::Tick, due));
        assert!(state.due(&digest(1), Trigger::ReplayComplete, due));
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
    // record folded twice folds to the state one delivery reaches. The wait is
    // a function of the log rather than of the reading.
    #[test]
    fn redelivery_and_disorder_fold_to_the_same_state() {
        let mut state = folded();
        record(&mut state, &digest(1), Outcome::Failed, 100);
        record(&mut state, &digest(1), Outcome::Built, 200);
        assert!(state.due(&digest(1), Trigger::Batch, Published::micros(200)));

        let mut state = folded();
        record(&mut state, &digest(1), Outcome::Built, 200);
        record(&mut state, &digest(1), Outcome::Failed, 100);
        assert!(state.due(&digest(1), Trigger::Batch, Published::micros(200)));

        // The same failed record, delivered once and delivered again. This is
        // also the publish-time fold: a pass folds the record at the position
        // the broker assigned it, so the log's own delivery is a redelivery.
        let mut once = folded();
        record(&mut once, &digest(2), Outcome::Failed, 1_000);
        let mut again = folded();
        record(&mut again, &digest(2), Outcome::Failed, 1_000);
        record(&mut again, &digest(2), Outcome::Failed, 1_000);
        let due = Published::micros(1_000) + wait(1);
        for state in [&once, &again] {
            assert!(!state.due(&digest(2), Trigger::Tick, Published::micros(999) + wait(1)));
            assert!(state.due(&digest(2), Trigger::Tick, due));
        }
    }

    #[test]
    fn refused_revision_is_known_from_the_log() {
        let rev: Rev = "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".parse().unwrap();
        let mut state = folded();
        assert!(!state.refused(&rev));
        state.refusal(&Refusal {
            rev: rev.to_string(),
            detail: "unresolved".into(),
        });
        assert!(state.refused(&rev));
    }

    #[test]
    fn head_is_the_newest_revision_the_log_records() {
        let revs: [Rev; 2] = [
            "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".parse().unwrap(),
            "0".repeat(40).parse().unwrap(),
        ];
        let mut state = folded();
        state.head(
            &Head {
                rev: revs[0].to_string(),
            },
            at(1),
        );
        state.head(
            &Head {
                rev: revs[1].to_string(),
            },
            at(0),
        );
        state.head(&Head { rev: "nope".into() }, at(2));
        assert_eq!(state.head_rev(), Some(&revs[0]));
    }
}
