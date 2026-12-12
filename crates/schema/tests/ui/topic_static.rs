//! A constant `TopicName` that is no package's name: its evaluation fails.
const TOPIC: schema::TopicName = schema::TopicName::from_static("locket:Status");

fn main() {
    let _ = TOPIC;
}
