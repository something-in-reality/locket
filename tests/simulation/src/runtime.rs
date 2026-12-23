//! [`run`], the runtime a simulation runs on.

use std::io;

use tokio::runtime::{Builder, RngSeed};

/// Runs `simulation` to completion on a runtime of its own. The runtime has one thread and a paused
/// clock, and draws its randomness from `seed`, including the order in which it wakes a channel's
/// receivers and the branch `select!` polls first.
///
/// # Errors
///
/// Returns the error of a runtime that is not created.
///
/// # Panics
///
/// Panics on a thread that already runs a runtime.
pub fn run<T>(seed: u64, simulation: impl Future<Output = T>) -> io::Result<T> {
    let runtime = Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .rng_seed(RngSeed::from_bytes(&seed.to_le_bytes()))
        .build()?;
    Ok(runtime.block_on(simulation))
}
