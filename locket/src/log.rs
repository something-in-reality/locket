//! The log's own topics: each consumer's position, and the events consumers passed over.
//!
//! `log` hands each event of a topic once to the one component that consumes it, through the
//! component's export `locket:messaging/incoming-handler`, and keeps how far it has handed them
//! as a [`Position`]. An event whose handler keeps failing is recorded as a [`DeadLetter`] and
//! passed over.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::Event;

/// The offset of the newest event a consumer has handled of a topic. `log` publishes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Position {
    /// The consumer: the component's name.
    pub consumer: String,
    /// The topic.
    pub topic: String,
    /// The offset of the newest event the consumer has handled.
    pub offset: u64,
}

impl Event for Position {
    const TOPIC: &'static str = "locket:position@1";
    type Key = String;

    /// Returns the consumer and the topic, separated by a space.
    fn key(&self) -> String {
        format!("{} {}", self.consumer, self.topic)
    }
}

/// An event a consumer's handler kept failing, which `log` passed over. `log` publishes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct DeadLetter {
    /// The consumer: the component's name.
    pub consumer: String,
    /// The topic of the event.
    pub topic: String,
    /// The offset of the event.
    pub offset: u64,
    /// Why the handler failed, the last time.
    pub reason: String,
}

impl Event for DeadLetter {
    const TOPIC: &'static str = "locket:dead-letter@1";
    type Key = String;

    /// Returns the consumer, the topic and the offset, separated by spaces.
    fn key(&self) -> String {
        format!("{} {} {}", self.consumer, self.topic, self.offset)
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schemas() {
        expect![[r#"
            Position 8db4973641a04c57
            DeadLetter 4c36653779489c8b
        "#]].assert_eq(&schemas!(Position, DeadLetter));
    }
}
