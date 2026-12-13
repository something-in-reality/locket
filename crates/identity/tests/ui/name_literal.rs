//! A `Name` that bypasses the DNS label grammar: the tuple constructor is private.
fn main() {
    let _ = identity::Name("Dev_3".into());
}
