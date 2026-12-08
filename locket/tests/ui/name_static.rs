//! A constant `Name` that is no DNS label: its evaluation fails.
const NAME: locket::Name = locket::Name::from_static("Dev_3");

fn main() {
    let _ = NAME;
}
