//! [`Clock`]: the kernel's single clock, which it provides to every instance as `wasi:clocks`
//! and passes to each native component.
//!
//! The monotonic clock is tokio's time, measured from when the kernel starts. Every timer in the
//! kernel waits on this time, including a guest's `wait-for` and `wait-until`, because
//! `wasmtime-wasi` sleeps on tokio's timer. Reading the time and waiting for it therefore use the
//! same source, which is paused in tests. The wall clock is the one passed to the kernel, which on
//! a host is the system's wall clock ([`SystemWall`]).

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::time::Instant;
use wasmtime_wasi::{HostMonotonicClock, HostWallClock, WasiCtxBuilder};

/// The kernel's clock: tokio's time as the monotonic clock, and a wall clock passed to it.
#[derive(Clone)]
pub(crate) struct Clock {
    start: Instant,
    wall: Arc<dyn HostWallClock + Sync>,
}

impl fmt::Debug for Clock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Clock")
            .field("start", &self.start)
            .finish_non_exhaustive()
    }
}

impl Clock {
    /// Returns a clock with `wall` as its wall clock and a monotonic clock that starts now.
    pub(crate) fn new(wall: impl HostWallClock + Sync + 'static) -> Clock {
        Clock {
            start: Instant::now(),
            wall: Arc::new(wall),
        }
    }

    /// Sets the clock as both the wall clock and the monotonic clock of `wasi`.
    pub(crate) fn give(&self, wasi: &mut WasiCtxBuilder) {
        wasi.wall_clock(self.clone());
        wasi.monotonic_clock(self.clone());
    }
}

impl HostWallClock for Clock {
    fn resolution(&self) -> Duration {
        self.wall.resolution()
    }

    fn now(&self) -> Duration {
        self.wall.now()
    }
}

impl HostMonotonicClock for Clock {
    fn resolution(&self) -> u64 {
        1
    }

    fn now(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }
}

/// The system's wall clock.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SystemWall;

impl HostWallClock for SystemWall {
    fn resolution(&self) -> Duration {
        Duration::from_nanos(1)
    }

    fn now(&self) -> Duration {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
    }
}
