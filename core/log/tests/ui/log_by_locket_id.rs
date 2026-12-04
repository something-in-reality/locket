//! The log dialled at a locket's id: the log is dialled at its own id.
use identity::{Id, Locket};

fn dial(endpoint: iroh::Endpoint, locket: Id<Locket>) -> log::Log {
    log::Log::new(endpoint, locket)
}

fn main() {}
