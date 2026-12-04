//! `Roles` that skip naming each host once: the fields are private, and `Roles::new` refuses a
//! store host named twice.
fn main() {
    let server: identity::Name = "server".parse().unwrap();
    let _ = control::Roles {
        store: vec![server.clone(), server],
    };
}
