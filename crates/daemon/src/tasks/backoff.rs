//! [`Backoff`]: when a task's next reconcile runs, and [`Backoff::run`], the driver of each
//! task's reconciles. Reconciles are level-triggered: one at the start, one on each change of the
//! folds after a reconcile that succeeded, and while a reconcile fails, another after an
//! exponential backoff with a cap.

use std::convert::Infallible;
use std::time::Duration;

use anyhow::Result;
use backon::{BackoffBuilder as _, ExponentialBackoff, ExponentialBuilder};
use tracing::warn;

use super::Folds;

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
    /// Waits the backoff's next delay before a reconcile tries again a peer it waits on, which is
    /// no failure and logs nothing.
    pub(crate) async fn wait(&mut self) {
        let wait = self.0.next().expect("the backoff has no limit");
        tokio::time::sleep(wait).await;
    }

    /// Runs `reconcile` over `folds`, then again each time the next is due: once the folds change
    /// after a reconcile that succeeded, which resets the backoff, and after the backoff's next
    /// wait after one that failed. `task` names the task in the journal.
    ///
    /// # Errors
    ///
    /// A fold ending.
    pub(crate) async fn run(
        &mut self,
        task: &str,
        folds: &mut Folds,
        mut reconcile: impl AsyncFnMut(&mut Folds) -> Result<()>,
    ) -> Result<Infallible> {
        loop {
            match reconcile(folds).await {
                Ok(()) => {
                    *self = Backoff::default();
                    folds.changed().await?;
                }
                Err(error) => {
                    let wait = self.0.next().expect("the backoff has no limit");
                    warn!(
                        task,
                        error = %format_args!("{error:#}"),
                        ?wait,
                        "the reconcile failed"
                    );
                    tokio::time::sleep(wait).await;
                }
            }
        }
    }
}
