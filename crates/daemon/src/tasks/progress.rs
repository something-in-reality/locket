//! [`Appender`]: a process's `Progress`, appended best-effort; and [`Reports`], one host's way to
//! one declared system, rate-limited.
//!
//! A `Progress` tells `locket status` how far a deployment has come and decides nothing, so its
//! append never delays or fails the work it reports: a task sends it to the appender's own task
//! and goes on, and an append that fails is logged and dropped. A process holds one appender, so
//! its records reach the log in the order its tasks sent them: a builder's last count of a build
//! before the fetch of the system it built. [`Reports`] sends a stage change at once, and counts
//! within a stage at coarse steps, so a deployment appends a few dozen.

use std::time::Duration;

use identity::{Host, Id, Report};
use log::{Log, Offset, Writer};
use nix::Builds;
use protocol::{Counts, Progress, Stage};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tracing::info;

/// The least share of a stage's total between two reports of its counts: 5 %, as one in 20.
const STEP: u64 = 20;

/// The least time between two reports of a stage's counts.
const PERIOD: Duration = Duration::from_secs(2);

/// The sender to a task that appends each `Progress` it is sent, in order.
///
/// Clones send to the same task, which ends once every clone and its [`Reports`] are dropped.
#[derive(Debug, Clone)]
pub(crate) struct Appender(mpsc::UnboundedSender<Progress>);

impl Appender {
    /// Spawns the task that appends to `log` each `Progress` sent, and returns its sender.
    ///
    /// The task appends what has queued since its last append together, the last of each run of
    /// one host's stage alone, and waits for an answer no longer than [`log::ANSWER`].
    pub(crate) fn spawn(log: &Log) -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        tokio::spawn(append(log.writer(), receiver));
        Appender(sender)
    }

    /// Returns the reports of `host`'s way to the system the `Declaration` at `declaration`
    /// names for it.
    pub(crate) fn reports(&self, host: Id<Host>, declaration: Offset) -> Reports {
        Reports {
            appender: self.clone(),
            host,
            declaration,
            last: None,
        }
    }

    /// Sends `progress` to the task.
    fn send(&self, progress: Progress) {
        // The task ends only once every sender is dropped, so a send fails only as the runtime
        // shuts down, when nothing reads the record.
        let _ = self.0.send(progress);
    }
}

/// The reports of one host's way to the system one `Declaration` names for it.
#[derive(Debug)]
pub(crate) struct Reports {
    appender: Appender,
    host: Id<Host>,
    declaration: Offset,
    /// The last stage sent, and its last counts sent and when.
    last: Option<(Stage, Option<(Counts, Instant)>)>,
}

impl Reports {
    /// Reports that `stage` is under way, its work uncounted.
    pub(crate) fn stage(&mut self, stage: Stage) {
        self.report(stage, None);
    }

    /// Reports the build's derivations built of those nix expects to build.
    pub(crate) fn building(&mut self, builds: Builds) {
        let counts = Counts::derivations(builds.done, builds.expected);
        self.report(Stage::Build, Some(counts));
    }

    /// Reports the fetch's bytes `held` of the closure's `total`.
    pub(crate) fn fetching(&mut self, held: u64, total: u64) {
        self.report(Stage::Fetch, Some(Counts::bytes(held, total)));
    }

    /// Reports `stage` with `counts`: at once when the stage differs from the last sent; within
    /// a stage, counts whose work done has grown by [`STEP`] of the total since the last counts
    /// sent, or reached it, once [`PERIOD`] has passed since those.
    fn report(&mut self, stage: Stage, counts: Option<Counts>) {
        let now = Instant::now();
        if let Some((last, sent)) = self.last
            && last == stage
        {
            let Some(counts) = counts else {
                return;
            };
            let done = sent.map_or(0, |(sent, _)| sent.done);
            let grown = counts.done.saturating_sub(done).saturating_mul(STEP) >= counts.total
                || counts.done >= counts.total;
            let due = sent.is_none_or(|(sent, at)| sent != counts && now - at >= PERIOD);
            if !grown || !due {
                return;
            }
        }
        self.last = Some((stage, counts.map(|counts| (counts, now))));
        self.appender.send(Progress {
            host: self.host,
            declaration: self.declaration,
            stage,
            counts,
        });
    }
}

/// Appends each `Progress` `received` sends, with `writer`, until every sender is dropped.
async fn append(mut writer: Writer<Progress>, mut received: mpsc::UnboundedReceiver<Progress>) {
    let mut queued = Vec::new();
    while received.recv_many(&mut queued, usize::MAX).await > 0 {
        let batch = latest(std::mem::take(&mut queued));
        let appended = tokio::time::timeout(log::ANSWER, writer.append_all(&batch)).await;
        // A `Progress` decides nothing, and a later one supersedes it: one the log fails to take
        // is dropped, and `status` shows the host's last stage the log holds.
        match appended {
            Ok(results) => {
                for (progress, result) in batch.iter().zip(results) {
                    if let Err(error) = result {
                        let (host, stage, error) =
                            (progress.host, progress.stage, Report::new(&error));
                        info!(%host, %stage, %error, "dropped a progress the log refused");
                    }
                }
            }
            Err(_) => {
                let (dropped, answer) = (batch.len(), log::ANSWER);
                info!(
                    dropped,
                    ?answer,
                    "dropped progress the log did not answer in time"
                );
            }
        }
    }
}

/// Returns `queued` with each run of one host's reports of one stage toward one declaration cut to
/// its last, in order.
fn latest(queued: Vec<Progress>) -> Vec<Progress> {
    let mut kept: Vec<Progress> = Vec::with_capacity(queued.len());
    for progress in queued {
        let held = kept
            .iter_mut()
            .rev()
            .find(|held| held.host == progress.host);
        match held {
            Some(held)
                if held.declaration == progress.declaration && held.stage == progress.stage =>
            {
                *held = progress;
            }
            _ => kept.push(progress),
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use identity::SecretKey;

    use super::*;

    fn host(seed: u8) -> Id<Host> {
        let key = SecretKey::from_bytes(&[seed; 32]).public();
        key.to_string().parse().expect("an id")
    }

    fn progress(host: Id<Host>, stage: Stage, done: u64) -> Progress {
        Progress {
            host,
            declaration: Offset::from(4),
            stage,
            counts: Some(Counts::bytes(done, 100)),
        }
    }

    /// Returns reports of `host(1)` toward the declaration at 4, and what they send.
    fn reports() -> (Reports, mpsc::UnboundedReceiver<Progress>) {
        let (sender, received) = mpsc::unbounded_channel();
        let reports = Appender(sender).reports(host(1), Offset::from(4));
        (reports, received)
    }

    /// Returns the stage and work done of each `Progress` sent so far.
    fn sent(received: &mut mpsc::UnboundedReceiver<Progress>) -> Vec<(Stage, Option<u64>)> {
        std::iter::from_fn(|| received.try_recv().ok())
            .map(|progress| (progress.stage, progress.counts.map(|counts| counts.done)))
            .collect()
    }

    // A stage change is sent at once; counts within a stage once the work has grown by 5 % of the
    // total or reached it, two seconds after the counts before, and never twice alike.
    #[tokio::test(start_paused = true)]
    async fn reports_send_stages_at_once_and_counts_at_coarse_steps() {
        let (mut reports, mut received) = reports();
        let bytes = |done| Some(Counts::bytes(done, 100));
        reports.report(Stage::Fetch, None);
        reports.report(Stage::Fetch, bytes(4));
        assert_eq!(sent(&mut received), [(Stage::Fetch, None)]);
        reports.report(Stage::Fetch, bytes(5));
        reports.report(Stage::Fetch, bytes(50));
        assert_eq!(sent(&mut received), [(Stage::Fetch, Some(5))]);
        tokio::time::advance(PERIOD / 2).await;
        reports.report(Stage::Fetch, bytes(60));
        assert_eq!(sent(&mut received), []);
        tokio::time::advance(PERIOD).await;
        reports.report(Stage::Fetch, bytes(100));
        tokio::time::advance(PERIOD).await;
        reports.report(Stage::Fetch, bytes(100));
        reports.report(Stage::Switch, None);
        reports.report(Stage::Switch, None);
        reports.report(Stage::Confirm, None);
        assert_eq!(
            sent(&mut received),
            [
                (Stage::Fetch, Some(100)),
                (Stage::Switch, None),
                (Stage::Confirm, None)
            ]
        );
    }

    // A queue keeps each stage change and the last of each run of one host's stage.
    #[test]
    fn queued_reports_keep_the_last_of_each_stage() {
        let (one, two) = (host(1), host(2));
        let queued = vec![
            progress(one, Stage::Build, 10),
            progress(two, Stage::Fetch, 10),
            progress(one, Stage::Build, 20),
            progress(one, Stage::Fetch, 0),
            progress(two, Stage::Fetch, 30),
            progress(one, Stage::Fetch, 40),
        ];
        assert_eq!(
            latest(queued),
            [
                progress(one, Stage::Build, 20),
                progress(two, Stage::Fetch, 30),
                progress(one, Stage::Fetch, 40),
            ]
        );
    }
}
