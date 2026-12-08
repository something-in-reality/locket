//! The log's own topics: each consumer's position, and the events consumers passed over.
//!
//! `log` hands each event of a topic once to the one component that consumes it, through the
//! component's export `locket:messaging/incoming-handler`, and keeps how far it has handed them
//! as a [`Position`]. An event whose handler keeps failing is recorded as a [`DeadLetter`] and
//! passed over.
//!
//! `log` runs on every host: a client everywhere, and the store on the store hosts. Its own
//! traffic between hosts is a [`Request`].

use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::interface::LOG;
use crate::{Error, Event, Name, Result, Topic, native};

/// A request of `log` on one host to `log` on another: the crate `log`'s own wire value, which
/// this crate does not read. Gets the crate `log`'s answer, likewise.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Request(pub Vec<u8>);

impl native::Request for Request {
    const INTERFACE: &'static str = LOG;
    const FUNCTION: &'static str = "request";
    type Response = Vec<u8>;
}

/// The offset of the newest event a consumer has handled of a topic. `log` publishes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Position {
    /// The consumer: the component's name.
    pub consumer: Name,
    /// The topic.
    pub topic: Topic,
    /// The offset of the newest event the consumer has handled.
    pub offset: u64,
}

impl Event for Position {
    const TOPIC: Topic = Topic::from_static("locket:position@1");
    type Key = PositionKey;

    fn key(&self) -> PositionKey {
        PositionKey {
            consumer: self.consumer.clone(),
            topic: self.topic.clone(),
        }
    }
}

/// The key of a [`Position`]: its consumer and its topic, written `consumer topic`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PositionKey {
    /// The consumer: the component's name.
    pub consumer: Name,
    /// The topic.
    pub topic: Topic,
}

impl fmt::Display for PositionKey {
    /// Writes the key as `consumer topic`: `resend locket:mail@1`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.consumer, self.topic)
    }
}

impl FromStr for PositionKey {
    type Err = Error;

    /// Parses the key as [`Display`](fmt::Display) writes it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the text is not a component's name and a topic.
    fn from_str(s: &str) -> Result<PositionKey> {
        let (consumer, topic) = s
            .split_once(' ')
            .ok_or_else(|| Error::Reject(format!("invalid position key `{s}`")))?;
        Ok(PositionKey {
            consumer: consumer.parse()?,
            topic: topic.parse()?,
        })
    }
}

/// An event a consumer's handler kept failing, which `log` passed over. `log` publishes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct DeadLetter {
    /// The consumer: the component's name.
    pub consumer: Name,
    /// The topic of the event.
    pub topic: Topic,
    /// The offset of the event.
    pub offset: u64,
    /// Why the handler failed, the last time.
    pub reason: String,
}

impl Event for DeadLetter {
    const TOPIC: Topic = Topic::from_static("locket:dead-letter@1");
    type Key = DeadLetterKey;

    fn key(&self) -> DeadLetterKey {
        DeadLetterKey {
            position: PositionKey {
                consumer: self.consumer.clone(),
                topic: self.topic.clone(),
            },
            offset: self.offset,
        }
    }
}

/// The key of a [`DeadLetter`]: its consumer, its topic and the event's offset, written
/// `consumer topic offset`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeadLetterKey {
    /// The consumer and the topic, as the consumer's position is keyed.
    pub position: PositionKey,
    /// The offset of the event.
    pub offset: u64,
}

impl fmt::Display for DeadLetterKey {
    /// Writes the key as `consumer topic offset`: `resend locket:mail@1 42`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.position, self.offset)
    }
}

impl FromStr for DeadLetterKey {
    type Err = Error;

    /// Parses the key as [`Display`](fmt::Display) writes it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the text is not a position's key and an offset.
    fn from_str(s: &str) -> Result<DeadLetterKey> {
        let invalid = || Error::Reject(format!("invalid dead letter key `{s}`"));
        let (position, offset) = s.rsplit_once(' ').ok_or_else(invalid)?;
        Ok(DeadLetterKey {
            position: position.parse()?,
            offset: offset.parse().map_err(|_| invalid())?,
        })
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn a_key_is_written_and_parsed() {
        let position = PositionKey {
            consumer: Name::from_static("resend"),
            topic: Topic::from_static("locket:mail@1"),
        };
        assert_eq!(position.to_string(), "resend locket:mail@1");
        assert_eq!(position.to_string().parse(), Ok(position.clone()));
        let dead = DeadLetterKey {
            position,
            offset: 42,
        };
        assert_eq!(dead.to_string(), "resend locket:mail@1 42");
        assert_eq!(dead.to_string().parse(), Ok(dead));
        for invalid in ["resend", "resend mail", "Resend locket:mail@1"] {
            assert!(invalid.parse::<PositionKey>().is_err(), "{invalid}");
        }
        for invalid in ["resend locket:mail@1", "resend locket:mail@1 x"] {
            assert!(invalid.parse::<DeadLetterKey>().is_err(), "{invalid}");
        }
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Request 44434f3d1b00a9d2
            Position 8db4973641a04c57
            DeadLetter 4c36653779489c8b
        "#]]
        .assert_eq(&schemas!(Request, Position, DeadLetter));
    }
}
