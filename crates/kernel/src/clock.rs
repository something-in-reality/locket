//! [`Clock`]: the kernel's one clock, which it serves every instance as `wasi:clocks` and hands
//! each native component.
//!
//! Its monotonic clock is tokio's time, from when the kernel starts: the time every timer of the
//! kernel waits on, a guest's `wait-for` and `wait-until` among them, as `wasmtime-wasi` sleeps
//! on tokio's timer; so reading the time and waiting for it are one source, paused under test.
//! Its wall clock is the one the kernel is given: the system's ([`SystemWall`]) on a host.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::time::Instant;
use wasmtime_wasi::{HostMonotonicClock, HostWallClock, WasiCtxBuilder};

/// The kernel's clock: tokio's time as its monotonic clock, and the wall clock it is given.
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
    /// Returns the clock whose wall clock is `wall`, its monotonic clock beginning now.
    pub(crate) fn new(wall: impl HostWallClock + Sync + 'static) -> Clock {
        Clock {
            start: Instant::now(),
            wall: Arc::new(wall),
        }
    }

    /// Hands `wasi` the clock, as its wall clock and its monotonic clock.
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
