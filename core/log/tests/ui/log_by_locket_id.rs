//! The log dialled at a locket's id: the log is dialled at its store hosts' ids.
use identity::{Id, Locket};

fn dial(endpoint: net::Endpoint, locket: Id<Locket>) -> log::Log {
    log::Log::new(endpoint, locket)
}

fn main() {}
