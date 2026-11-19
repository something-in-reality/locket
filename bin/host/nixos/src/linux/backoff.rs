//! [`Backoff`]: when a task's next reconcile runs. Reconciles are level-triggered: one at the
//! start, one on each change of the task's folds after a reconcile that succeeded, and while a
//! reconcile fails, another after an exponential backoff with a cap.

use std::time::Duration;

use anyhow::Result;
use backon::{BackoffBuilder as _, ExponentialBackoff, ExponentialBuilder};
use tracing::warn;

/// The waits after each failed reconcile: from 15 s, doubling up to an hour, without end.
const BACKOFF: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(15))
    .with_max_delay(Duration::from_hours(1))
    .without_max_times();

/// The waits after the next failed reconciles.
#[derive(Debug)]
pub(crate) struct Backoff(ExponentialBackoff);

impl Default for Backoff {
    fn default() -> Self {
        Backoff(BACKOFF.build())
    }
}

impl Backoff {
    /// Waits the backoff's next delay before the reconcile after one that waits on a peer, which
    /// is no failure and logs nothing.
    pub(crate) async fn wait(&mut self) {
        let wait = self.0.next().expect("the backoff has no limit");
        tokio::time::sleep(wait).await;
    }

    /// Returns once the reconcile after one that returned `reconciled` is due: after `changed` for
    /// a reconcile that succeeded, which resets the backoff, and after the backoff's next wait for
    /// one that failed. `task` names the task in the journal.
    ///
    /// # Errors
    ///
    /// The error `changed` returns: a fold that ended.
    pub(crate) async fn next(
        &mut self,
        task: &str,
        reconciled: Result<()>,
        changed: impl Future<Output = Result<()>>,
    ) -> Result<()> {
        match reconciled {
            Ok(()) => {
                *self = Backoff::default();
                changed.await
            }
            Err(error) => {
                let wait = self.0.next().expect("the backoff has no limit");
                warn!(
                    task,
                    error = format!("{error:#}"),
                    ?wait,
                    "the reconcile failed"
                );
                tokio::time::sleep(wait).await;
                Ok(())
            }
        }
    }
}
