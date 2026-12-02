//! The log dialled at a cluster's id: the log is dialled at its own id.
use identity::{Cluster, Id};

fn dial(endpoint: iroh::Endpoint, cluster: Id<Cluster>) -> log::Log {
    log::Log::new(endpoint, cluster)
}

fn main() {}
