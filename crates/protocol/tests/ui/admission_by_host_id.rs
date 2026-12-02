//! A host's id where a locket's is wanted: admission by a host's id.
use identity::{Root, Seed};

fn main() {
    let locket = Seed::<Root>::generate().child(&"dev".parse().unwrap());
    let host = locket.child(&"dev-3".parse().unwrap());
    let _ = protocol::admission::Admission::new(host.id());
}
