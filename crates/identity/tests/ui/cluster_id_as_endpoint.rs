//! A cluster's id dialled as an endpoint: a host's id alone converts into an endpoint id.
use identity::{Cluster, EndpointId, Id};

fn dial(cluster: Id<Cluster>) -> EndpointId {
    cluster.into()
}

fn main() {}
