//! [`SystemClock`], the host's time, and [`Clock`]: the clock a kernel is given, as it hands each
//! instance's WASI a copy.

use std::time::{Duration, Instant, SystemTime};

use wasmtime_wasi::{HostMonotonicClock, HostWallClock, WasiCtxBuilder};

/// The host's clocks: its wall clock, and a monotonic clock beginning when it is made.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SystemClock {
    start: Instant,
}

impl SystemClock {
    /// Returns the host's clocks, the monotonic one beginning now.
    #[must_use]
    pub(crate) fn new() -> SystemClock {
        SystemClock {
            start: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> SystemClock {
        SystemClock::new()
    }
}

impl HostWallClock for SystemClock {
    fn resolution(&self) -> Duration {
        Duration::from_nanos(1)
    }

    fn now(&self) -> Duration {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
    }
}

impl HostMonotonicClock for SystemClock {
    fn resolution(&self) -> u64 {
        1
    }

    fn now(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }
}

/// A clock of both kinds, as a kernel holds the one it is given.
pub(crate) trait Clock: Send + Sync + 'static {
    /// Hands `wasi` a copy of the clock, as its wall clock and its monotonic clock.
    fn give(&self, wasi: &mut WasiCtxBuilder);
}

impl<C: HostWallClock + HostMonotonicClock + Clone + Sync + 'static> Clock for C {
    fn give(&self, wasi: &mut WasiCtxBuilder) {
        wasi.wall_clock(self.clone());
        wasi.monotonic_clock(self.clone());
    }
}
