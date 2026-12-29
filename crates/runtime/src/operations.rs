use std::{
    collections::BTreeMap,
    pin::{Pin, pin},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Wake, Waker},
    time::Duration,
};

use tokio::{
    sync::oneshot,
    task::{coop::unconstrained, yield_now},
};
use wasmtime::{Result, format_err};
use wasmtime_wasi::{HostMonotonicClock, HostWallClock};

/// A time that has passed. An operation with such a time has the present one.
pub(crate) const NOW: u64 = 0;

/// What a call waits for, and its clock.
///
/// An operation begins when the component can't continue, in the order of the times and then of the
/// starts, and the component continues when it has ended. So the component observes one order,
/// however long an operation takes, and the clock has the time of the last operation.
#[derive(Clone)]
pub(crate) struct Operations(Arc<Mutex<State>>);

struct State {
    /// The time in nanoseconds since 1970.
    now: u64,
    /// The number of operations that have been started.
    started: usize,
    /// The operations by their time and number.
    waiting: BTreeMap<(u64, usize), Operation>,
}

/// It returns `None` if the call has to begin again.
type Operation = Pin<Box<dyn Future<Output = Option<()>> + Send>>;

impl Operations {
    pub(crate) fn new(now: u64) -> Self {
        Self(Arc::new(Mutex::new(State { now, started: 0, waiting: BTreeMap::new() })))
    }

    /// Returns the time in nanoseconds since 1970.
    pub(crate) fn time(&self) -> u64 {
        self.state().now
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts an operation, whose end has the time `time`, or [`NOW`].
    pub(crate) fn start<T: Send + 'static, F: Future<Output = Option<T>> + Send + 'static>(
        &self,
        time: u64,
        operation: F,
    ) -> impl Future<Output = T> + Send + use<T, F> {
        let (to, from) = oneshot::channel();
        let operation = async move { operation.await.map(|value| drop(to.send(value))) };
        let mut state = self.state();
        let key = (time.max(state.now), state.started);
        state.started += 1;
        state.waiting.insert(key, Box::pin(operation));
        async move { from.await.expect("a call does not continue after an operation without a value") }
    }

    // r[app.repeatable]
    /// Runs a call to its end, or returns `None` if it has to begin again.
    pub(crate) async fn run<T>(&self, call: impl Future<Output = Result<T>>) -> Option<Result<T>> {
        // With a budget, tokio could suspend a call that can continue.
        let mut call = pin!(unconstrained(call));
        let woken = Arc::new(Woken(AtomicBool::new(false)));
        let waker = Waker::from(Arc::clone(&woken));
        loop {
            woken.0.store(false, Ordering::Relaxed);
            let result = call.as_mut().poll(&mut Context::from_waker(&waker));
            if let Poll::Ready(result) = result {
                return Some(result);
            }
            // The component yields when it has computed for a while.
            if woken.0.load(Ordering::Relaxed) {
                yield_now().await;
                continue;
            }
            let next = self.state().waiting.pop_first();
            let Some(((time, _), operation)) = next else {
                return Some(Err(format_err!("the call waits for nothing that can happen")));
            };
            operation.await?;
            self.state().now = time;
        }
    }
}

struct Woken(AtomicBool);

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl HostWallClock for Operations {
    fn resolution(&self) -> Duration {
        Duration::from_millis(1)
    }

    fn now(&self) -> Duration {
        Duration::from_nanos(self.time())
    }
}

impl HostMonotonicClock for Operations {
    fn resolution(&self) -> u64 {
        1_000_000
    }

    fn now(&self) -> u64 {
        self.time()
    }
}
