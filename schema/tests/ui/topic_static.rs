//! A constant `Topic` that is no package's name: its evaluation fails.
const TOPIC: schema::Topic = schema::Topic::from_static("locket:Status");

fn main() {
    let _ = TOPIC;
}
