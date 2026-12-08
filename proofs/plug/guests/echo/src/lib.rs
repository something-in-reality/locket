//! `echo`: answers `proof:echo@1` with what it was asked and who asked, once the request's hold
//! passes; its `run` counts the times it wakes.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use locket::{Caller, Refusal};
use types::{Echo, Echoed};
use wasip3::clocks::monotonic_clock;

locket::component! {
    "proof:echo/answer" => answer,
    "wasi:cli/run" => run,
}

/// The requests the instance holds now.
static HELD: AtomicU32 = AtomicU32::new(0);
/// The most requests the instance has held at once.
static PEAK: AtomicU32 = AtomicU32::new(0);
/// The requests the instance has answered.
static SERVED: AtomicU64 = AtomicU64::new(0);
/// The times `run` has woken.
static TICKS: AtomicU64 = AtomicU64::new(0);

/// The wait between `run`'s wakes, in nanoseconds.
const TICK: u64 = 10_000_000;

async fn answer(caller: Caller, echo: Echo) -> Result<Echoed, Refusal> {
    if echo.text == Echo::TRAP {
        panic!("asked to trap");
    }
    let held = HELD.fetch_add(1, Ordering::Relaxed) + 1;
    PEAK.fetch_max(held, Ordering::Relaxed);
    monotonic_clock::wait_for(u64::from(echo.hold_ms) * 1_000_000).await;
    HELD.fetch_sub(1, Ordering::Relaxed);
    Ok(Echoed {
        text: echo.text,
        caller: caller.into(),
        peak: PEAK.load(Ordering::Relaxed),
        served: SERVED.fetch_add(1, Ordering::Relaxed) + 1,
        ticks: TICKS.load(Ordering::Relaxed),
    })
}

async fn run() -> Result<(), ()> {
    loop {
        monotonic_clock::wait_for(TICK).await;
        TICKS.fetch_add(1, Ordering::Relaxed);
    }
}
