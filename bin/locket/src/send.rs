//! The requests the command sends as the native component `locket`, and what it reads of the log.
//!
//! A request to a component of WebAssembly is answered `result<_, error>`; one to a native
//! component is answered its response alone. A request answered [`Error::Retry`] is sent again
//! with backoff until [`ASK`] has passed: the instance that handles it may still be starting.

use std::time::Duration;

use kernel::{Kernel, Message};
use locket::kernel::Declare;
use locket::native::{self, Request as _};
use locket::{Error, Event, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// How long a request answered `retry` is sent again for.
pub(crate) const ASK: Duration = Duration::from_secs(120);

/// The most a request answered `retry` waits before it is sent again.
const BACKOFF: Duration = Duration::from_secs(2);

/// Returns what `attempt` answers once it is not [`Error::Retry`], trying again with backoff
/// until `within` has passed.
pub(crate) async fn retried<T, F>(within: Duration, mut attempt: impl FnMut() -> F) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    let deadline = tokio::time::Instant::now() + within;
    let mut wait = Duration::from_millis(50);
    loop {
        match attempt().await {
            Err(Error::Retry(reason)) if tokio::time::Instant::now() < deadline => {
                tracing::debug!("sending again: {reason}");
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(BACKOFF);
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
    retried(ASK, || async move {
        let target = kernel.export(native::LOCKET, component, interface, None)?;
        let response = target.call(function, Message::of(params)).await?;
        locket::decode::<Result<R>>(&response.bytes)?
    })
    .await
}

/// Hands the kernel of `host` the signed declaration `signed`, trying again until `within` has
/// passed.
pub(crate) async fn declare(
    kernel: &Kernel,
    host: &str,
    signed: &locket::declaration::Signed,
    within: Duration,
) -> Result<()> {
    retried(within, || async move {
        let target = kernel.export(
            native::LOCKET,
            native::KERNEL,
            Declare::INTERFACE,
            Some(host),
        )?;
        let response = target
            .call("declare", Message::of(&Declare(signed.clone())))
            .await?;
        locket::decode::<()>(&response.bytes)
    })
    .await
}

/// Returns `topic` as the log names it.
pub(crate) fn topic(topic: &str) -> log::Topic {
    topic.parse().expect("the contract's topics are topics")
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
    let event = log.get(native::LOCKET, &topic(T::TOPIC), key).await?;
    Ok(event.and_then(|event| {
        let value = locket::decode::<T>(event.value.as_deref()?).ok()?;
        Some((event, value))
    }))
}
