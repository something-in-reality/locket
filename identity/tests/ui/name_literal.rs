//! A `Name` that skips the DNS label grammar: the tuple constructor is private.
fn main() {
    let _ = identity::Name("Dev_3".to_owned());
}
