//! A round of a component's work, run again until it is done: after a failure that may pass, with
//! a backoff; a failure for good is returned.

use std::time::Duration;

use locket::schema::Report;

use crate::Result;

/// The wait after a first failure; it doubles with each failure after, up to [`LONGEST`].
pub const FIRST: Duration = Duration::from_secs(1);

/// The longest wait after a failure.
pub const LONGEST: Duration = Duration::from_secs(5 * 60);

/// Runs `round` until it succeeds or fails for good. A failure that may pass
/// ([`is_transient`](crate::Error::is_transient)) is written to standard error after `what`, and
/// the round runs again after its [`backoff`](locket::schema::backoff) from [`FIRST`] up to
/// [`LONGEST`].
///
/// # Errors
///
/// Returns the first failure of `round` that is not transient.
pub async fn retry<T>(what: &str, mut round: impl AsyncFnMut() -> Result<T>) -> Result<T> {
    let mut failures = 0;
    loop {
        match round().await {
            Err(error) if error.is_transient() => {
                failures += 1;
                eprintln!("{what} failed: {}", Report::new(&error));
                sleep(locket::schema::backoff(FIRST, LONGEST, failures)).await;
            }
            done => return done,
        }
    }
}

/// Waits `duration` on `wasi:clocks`.
pub async fn sleep(duration: Duration) {
    let nanoseconds = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
    wasip3::clocks::monotonic_clock::wait_for(nanoseconds).await;
}
