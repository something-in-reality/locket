//! A round of a component's work, run again until it is done: after a failure that may pass, with
//! `backon`'s exponential backoff on `wasi:clocks`; a failure for good is returned.

use std::time::Duration;

use backon::{ExponentialBuilder, Retryable as _};
use locket::schema::Report;

use crate::{Error, Result};

/// The wait after a first failure; it doubles with each failure after, up to [`LONGEST`].
pub const FIRST: Duration = Duration::from_secs(1);

/// The longest wait after a failure.
pub const LONGEST: Duration = Duration::from_secs(5 * 60);

/// Runs `round` until it succeeds or fails for good. A failure that may pass
/// ([`is_transient`](Error::is_transient)) is written to standard error after `what`, and the
/// round runs again after a wait from [`FIRST`] up to [`LONGEST`], without end.
///
/// # Errors
///
/// Returns the first failure of `round` that is not transient.
pub async fn retry<T, F, Fut>(what: &str, round: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let backoff = ExponentialBuilder::new()
        .with_min_delay(FIRST)
        .with_max_delay(LONGEST)
        .without_max_times();
    round
        .retry(backoff)
        .sleep(sleep)
        .when(Error::is_transient)
        .notify(|error, wait| eprintln!("{what} failed: {}; again in {wait:?}", Report::new(error)))
        .await
}

/// Waits `duration` on `wasi:clocks`.
pub async fn sleep(duration: Duration) {
    let nanoseconds = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
    wasip3::clocks::monotonic_clock::wait_for(nanoseconds).await;
}
