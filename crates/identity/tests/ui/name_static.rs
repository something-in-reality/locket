//! A constant `Name` that is not a DNS label: its evaluation fails.
const NAME: identity::Name = identity::Name::from_static("Dev_3");

fn main() {
    let _ = NAME;
}
