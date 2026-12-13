//! A constant `TopicName` that is not a valid package name: its evaluation fails.
const TOPIC: schema::TopicName = schema::TopicName::from_static("locket:Status");

fn main() {
    let _ = TOPIC;
}
