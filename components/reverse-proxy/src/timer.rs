//! Timers on `wasi:clocks`: a hyper [`Timer`] for connection deadlines, and [`within`], which
//! applies a deadline to a future.

use std::future::Future;
use std::pin::{Pin, pin};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use futures::channel::oneshot;
use futures::future::{AbortHandle, Abortable, Either};
use hyper::rt::{Sleep, Timer};

/// hyper's timer on `wasi:clocks`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Clock;

impl Timer for Clock {
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Sleep>> {
        Box::pin(Alarm::new(duration))
    }

    fn sleep_until(&self, deadline: Instant) -> Pin<Box<dyn Sleep>> {
        self.sleep(deadline.saturating_duration_since(Instant::now()))
    }
}

/// A `wasi:clocks` sleep that runs as a task of the component, because hyper requires a `Send`
/// and `Sync` future and the component's sleep is neither. Dropping it aborts the task.
#[derive(Debug)]
struct Alarm {
    rung: oneshot::Receiver<()>,
    task: AbortHandle,
}

impl Alarm {
    /// Creates a sleep of `duration`.
    fn new(duration: Duration) -> Alarm {
        let (ring, rung) = oneshot::channel();
        let (task, registration) = AbortHandle::new_pair();
        wit_bindgen::spawn_local(async move {
            if Abortable::new(locket::sleep(duration), registration)
                .await
                .is_ok()
            {
                let _ = ring.send(());
            }
        });
        Alarm { rung, task }
    }
}

impl Future for Alarm {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        Pin::new(&mut self.rung).poll(cx).map(drop)
    }
}

impl Sleep for Alarm {}

impl Drop for Alarm {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A deadline that passed.
#[derive(Debug, thiserror::Error)]
#[error("timed out after {0:?}")]
pub(crate) struct Elapsed(pub(crate) Duration);

/// Returns the output of `future` if it completes within `duration`.
///
/// # Errors
///
/// Returns [`Elapsed`] if `duration` passes first, and drops `future`.
pub(crate) async fn within<F: Future>(duration: Duration, future: F) -> Result<F::Output, Elapsed> {
    let (future, passed) = (pin!(future), pin!(locket::sleep(duration)));
    match futures::future::select(future, passed).await {
        Either::Left((output, _)) => Ok(output),
        Either::Right(((), _)) => Err(Elapsed(duration)),
    }
}
