//! [`Backoff`]: when a part's next pass runs. A part's passes are level-triggered: one at the
//! start, one on each change of its folds after a pass that succeeded, and while a pass fails,
//! another after a doubling backoff with a cap.

use std::time::Duration;

use anyhow::Result;
use tracing::warn;

/// The first wait after a failed pass.
const FIRST: Duration = Duration::from_secs(15);

/// The longest wait after a failed pass.
const CAP: Duration = Duration::from_hours(1);

/// The wait after the next failed pass.
#[derive(Debug)]
pub(crate) struct Backoff(Duration);

impl Default for Backoff {
    fn default() -> Self {
        Backoff(FIRST)
    }
}

impl Backoff {
    /// Returns once the pass after one that returned `passed` is due: after `changed` for a pass
    /// that succeeded, which resets the backoff, and after the backoff for one that failed, which
    /// doubles it up to its cap. `part` names the part in the journal.
    ///
    /// # Errors
    ///
    /// The error `changed` returns: a fold that ended.
    pub(crate) async fn next(
        &mut self,
        part: &str,
        passed: Result<()>,
        changed: impl Future<Output = Result<()>>,
    ) -> Result<()> {
        match passed {
            Ok(()) => {
                self.0 = FIRST;
                changed.await
            }
            Err(error) => {
                warn!(part, error = format!("{error:#}"), backoff = ?self.0, "the pass failed");
                tokio::time::sleep(self.0).await;
                self.0 = (self.0 * 2).min(CAP);
                Ok(())
            }
        }
    }
}
