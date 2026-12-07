//! [`Supervisor`]: the process's tasks in one set, each restarted as its [`Restart`] says, a
//! failed run after a backoff up to [`LONGEST`]; and the waits a task makes on the log's folds
//! ([`until`], [`changed`]), whose end, [`Ended`], no restart recovers.

use std::time::Duration;

use anyhow::{Context as _, Result};
use control::Folds;
use control::fold::Ref;
use net::Backoff;
use tokio::sync::watch;
use tokio::task::{JoinError, JoinSet};
use tracing::{debug, info, warn};

/// The longest wait after a failed run.
pub(crate) const LONGEST: Duration = Duration::from_mins(5);

/// What the supervisor does once a task's run ends, as systemd's `Restart=` states it for a unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restart {
    /// Runs the task again: at once after a run that succeeded, which resets the backoff, and
    /// after the backoff's next wait, or the process's next reload, after one that failed. A run
    /// that fails with [`Ended`] ends the process.
    Always,
    /// The task's end, a success or a failure, ends the process, which its service manager
    /// starts again.
    No,
}

/// The end of a fold a task waits on: the log's client no longer folds a topic it reads, which
/// no restart of the task recovers, so the process ends and its service manager starts it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("log stream ended")]
pub struct Ended;

/// Returns once `f` of `folds` holds, within `bound` when given.
///
/// # Errors
///
/// [`Ended`] once a fold ends, and the wait outlasting `bound`.
pub(crate) async fn until(
    folds: &mut Folds,
    bound: Option<Duration>,
    f: impl FnMut(&Ref<'_>) -> bool,
) -> Result<()> {
    let waited = folds.wait_for(f);
    let waited = match bound {
        Some(bound) => tokio::time::timeout(bound, waited)
            .await
            .with_context(|| format!("timed out waiting for the log after {bound:?}"))?,
        None => waited.await,
    };
    Ok(waited.map_err(|_| Ended)?)
}

/// Returns once `folds` change.
///
/// # Errors
///
/// [`Ended`] once a fold ends.
pub(crate) async fn changed(folds: &mut Folds) -> Result<(), Ended> {
    folds.changed().await.map_err(|_| Ended)
}

/// Returns whether `error` may succeed if retried as it is, as the outermost cause in its chain
/// that classifies itself says: a [`closure::Error`], [`blob::Error`], [`nix::Error`] or
/// [`log::Error`] by its `is_transient`, and a timeout as transient. A failure no cause
/// classifies stands.
pub(crate) fn transient(error: &anyhow::Error) -> bool {
    error
        .chain()
        .find_map(|cause| {
            if let Some(error) = cause.downcast_ref::<closure::Error>() {
                Some(error.is_transient())
            } else if let Some(error) = cause.downcast_ref::<blob::Error>() {
                Some(error.is_transient())
            } else if let Some(error) = cause.downcast_ref::<nix::Error>() {
                Some(error.is_transient())
            } else if let Some(error) = cause.downcast_ref::<log::Error>() {
                Some(error.is_transient())
            } else {
                cause.is::<tokio::time::error::Elapsed>().then_some(true)
            }
        })
        .unwrap_or(false)
}

/// The process's tasks, in one set, each restarted as its [`Restart`] says, a failed run after
/// a backoff from the first wait or at the process's next reload.
///
/// # Examples
///
/// ```no_run
/// use std::time::Duration;
/// use daemon::{Restart, Supervisor};
/// use tokio::sync::watch;
///
/// # async fn run() -> anyhow::Result<()> {
/// let (_reload, reloads) = watch::channel(());
/// let mut tasks = Supervisor::new(Duration::from_secs(15), reloads);
/// tasks.spawn("tick", Restart::Always, || async {
///     tokio::time::sleep(Duration::from_secs(1)).await;
///     Ok(())
/// });
/// tasks.run().await
/// # }
/// ```
#[derive(Debug)]
pub struct Supervisor {
    tasks: JoinSet<Result<()>>,
    first: Duration,
    reloads: watch::Receiver<()>,
}

impl Supervisor {
    /// Returns a supervisor of no task, which waits `first` after a task's first failed run,
    /// doubling up to five minutes, or until the next of `reloads`.
    #[must_use]
    pub fn new(first: Duration, reloads: watch::Receiver<()>) -> Supervisor {
        Supervisor {
            tasks: JoinSet::new(),
            first,
            reloads,
        }
    }

    /// Runs the task `name`, each run the future `run` returns, as `restart` says. Under
    /// [`Restart::Always`] a run is one pass of the task and the wait for what starts the next.
    pub fn spawn<F, R>(&mut self, name: &'static str, restart: Restart, run: F)
    where
        F: FnMut() -> R + Send + 'static,
        R: Future<Output = Result<()>> + Send + 'static,
    {
        let supervised = supervise(name, restart, run, self.first, self.reloads.clone());
        self.tasks.spawn(supervised);
    }

    /// Returns once a task ends the process: a [`Restart::No`] task's end or a
    /// [`Restart::Always`] task's [`Ended`]. A task's panic unwinds from here, as it would from
    /// the process's own thread, and is never run again.
    ///
    /// # Errors
    ///
    /// The task's failure, and no task running.
    pub async fn run(&mut self) -> Result<()> {
        let joined = self.tasks.join_next().await.context("no task running")?;
        match joined.map_err(JoinError::try_into_panic) {
            Ok(ended) => ended,
            Err(Ok(panic)) => std::panic::resume_unwind(panic),
            Err(Err(cancelled)) => Err(cancelled.into()),
        }
    }

    /// Ends every task, and returns once each has ended.
    pub async fn shutdown(&mut self) {
        self.tasks.shutdown().await;
    }
}

/// Runs the task `name` as `restart` says, a failed run of a [`Restart::Always`] task logged at
/// `debug` when [`transient`] and at `warn` otherwise, then again after the next wait of a
/// backoff from `first` or the next of `reloads`.
async fn supervise<F, R>(
    name: &'static str,
    restart: Restart,
    mut run: F,
    first: Duration,
    mut reloads: watch::Receiver<()>,
) -> Result<()>
where
    F: FnMut() -> R,
    R: Future<Output = Result<()>>,
{
    if restart == Restart::No {
        return run().await;
    }
    let mut backoff = Backoff::new(first, LONGEST);
    loop {
        let Err(error) = run().await else {
            backoff.reset();
            continue;
        };
        if error.chain().any(|cause| cause.is::<Ended>()) {
            return Err(error);
        }
        let wait = backoff.next();
        let retried = transient(&error);
        let error = format!("{error:#}");
        if retried {
            debug!(task = name, error, ?wait, "task failed");
        } else {
            warn!(task = name, error, ?wait, "task failed");
        }
        reloads.mark_unchanged();
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            Ok(()) = reloads.changed() => info!(task = name, "reloaded"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use tokio::sync::mpsc;

    use super::*;

    /// The longest a test waits for a run.
    const WAIT: Duration = Duration::from_secs(5);

    /// How a run of a scripted task ends.
    #[derive(Debug)]
    enum Outcome {
        /// The run fails.
        Fails,
        /// A fold the run waits on ends.
        Ends,
    }

    /// Spawns into `supervisor` a [`Restart::Always`] task whose runs end as `script` says, then
    /// hold; returns the receiver of its runs.
    fn scripted(
        supervisor: &mut Supervisor,
        script: impl IntoIterator<Item = Outcome>,
    ) -> mpsc::UnboundedReceiver<()> {
        let script = Arc::new(Mutex::new(script.into_iter().collect::<VecDeque<_>>()));
        let (runs, ran) = mpsc::unbounded_channel();
        supervisor.spawn("scripted", Restart::Always, move || {
            runs.send(()).expect("the test receives");
            let next = script.lock().expect("the script").pop_front();
            async move {
                match next {
                    Some(Outcome::Fails) => anyhow::bail!("the run failed"),
                    Some(Outcome::Ends) => {
                        Err(anyhow::Error::from(Ended).context("the run waited"))
                    }
                    None => std::future::pending().await,
                }
            }
        });
        ran
    }

    // A failed run of a `Restart::Always` task runs again after the backoff's wait, and a run
    // whose fold ends ends the supervisor's run with that end.
    #[tokio::test]
    async fn an_always_task_runs_again_until_its_fold_ends() {
        let (_reload, reloads) = watch::channel(());
        let mut supervisor = Supervisor::new(Duration::from_millis(10), reloads);
        let mut ran = scripted(
            &mut supervisor,
            [Outcome::Fails, Outcome::Fails, Outcome::Ends],
        );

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
    #[tokio::test(start_paused = true)]
    async fn a_reload_ends_the_wait_after_a_failure() {
        let (reload, reloads) = watch::channel(());
        let mut supervisor = Supervisor::new(LONGEST, reloads);
        let mut ran = scripted(&mut supervisor, [Outcome::Fails]);

        let first = tokio::time::timeout(WAIT, ran.recv()).await;
        first.expect("the first run").expect("the task runs");
        let reloaded = tokio::time::Instant::now();
        tokio::time::sleep(Duration::from_millis(50)).await;
        reload.send_replace(());
        let second = tokio::time::timeout(WAIT, ran.recv()).await;
        second
            .expect("the run after the reload")
            .expect("the task runs");
        assert!(reloaded.elapsed() < LONGEST, "{:?}", reloaded.elapsed());
        supervisor.shutdown().await;
    }

    // A task's panic unwinds from the supervisor's run, though its policy restarts it.
    #[tokio::test]
    #[should_panic(expected = "the task panics")]
    async fn a_panic_unwinds_from_the_run() {
        let (_reload, reloads) = watch::channel(());
        let mut supervisor = Supervisor::new(Duration::from_millis(10), reloads);
        supervisor.spawn("panics", Restart::Always, || async {
            panic!("the task panics");
        });
        let ended = tokio::time::timeout(WAIT, supervisor.run()).await;
        drop(ended.expect("the run ends"));
    }

    // The end of a `Restart::No` task ends the supervisor's run, while its other tasks run on.
    #[tokio::test]
    async fn a_no_task_ending_ends_the_run() {
        let (_reload, reloads) = watch::channel(());
        let mut supervisor = Supervisor::new(Duration::from_millis(10), reloads);
        let _ran = scripted(&mut supervisor, []);
        let (done, mut ending) = mpsc::unbounded_channel::<()>();
        let mut ending = Some(async move { ending.recv().await });
        supervisor.spawn("once", Restart::No, move || {
            let ending = ending.take().expect("a restart-no task runs once");
            async move {
                ending.await;
                Ok(())
            }
        });

        done.send(()).expect("the task waits");
        let ended = tokio::time::timeout(WAIT, supervisor.run()).await;
        ended.expect("the run ends").expect("the task succeeded");
        supervisor.shutdown().await;
    }
}
