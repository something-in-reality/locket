//! A `Declaration` appended from a host's log: a `belmont` process the cluster's key admits
//! writes the declaration topic.
fn writer(log: &log::Log<identity::Host>) -> log::Writer<protocol::Declaration> {
    log.writer::<protocol::Declaration>()
}

fn main() {}
