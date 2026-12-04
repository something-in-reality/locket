//! A `Declaration` that skips its relations: the fields are private, and `Declaration::new`
//! refuses a build of a host outside the topology or by a builder outside its roles.
use std::collections::BTreeMap;

fn declaration(topology: protocol::Topology) -> protocol::Declaration {
    protocol::Declaration {
        topology,
        builds: BTreeMap::new(),
        relay: None,
    }
}

fn main() {}
