//! `Roles` that skip naming each host once: the fields are private, and `Roles::new` refuses a
//! builder named twice.
use std::collections::BTreeSet;

fn main() {
    let server: identity::Name = "server".parse().unwrap();
    let _ = protocol::Roles {
        log: server.clone(),
        object: BTreeSet::new(),
        builder: vec![server.clone(), server],
    };
}
