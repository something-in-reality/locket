//! The requests the command sends as the native component `locket`, and what it reads of the log.
//!
//! A request to a component of WebAssembly is answered `result<_, error>`; one to a native
//! component is answered its response alone. A request answered [`Error::Retry`] is sent again
//! with backoff until [`ASK`] has passed: the instance that handles it may still be starting.

use std::time::Duration;

use kernel::{Function, Kernel};
use schema::kernel::Declare;
use schema::native;
use schema::{Error, Event, Name, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// How long a request answered `retry` is sent again for.
pub(crate) const ASK: Duration = Duration::from_secs(120);

/// The wait before a request first answered `retry` is sent again.
const FIRST: Duration = Duration::from_millis(50);

/// The most a request answered `retry` waits before it is sent again.
const LONGEST: Duration = Duration::from_secs(2);

/// Returns what `attempt` answers once it is not [`Error::Retry`], trying again with backoff
/// until `within` has passed.
pub(crate) async fn retried<T, F>(within: Duration, mut attempt: impl FnMut() -> F) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    let deadline = tokio::time::Instant::now() + within;
    let mut failures = 0;
    loop {
        match attempt().await {
            Err(Error::Retry(reason)) if tokio::time::Instant::now() < deadline => {
                tracing::debug!("sending again: {reason}");
                failures += 1;
                tokio::time::sleep(schema::backoff(FIRST, LONGEST, failures)).await;
            }
            answered => return answered,
        }
    }
}

/// Returns the answer of the component `component` of WebAssembly to the function `function`
/// of its export `interface`, with `params`.
pub(crate) async fn call<P, R>(
    kernel: &Kernel,
    component: &str,
    interface: &str,
    function: &str,
    params: &P,
) -> Result<R>
where
    P: Serialize,
    R: DeserializeOwned,
{
    let function = Function {
        component,
        interface,
        name: function,
    };
    retried(ASK, || async move {
        let answer = kernel
            .call::<&P, Result<R>>(native::LOCKET, function, None, params)
            .await?;
        answer.value
    })
    .await
}

/// Hands the kernel of `host` the signed declaration `signed`, trying again until `within` has
/// passed.
pub(crate) async fn declare(
    kernel: &Kernel,
    host: &str,
    signed: &schema::declaration::Signed,
    within: Duration,
) -> Result<()> {
    let host: Name = host.parse()?;
    retried(within, || async {
        let declare = Declare(signed.clone());
        let answer = kernel.request(native::LOCKET, Some(&host), declare).await;
        answer.map(drop)
    })
    .await
}

/// Returns the newest event of `key` on the topic of `T`, as `locket` reads it: `None` where the
/// key holds none.
///
/// # Errors
///
/// Returns the log's error, and [`Error::Reject`] for a value that is no `T`.
pub(crate) async fn newest<T: Event>(
    log: &log::Log,
    key: &str,
) -> std::result::Result<Option<(log::Event, T)>, log::Error> {
    let event = log.get(native::LOCKET, &T::TOPIC, key).await?;
    Ok(event.and_then(|event| {
        let value = schema::decode::<T>(event.value.as_deref()?).ok()?;
        Some((event, value))
    }))
}
