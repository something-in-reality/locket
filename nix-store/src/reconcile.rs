//! A round of a component's work, run again until it is done: after a failure that may pass, with
//! a backoff; a failure for good is returned.

use std::time::Duration;

use crate::Result;

/// The wait after a first failure; it doubles with each failure after, up to [`LONGEST`].
pub const FIRST: Duration = Duration::from_secs(1);

/// The longest wait after a failure.
pub const LONGEST: Duration = Duration::from_secs(5 * 60);

/// Returns the wait after the `failures`th failure in a row: [`FIRST`], doubled with each
/// failure after the first, up to [`LONGEST`].
pub fn backoff(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(16);
    FIRST.saturating_mul(1 << doublings).min(LONGEST)
}

/// Runs `round` until it succeeds or fails for good. A failure that may pass
/// ([`is_transient`](crate::Error::is_transient)) is written to standard error after `what`, and
/// the round runs again after its [`backoff`].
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
                eprintln!("{what} failed: {}", report(&error));
                sleep(backoff(failures)).await;
            }
            done => return done,
        }
    }
}

/// Returns `error` followed by each of its sources, after `: `.
pub fn report(error: &dyn std::error::Error) -> String {
    let mut report = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        report = format!("{report}: {cause}");
        source = cause.source();
    }
    report
}

/// Waits `duration` on `wasi:clocks`.
pub async fn sleep(duration: Duration) {
    let nanoseconds = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
    wasip3::clocks::monotonic_clock::wait_for(nanoseconds).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_doubles_with_each_failure_up_to_the_longest() {
        let waits: Vec<u64> = [1, 2, 3, 9, 10, 100].map(|n| backoff(n).as_secs()).into();
        assert_eq!(waits, [1, 2, 4, 256, 300, 300]);
    }
}
