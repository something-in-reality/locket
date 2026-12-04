//! [`Task`]: a long-running task of the process, its name, its run and its [`Restart`], as a
//! supervisor's child specification states them; [`Supervisor`], which runs the process's tasks
//! in one set and restarts each as its policy says; [`Backoff`], the waits after a failed run; and
//! [`Ended`], the end of a fold a task reads, which no restart recovers.

use std::time::Duration;

use anyhow::{Context as _, Result};
use backon::{BackoffBuilder as _, ExponentialBackoff, ExponentialBuilder};
use protocol::Folds;
use tokio::task::{JoinError, JoinSet};
use tracing::{debug, info, warn};

use super::transient;

/// The longest wait after a failed run.
const LONGEST: Duration = Duration::from_hours(1);

/// What the supervisor does once a task's run ends, as systemd's `Restart=` states it for a unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(any(test, feature = "test-utils")),
    expect(unreachable_pub, reason = "exported under `test-utils`")
)]
pub enum Restart {
    /// Runs the task again: at once after a run that succeeded, which resets the backoff, and
    /// after the backoff's next wait, or the task's reload, after one that failed. A run that
    /// fails with [`Ended`] ends the process.
    Always,
    /// The task's end, a success or a failure, ends the process, which its service manager
    /// starts again.
    No,
}

/// A long-running task of the process: its name, its run on the log's folds, and what its end
/// means ([`Restart`]).
#[cfg_attr(
    not(any(test, feature = "test-utils")),
    expect(unreachable_pub, reason = "exported under `test-utils`")
)]
pub trait Task: Send + 'static {
    /// The task's name in the journal.
    const NAME: &'static str;

    /// What the supervisor does once a run ends.
    const RESTART: Restart;

    /// Runs the task on `folds`, the process's folds of the `declaration`, `deploy` and `status`
    /// topics, a copy of its own. Under [`Restart::Always`], a run is one pass of the task and the
    /// wait for what starts the next: a run that succeeds returns once the next is due.
    ///
    /// # Errors
    ///
    /// The task's failure: [`Ended`] when a fold it waits on ends.
    fn run(&mut self, folds: &mut Folds) -> impl Future<Output = Result<()>> + Send;

    /// Returns once the task is to run again before the wait after a failed run ends; by default
    /// never.
    fn reload(&mut self) -> impl Future<Output = ()> + Send {
        std::future::pending()
    }
}

/// The end of a fold a task waits on: the log's client no longer folds a topic it reads, which
/// no restart of the task recovers, so the process ends and its service manager starts it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("log stream ended")]
pub(crate) struct Ended;

/// Returns once `folds` change.
///
/// # Errors
///
/// [`Ended`] once a fold ends.
pub(crate) async fn changed(folds: &mut Folds) -> Result<(), Ended> {
    folds.changed().await.map_err(|_| Ended)
}

/// The process's tasks, in one set, each run on its own copy of the folds and restarted as its
/// [`Restart`] says, a failed run after a backoff from the first wait.
#[derive(Debug)]
#[cfg_attr(
    not(any(test, feature = "test-utils")),
    expect(unreachable_pub, reason = "exported under `test-utils`")
)]
pub struct Supervisor {
    tasks: JoinSet<Result<()>>,
    folds: Folds,
    first: Duration,
}

impl Supervisor {
    /// Returns a supervisor of no task, which runs each on `folds` and waits `first` after a
    /// task's first failed run, doubling up to an hour.
    #[cfg_attr(
        not(any(test, feature = "test-utils")),
        expect(unreachable_pub, reason = "exported under `test-utils`")
    )]
    #[must_use]
    pub fn new(folds: Folds, first: Duration) -> Supervisor {
        Supervisor {
            tasks: JoinSet::new(),
            folds,
            first,
        }
    }

    /// Runs `task` as its [`Restart`] says.
    #[cfg_attr(
        not(any(test, feature = "test-utils")),
        expect(unreachable_pub, reason = "exported under `test-utils`")
    )]
    pub fn spawn<T: Task>(&mut self, task: T) {
        self.tasks
            .spawn(supervise(task, self.folds.clone(), self.first));
    }

    /// Returns once a task ends the process: a [`Restart::No`] task's end or a
    /// [`Restart::Always`] task's [`Ended`]. A task's panic unwinds from here, as it would from
    /// the process's own thread, and is never run again.
    ///
    /// # Errors
    ///
    /// The task's failure, and no task running.
    #[cfg_attr(
        not(any(test, feature = "test-utils")),
        expect(unreachable_pub, reason = "exported under `test-utils`")
    )]
    pub async fn run(&mut self) -> Result<()> {
        let joined = self.tasks.join_next().await.context("no task running")?;
        match joined.map_err(JoinError::try_into_panic) {
            Ok(ended) => ended,
            Err(Ok(panic)) => std::panic::resume_unwind(panic),
            Err(Err(cancelled)) => Err(cancelled.into()),
        }
    }

    /// Ends every task, and returns once each has ended.
    #[cfg_attr(
        not(any(test, feature = "test-utils")),
        expect(unreachable_pub, reason = "exported under `test-utils`")
    )]
    pub async fn shutdown(&mut self) {
        self.tasks.shutdown().await;
    }
}

/// Runs `task` on `folds` as its [`Restart`] says, a failed run of a [`Restart::Always`] task
/// logged at `debug` when [`transient`] and at `warn` otherwise, then again after the next wait
/// of a backoff from `first` or the task's reload.
async fn supervise<T: Task>(mut task: T, mut folds: Folds, first: Duration) -> Result<()> {
    if T::RESTART == Restart::No {
        return task.run(&mut folds).await;
    }
    let mut backoff = Backoff::new(first);
    loop {
        let Err(error) = task.run(&mut folds).await else {
            backoff.reset();
            continue;
        };
        if error.chain().any(|cause| cause.is::<Ended>()) {
            return Err(error);
        }
        let wait = backoff.next();
        if transient(&error) {
            debug!(task = T::NAME, error = %format_args!("{error:#}"), ?wait, "task failed");
        } else {
            warn!(task = T::NAME, error = %format_args!("{error:#}"), ?wait, "task failed");
        }
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = task.reload() => info!(task = T::NAME, "reloaded"),
        }
    }
}

/// The waits after the next failed runs: from the first, doubling up to [`LONGEST`], without
/// end.
#[derive(Debug)]
pub(crate) struct Backoff {
    first: Duration,
    waits: ExponentialBackoff,
}

impl Backoff {
    /// Returns the waits from `first` ([`crate::platform::Platform::backoff`]).
    pub(crate) fn new(first: Duration) -> Self {
        let waits = ExponentialBuilder::new()
            .with_min_delay(first)
            .with_max_delay(LONGEST)
            .without_max_times()
            .build();
        Backoff { first, waits }
    }

    /// Returns the next wait.
    pub(crate) fn next(&mut self) -> Duration {
        self.waits.next().expect("the backoff has no limit")
    }

    /// Starts the waits again from the first.
    pub(crate) fn reset(&mut self) {
        *self = Backoff::new(self.first);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use protocol::{Deploys, Statuses};
    use tokio::sync::{mpsc, watch};

    use super::*;

    /// The longest a test waits for a run.
    const WAIT: Duration = Duration::from_secs(5);

    /// How a run of a [`Scripted`] task ends.
    #[derive(Debug)]
    enum Outcome {
        /// The run fails.
        Fails,
        /// A fold the run waits on ends.
        Ends,
    }

    /// A [`Restart::Always`] task whose runs end as its script says, then hold; each run is sent
    /// on `runs`, and each of `reloads` is a reload.
    #[derive(Debug)]
    struct Scripted {
        script: VecDeque<Outcome>,
        runs: mpsc::UnboundedSender<()>,
        reloads: mpsc::UnboundedReceiver<()>,
    }

    impl Task for Scripted {
        const NAME: &'static str = "scripted";
        const RESTART: Restart = Restart::Always;

        async fn run(&mut self, _: &mut Folds) -> Result<()> {
            self.runs.send(()).expect("the test receives");
            match self.script.pop_front() {
                Some(Outcome::Fails) => anyhow::bail!("the run failed"),
                Some(Outcome::Ends) => Err(anyhow::Error::from(Ended).context("the run waited")),
                None => std::future::pending().await,
            }
        }

        async fn reload(&mut self) {
            if self.reloads.recv().await.is_none() {
                std::future::pending::<()>().await;
            }
        }
    }

    /// A [`Restart::Always`] task whose run panics.
    #[derive(Debug)]
    struct Panics;

    impl Task for Panics {
        const NAME: &'static str = "panics";
        const RESTART: Restart = Restart::Always;

        async fn run(&mut self, _: &mut Folds) -> Result<()> {
            panic!("the task panics");
        }
    }

    /// A [`Restart::No`] task that succeeds once `done` is sent.
    #[derive(Debug)]
    struct Once {
        done: mpsc::UnboundedReceiver<()>,
    }

    impl Task for Once {
        const NAME: &'static str = "once";
        const RESTART: Restart = Restart::No;

        async fn run(&mut self, _: &mut Folds) -> Result<()> {
            self.done.recv().await;
            Ok(())
        }
    }

    /// Returns folds of no record, which stay open while the returned senders live.
    fn folds() -> (impl Sized, Folds) {
        let (declared, declarations) = watch::channel(None);
        let (deployed, deploys) = watch::channel(Deploys::default());
        let (statused, statuses) = watch::channel(Statuses::default());
        let folds = Folds::new(declarations, deploys, statuses);
        ((declared, deployed, statused), folds)
    }

    /// Returns the task of `script`, the receiver of its runs and the sender of its reloads.
    fn scripted(
        script: impl IntoIterator<Item = Outcome>,
    ) -> (
        Scripted,
        mpsc::UnboundedReceiver<()>,
        mpsc::UnboundedSender<()>,
    ) {
        let (runs, ran) = mpsc::unbounded_channel();
        let (reload, reloads) = mpsc::unbounded_channel();
        let task = Scripted {
            script: script.into_iter().collect(),
            runs,
            reloads,
        };
        (task, ran, reload)
    }

    // A failed run of a `Restart::Always` task runs again after the backoff's wait, and a run
    // whose fold ends ends the supervisor's run with that end.
    #[tokio::test]
    async fn an_always_task_runs_again_until_its_fold_ends() {
        let (_senders, folds) = folds();
        let (task, mut ran, _reload) = scripted([Outcome::Fails, Outcome::Fails, Outcome::Ends]);
        let mut supervisor = Supervisor::new(folds, Duration::from_millis(10));
        supervisor.spawn(task);

        let ended = tokio::time::timeout(WAIT, supervisor.run()).await;
        let ended = ended.expect("the run ends").expect_err("the fold ended");
        assert!(ended.downcast_ref::<Ended>().is_some(), "{ended:#}");
        let mut runs = 0;
        while ran.try_recv().is_ok() {
            runs += 1;
        }
        assert_eq!(runs, 3);
    }

    // A reload ends the wait after a failed run, however long the backoff's wait.
    #[tokio::test]
    async fn a_reload_ends_the_wait_after_a_failure() {
        let (_senders, folds) = folds();
        let (task, mut ran, reload) = scripted([Outcome::Fails]);
        let mut supervisor = Supervisor::new(folds, LONGEST);
        supervisor.spawn(task);

        let first = tokio::time::timeout(WAIT, ran.recv()).await;
        first.expect("the first run").expect("the task runs");
        reload.send(()).expect("the task reloads");
        let second = tokio::time::timeout(WAIT, ran.recv()).await;
        second
            .expect("the run after the reload")
            .expect("the task runs");
        supervisor.shutdown().await;
    }

    // A task's panic unwinds from the supervisor's run, though its policy restarts it.
    #[tokio::test]
    #[should_panic(expected = "the task panics")]
    async fn a_panic_unwinds_from_the_run() {
        let (_senders, folds) = folds();
        let mut supervisor = Supervisor::new(folds, Duration::from_millis(10));
        supervisor.spawn(Panics);
        let ended = tokio::time::timeout(WAIT, supervisor.run()).await;
        drop(ended.expect("the run ends"));
    }

    // The end of a `Restart::No` task ends the supervisor's run, while its other tasks run on.
    #[tokio::test]
    async fn a_no_task_ending_ends_the_run() {
        let (_senders, folds) = folds();
        let (task, _ran, _reload) = scripted([]);
        let (done, ending) = mpsc::unbounded_channel();
        let mut supervisor = Supervisor::new(folds, Duration::from_millis(10));
        supervisor.spawn(task);
        supervisor.spawn(Once { done: ending });

        done.send(()).expect("the task waits");
        let ended = tokio::time::timeout(WAIT, supervisor.run()).await;
        ended.expect("the run ends").expect("the task succeeded");
        supervisor.shutdown().await;
    }
}
