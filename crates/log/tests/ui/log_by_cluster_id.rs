//! The log dialled at a cluster's id: the log is served by a host.
use identity::{Cluster, Id};

fn dial(endpoint: iroh::Endpoint, cluster: Id<Cluster>) -> log::Log {
    log::Log::new(endpoint, cluster)
}

fn main() {}
