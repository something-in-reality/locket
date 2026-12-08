//! A `UserName` that skips its grammar: the tuple constructor is private.
fn main() {
    let _ = identity::UserName("root".to_owned());
}
