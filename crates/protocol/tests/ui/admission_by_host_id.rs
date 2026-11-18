//! A host's id where a cluster's is wanted: admission by a host's id.
use identity::{Root, Seed};

fn main() {
    let cluster = Seed::<Root>::generate().child(&"dev".parse().unwrap());
    let host = cluster.child(&"dev-3".parse().unwrap());
    let _ = protocol::admission::Admission::new(host.id());
}
