//! [`Paused`]: the one clock of a simulation, of tokio's time.

use std::time::Duration;

use wasmtime_wasi::{HostMonotonicClock, HostWallClock};

/// A clock of tokio's time, which a test pauses: the wall clock is [`EPOCH`](crate::EPOCH) when
/// the simulation starts. Every kernel of a simulation reads the one clock.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Paused {
    epoch: Duration,
    start: tokio::time::Instant,
}

impl Paused {
    /// Returns the clock, its wall clock at `epoch` since the Unix epoch now.
    pub(crate) fn new(epoch: Duration) -> Paused {
        Paused {
            epoch,
            start: tokio::time::Instant::now(),
        }
    }
}

impl HostWallClock for Paused {
    fn resolution(&self) -> Duration {
        Duration::from_nanos(1)
    }

    fn now(&self) -> Duration {
        self.epoch + self.start.elapsed()
    }
}

impl HostMonotonicClock for Paused {
    fn resolution(&self) -> u64 {
        1
    }

    fn now(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }
}
