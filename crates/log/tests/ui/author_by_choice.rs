//! An in-process client whose author is chosen: the author is the endpoint the client is made
//! for, as a connection's remote id is.
fn client(server: &log::server::Server, builder: identity::EndpointId) -> log::Log<identity::Host> {
    server.client(builder)
}

fn main() {}
