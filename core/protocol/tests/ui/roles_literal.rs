//! `Roles` that skip naming each host once: the fields are private, and `Roles::new` refuses a
//! builder named twice.
fn main() {
    let server: identity::Name = "server".parse().unwrap();
    let _ = protocol::Roles {
        store: vec![server.clone()],
        builder: vec![server.clone(), server],
    };
}
