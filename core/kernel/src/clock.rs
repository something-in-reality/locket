//! The kernel's one clock, which its instances read as `wasi:clocks`. Its monotonic time is
//! tokio's, on which wasmtime-wasi's timers wait as well, so reading the time and waiting for it
//! agree where a test pauses it.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::time::Instant;
use wasmtime_wasi::{HostMonotonicClock, HostWallClock, WasiCtxBuilder};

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
    pub(crate) fn new(wall: impl HostWallClock + Sync + 'static) -> Clock {
        Clock {
            start: Instant::now(),
            wall: Arc::new(wall),
        }
    }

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
