//! A `Deploy` whose result names a system: a build's result is the system's closure.
fn deploy(
    host: identity::Id<identity::Host>,
    declaration: log::Offset,
    system: nix::System,
) -> protocol::Deploy {
    protocol::Deploy {
        host,
        declaration,
        result: Ok(system),
    }
}

fn main() {}
