//! The requests the operator's kernel sends, and what it reads of the log.
//!
//! A request answered [`Error::Retry`] is sent again with backoff until its time has passed: the
//! instance that handles it may still be starting.

use std::time::Duration;

use backon::{ExponentialBuilder, Retryable as _};
use kernel::Kernel;
use schema::native::{self, Request};
use schema::{Error, Name, Result};

/// How long a request answered `retry` is sent again for.
pub(crate) const ASK: Duration = Duration::from_secs(120);

/// The wait before a request first answered `retry` is sent again.
const FIRST: Duration = Duration::from_millis(50);

/// The most a request answered `retry` waits before it is sent again.
const LONGEST: Duration = Duration::from_secs(2);

/// Returns what `attempt` answers once it is not [`Error::Retry`], trying again with backoff
/// from [`FIRST`], doubling up to [`LONGEST`], while `within` has not passed.
pub(crate) async fn retried<T, F>(within: Duration, attempt: impl FnMut() -> F) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    let deadline = tokio::time::Instant::now() + within;
    let backoff = ExponentialBuilder::new()
        .with_min_delay(FIRST)
        .with_max_delay(LONGEST)
        .without_max_times();
    attempt
        .retry(backoff)
        .when(|error| matches!(error, Error::Retry(_)) && tokio::time::Instant::now() < deadline)
        .notify(|error, _| tracing::debug!("sending again: {error}"))
        .await
}

/// Returns the response of the component `component` of the kernel of `host`, or of `kernel`
/// itself where `host` is `None`, to `request`, sent again while it is answered `retry` until
/// `within` has passed.
pub(crate) async fn request<R: Request + Clone>(
    kernel: &Kernel,
    host: Option<&Name>,
    component: &Name,
    request: &R,
    within: Duration,
) -> Result<R::Response> {
    retried(within, || async {
        let sender = Name::from_static(native::KERNEL);
        let response = kernel
            .request(&sender, host, component, request.clone())
            .await?;
        Ok(response.value)
    })
    .await
}

/// Returns what `read` returns once it is not a transient error of the log, reading again with
/// backoff from [`FIRST`], doubling up to [`LONGEST`], while `within` has not passed.
///
/// # Errors
///
/// Returns the log's error that is not transient, or the last one past `within`.
pub(crate) async fn reached<T, F>(
    within: Duration,
    read: impl FnMut() -> F,
) -> std::result::Result<T, log::Error>
where
    F: Future<Output = std::result::Result<T, log::Error>>,
{
    let deadline = tokio::time::Instant::now() + within;
    let backoff = ExponentialBuilder::new()
        .with_min_delay(FIRST)
        .with_max_delay(LONGEST)
        .without_max_times();
    read.retry(backoff)
        .when(|error: &log::Error| error.is_transient() && tokio::time::Instant::now() < deadline)
        .notify(|error, _| tracing::debug!("reading again: {error}"))
        .await
}
