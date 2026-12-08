//! A constant `Topic` that is no package's name: its evaluation fails.
const TOPIC: locket::Topic = locket::Topic::from_static("locket:Status");

fn main() {
    let _ = TOPIC;
}
