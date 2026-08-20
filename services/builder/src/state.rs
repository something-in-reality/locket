//! The fold: the event topic reduced to what a pass derives from — what main
//! is at, what has been attempted, what each host has been told, and which
//! revisions this builder has already refused.
//!
//! Handlers are a fold and never a transition: they see every fact the topic
//! holds, in any order a redelivery can produce, so a restarted builder
//! reaches the same state from the same log.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use belmont_log::{Fold, Trigger};
use identity::EndpointId;
use lock::{Hash, Rev};
use protocol::{Deploy, Event, Head, Refusal, build::Outcome, event};
use tracing::{trace, warn};

/// The first wait before a digest whose newest record is a failure is
/// attempted again, measured from that record's own publication time.
const RETRY: Duration = Duration::from_secs(5 * 60);

/// The longest that wait grows to, however many attempts have failed.
const RETRY_MAX: Duration = Duration::from_secs(60 * 60);

/// The builder's whole state, derived from the log.
#[derive(Debug, Default)]
pub(crate) struct State {
    /// The newest `Head`, by log offset — what main is at, as the log
    /// records it rather than as git last answered.
    head: Option<(u64, Rev)>,
    /// Every digest the log has a `Build` record for.
    builds: BTreeMap<Vec<u8>, Attempts>,
    /// The digest each host's newest `Deploy` names, by log offset.
    instructed: BTreeMap<EndpointId, (u64, Vec<u8>)>,
    /// The revisions already refused — a refusal is published once for a
    /// revision, and heals when the repo moves.
    refused: BTreeSet<Rev>,
}

/// What the log records of one digest.
#[derive(Debug, Default)]
struct Attempts {
    /// The newest attempt, by log offset.
    newest: Option<Attempt>,
    /// How many attempts ended in a failure — what the retry's wait grows
    /// with.
    failures: u32,
}

/// One attempt, as the log records it.
#[derive(Debug, Clone, Copy)]
struct Attempt {
    offset: u64,
    /// Publication time, μs — fact time, which the retry's wait is measured
    /// from, so a busy log cannot drive a retry early.
    ts: u64,
    outcome: Outcome,
}

/// The builder's one read of the log: the fleet's own facts, in one order.
pub(crate) fn reduce() -> Fold<State> {
    Fold::new(State::default()).on::<Event>(|state: &mut State, record| {
        let (offset, ts) = (record.offset, record.timestamp);
        match record.payload.kind {
            Some(event::Kind::Head(head)) => state.head(head, offset),
            Some(event::Kind::Build(build)) => state.build(build, offset, ts),
            Some(event::Kind::Deploy(deploy)) => state.deploy(deploy, offset),
            Some(event::Kind::Refusal(refusal)) => state.refusal(refusal),
            Some(event::Kind::Status(_)) => {}
            None => trace!(offset, "an event this belmont predates"),
        }
    })
}

impl State {
    fn head(&mut self, head: Head, offset: u64) {
        let Ok(rev) = head.rev.parse::<Rev>() else {
            warn!(offset, rev = %head.rev, "a Head names no revision");
            return;
        };
        if self.head.as_ref().is_none_or(|(have, _)| offset > *have) {
            self.head = Some((offset, rev));
        }
    }

    fn build(&mut self, build: protocol::Build, offset: u64, ts: u64) {
        let outcome = build.outcome();
        self.builds
            .entry(build.digest)
            .or_default()
            .record(Attempt {
                offset,
                ts,
                outcome,
            });
    }

    fn deploy(&mut self, deploy: Deploy, offset: u64) {
        let Ok(endpoint) = deploy.endpoint() else {
            warn!(offset, "a Deploy names no endpoint");
            return;
        };
        let slot = self.instructed.entry(endpoint).or_default();
        if offset >= slot.0 {
            *slot = (offset, deploy.digest);
        }
    }

    fn refusal(&mut self, refusal: Refusal) {
        if let Ok(rev) = refusal.rev.parse::<Rev>() {
            self.refused.insert(rev);
        }
    }

    /// What main is at, as the log records it.
    pub(crate) fn head_rev(&self) -> Option<&Rev> {
        self.head.as_ref().map(|(_, rev)| rev)
    }

    /// Whether this builder has already refused `rev`.
    pub(crate) fn refused(&self, rev: &Rev) -> bool {
        self.refused.contains(rev)
    }

    /// Whether `endpoint`'s newest instruction names `digest`.
    ///
    /// The instruction is what says a host is done — a build record with no
    /// instruction behind it means the ingest or the publish did not finish,
    /// and reading it as done would strand that host.
    pub(crate) fn instructed(&self, endpoint: &EndpointId, digest: &Hash) -> bool {
        self.instructed
            .get(endpoint)
            .is_some_and(|(_, named)| named.as_slice() == digest.as_bytes())
    }

    /// Whether `digest` is work on this trigger.
    ///
    /// A digest with no record, or one whose newest record is a build with no
    /// instruction behind it, is work now; a digest whose newest record is a
    /// failure is work on a paced wake alone, once the wait measured from that
    /// record has elapsed.
    pub(crate) fn due(&self, digest: &Hash, trigger: Trigger, now: u64) -> bool {
        let Some(attempt) = self
            .builds
            .get(digest.as_bytes().as_slice())
            .and_then(|attempts| attempts.newest.map(|newest| (newest, attempts.failures)))
        else {
            return true;
        };
        let (newest, failures) = attempt;
        match newest.outcome {
            Outcome::Built | Outcome::Unspecified => true,
            Outcome::Failed | Outcome::Refused => match trigger {
                Trigger::Batch => false,
                Trigger::ReplayComplete | Trigger::Tick => {
                    now >= newest.ts.saturating_add(wait(failures))
                }
            },
        }
    }

    /// Fold a fact this pass just published, ahead of the log handing it
    /// back: the publish succeeded, so this *is* the log's newest — only its
    /// offset is still in flight, and anything later is genuinely later.
    pub(crate) fn moved(&mut self, rev: Rev) {
        self.head = Some((self.head.as_ref().map_or(0, |(offset, _)| offset + 1), rev));
    }

    /// As [`State::moved`], for a revision this pass refused.
    pub(crate) fn refuse(&mut self, rev: Rev) {
        self.refused.insert(rev);
    }

    /// As [`State::moved`], for an attempt this pass published.
    ///
    /// The count of failures comes from the log alone: the fact arrives again
    /// when the log hands it back, so counting it here as well would derive a
    /// longer wait on a running builder than a replay derives from the same
    /// log.
    pub(crate) fn attempted(&mut self, digest: &Hash, outcome: Outcome, ts: u64) {
        let attempts = self.builds.entry(digest.as_bytes().to_vec()).or_default();
        let offset = attempts.newest.map_or(0, |newest| newest.offset + 1);
        attempts.newest = Some(Attempt {
            offset,
            ts,
            outcome,
        });
    }

    /// As [`State::moved`], for an instruction this pass published.
    pub(crate) fn told(&mut self, endpoint: EndpointId, digest: &Hash) {
        let slot = self.instructed.entry(endpoint).or_default();
        *slot = (slot.0 + 1, digest.as_bytes().to_vec());
    }
}

impl Attempts {
    fn record(&mut self, attempt: Attempt) {
        if self
            .newest
            .is_none_or(|newest| attempt.offset > newest.offset)
        {
            self.newest = Some(attempt);
        }
        if matches!(attempt.outcome, Outcome::Failed | Outcome::Refused) {
            self.failures += 1;
        }
    }
}

/// How long a digest waits before another attempt, μs: the first wait
/// doubling with every failure the log records, to a ceiling — so a
/// transient failure heals promptly and a permanent one settles into a slow
/// knock.
fn wait(failures: u32) -> u64 {
    let doublings = failures.saturating_sub(1).min(u32::BITS - 1);
    RETRY
        .saturating_mul(1u32 << doublings)
        .min(RETRY_MAX)
        .as_micros() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest(n: u8) -> Hash {
        Hash::of(&[n])
    }

    fn folded() -> State {
        State::default()
    }

    /// One `Build` record folded in, at the offset its publication time
    /// stands for.
    fn record(state: &mut State, digest: &Hash, outcome: Outcome, ts: u64) {
        state.build(
            protocol::Build {
                endpoint: Vec::new(),
                rev: String::new(),
                digest: digest.as_bytes().to_vec(),
                outcome: outcome.into(),
            },
            ts,
            ts,
        );
    }

    /// A digest the log has never recorded is work on any trigger — the
    /// out-of-date derivation, and the whole of what makes a fresh host
    /// build.
    #[test]
    fn a_digest_with_no_record_is_work_on_any_trigger() {
        let state = folded();
        for trigger in [Trigger::ReplayComplete, Trigger::Batch, Trigger::Tick] {
            assert!(state.due(&digest(1), trigger, 0));
        }
    }

    /// A built digest is work again until an instruction names it: a crash
    /// between the build and the Deploy would otherwise strand the host
    /// forever, and rebuilding costs a nix store hit.
    #[test]
    fn a_built_digest_with_no_instruction_is_work_again() {
        let mut state = folded();
        record(&mut state, &digest(1), Outcome::Built, 100);
        assert!(state.due(&digest(1), Trigger::Batch, 100));

        let endpoint = identity::SecretKey::from_bytes(&[7; 32]).public();
        state.told(endpoint, &digest(1));
        assert!(state.instructed(&endpoint, &digest(1)));
        assert!(!state.instructed(&endpoint, &digest(2)));
    }

    /// A failed digest waits: never on the batches other hosts' facts drive,
    /// and on a paced wake only once the wait measured from the record's own
    /// publication time has elapsed.
    #[test]
    fn a_failed_digest_waits_for_a_paced_wake() {
        let mut state = folded();
        record(&mut state, &digest(1), Outcome::Failed, 1_000);

        assert!(!state.due(&digest(1), Trigger::Batch, u64::MAX));
        assert!(!state.due(&digest(1), Trigger::Tick, 1_000 + wait(1) - 1));
        assert!(state.due(&digest(1), Trigger::Tick, 1_000 + wait(1)));
        assert!(state.due(&digest(1), Trigger::ReplayComplete, 1_000 + wait(1)));
    }

    /// A refused digest waits the same way: nix never ran, and the reason it
    /// did not is as likely to heal as a failure is.
    #[test]
    fn a_refused_digest_waits_the_same_way() {
        let mut state = folded();
        record(&mut state, &digest(1), Outcome::Refused, 1_000);
        assert!(!state.due(&digest(1), Trigger::Tick, 1_000));
        assert!(state.due(&digest(1), Trigger::Tick, 1_000 + wait(1)));
    }

    /// The wait doubles with every failure the log records and settles at the
    /// ceiling, so a permanently broken host is a slow knock rather than a
    /// hot loop.
    #[test]
    fn the_wait_doubles_with_every_failure() {
        assert_eq!(wait(0), RETRY.as_micros() as u64);
        assert_eq!(wait(1), RETRY.as_micros() as u64);
        assert_eq!(wait(2), 2 * RETRY.as_micros() as u64);
        assert_eq!(wait(3), 4 * RETRY.as_micros() as u64);
        assert_eq!(wait(u32::MAX), RETRY_MAX.as_micros() as u64);
    }

    /// A newest record wins by offset whatever order it arrives in, and a
    /// failure counts wherever it sits — so a redelivery folds to the same
    /// state the first delivery did.
    #[test]
    fn redelivery_and_disorder_fold_to_the_same_state() {
        let mut state = folded();
        record(&mut state, &digest(1), Outcome::Failed, 100);
        record(&mut state, &digest(1), Outcome::Built, 200);
        assert!(state.due(&digest(1), Trigger::Batch, 200));

        let mut state = folded();
        record(&mut state, &digest(1), Outcome::Built, 200);
        record(&mut state, &digest(1), Outcome::Failed, 100);
        assert!(state.due(&digest(1), Trigger::Batch, 200));
    }

    /// The publish-time fold and the replay derive one state: the failure is
    /// counted where the log records it, so a running builder waits exactly as
    /// long as a builder that restarted onto the same log.
    #[test]
    fn a_published_attempt_folds_as_the_log_replays_it() {
        let mut running = folded();
        running.attempted(&digest(1), Outcome::Failed, 1_000);
        record(&mut running, &digest(1), Outcome::Failed, 1_000);

        let mut replaying = folded();
        record(&mut replaying, &digest(1), Outcome::Failed, 1_000);

        for state in [&running, &replaying] {
            assert!(!state.due(&digest(1), Trigger::Tick, 1_000 + wait(1) - 1));
            assert!(state.due(&digest(1), Trigger::Tick, 1_000 + wait(1)));
        }
    }

    /// A refusal is published once for a revision, and the fold is what
    /// knows it has been.
    #[test]
    fn a_refused_revision_is_known_from_the_log() {
        let rev: Rev = "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".parse().unwrap();
        let mut state = folded();
        assert!(!state.refused(&rev));
        state.refusal(Refusal {
            rev: rev.to_string(),
            detail: "unresolved".into(),
        });
        assert!(state.refused(&rev));
    }

    /// The newest Head wins by offset, and a Head naming no revision folds to
    /// nothing.
    #[test]
    fn the_head_is_the_newest_revision_the_log_records() {
        let revs: [Rev; 2] = [
            "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".parse().unwrap(),
            "0".repeat(40).parse().unwrap(),
        ];
        let mut state = folded();
        state.head(
            Head {
                rev: revs[0].to_string(),
            },
            1,
        );
        state.head(
            Head {
                rev: revs[1].to_string(),
            },
            0,
        );
        state.head(Head { rev: "nope".into() }, 2);
        assert_eq!(state.head_rev(), Some(&revs[0]));
    }
}
