//! A locket's id dialled as an endpoint: a host's id alone converts into an endpoint id.
use identity::{EndpointId, Id, Locket};

fn dial(locket: Id<Locket>) -> EndpointId {
    locket.into()
}

fn main() {}
