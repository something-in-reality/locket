//! Time on `wasi:clocks`: hyper's [`Timer`] of a connection's deadlines, and [`within`], a
//! future's deadline.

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

/// A wait of `wasi:clocks`, as a task of the component's: hyper asks for a `Send` and `Sync`
/// future, which a wait of the component's is not. Dropped, it ends its task.
#[derive(Debug)]
struct Alarm {
    rung: oneshot::Receiver<()>,
    task: AbortHandle,
}

impl Alarm {
    /// Returns the wait of `duration`.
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
#[error("deadline of {0:?} passed")]
pub(crate) struct Elapsed(pub(crate) Duration);

/// Returns what `future` returns, where it returns within `duration`.
///
/// # Errors
///
/// Returns [`Elapsed`] where `duration` passes first; `future` is dropped.
pub(crate) async fn within<F: Future>(duration: Duration, future: F) -> Result<F::Output, Elapsed> {
    let (future, passed) = (pin!(future), pin!(locket::sleep(duration)));
    match futures::future::select(future, passed).await {
        Either::Left((output, _)) => Ok(output),
        Either::Right(((), _)) => Err(Elapsed(duration)),
    }
}
