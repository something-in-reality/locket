//! The requests the operator's kernel sends, and what it reads of the log.
//!
//! A request answered [`Error::Retry`] is sent again with backoff until its time has passed: the
//! instance that handles it may still be starting.

use std::time::Duration;

use backon::{ExponentialBuilder, Retryable as _};
use kernel::Kernel;
use schema::native::Request;
use schema::{Error, Event, Name, Result};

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
        let response = kernel.request(host, component, request.clone()).await?;
        Ok(response.value)
    })
    .await
}

/// Returns the newest event of `key` on the topic of `T`, as the kernel's principal reads it:
/// `None` where the key holds none, or a value that is no `T`.
///
/// # Errors
///
/// Returns the log's error.
pub(crate) async fn newest<T: Event>(
    log: &log::Log,
    key: &str,
) -> std::result::Result<Option<(log::Event, T)>, log::Error> {
    let event = log.get(&T::TOPIC, key).await?;
    Ok(event.and_then(|event| {
        let value = schema::decode::<T>(event.value.as_deref()?).ok()?;
        Some((event, value))
    }))
}

/// Returns what `read` returns once it is not a transient error of the log, reading again until
/// `within` has passed.
///
/// # Errors
///
/// Returns the log's error that is not transient, or the last one past `within`.
pub(crate) async fn reached<T, F>(
    within: Duration,
    mut read: impl FnMut() -> F,
) -> std::result::Result<T, log::Error>
where
    F: Future<Output = std::result::Result<T, log::Error>>,
{
    let deadline = tokio::time::Instant::now() + within;
    let mut failures = 0;
    loop {
        match read().await {
            Err(error) if error.is_transient() && tokio::time::Instant::now() < deadline => {
                tracing::debug!("reading again: {error}");
                failures += 1;
                tokio::time::sleep(schema::backoff(FIRST, LONGEST, failures)).await;
            }
            read => return read,
        }
    }
}
