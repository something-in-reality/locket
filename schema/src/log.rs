//! What the log holds and is asked to append: an [`Event`] at an [`Offset`], and a [`Put`],
//! conditional on [`When`]. The log hands them to the kernel and to `blob`.
//!
//! An event of one of locket's topics is put by [`Put::set`], [`Put::publish`] and
//! [`Put::delete`], and read back as its type by [`Event::decode`].
//!
//! `log` runs on every host: a client everywhere, and the store on the store hosts. Its own
//! traffic between hosts is a [`Request`].

use std::fmt;

use postcard_schema::Schema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::interface::LOG;
use crate::{Principal, Result, Topic, native};

/// A position in the log: one sequence across every topic, from zero. A topic's offsets
/// therefore have gaps.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct Offset(u64);

impl Offset {
    /// Returns the offset after this one.
    ///
    /// # Panics
    ///
    /// Panics past 2^64 events.
    #[must_use]
    pub fn next(self) -> Offset {
        Offset(
            self.0
                .checked_add(1)
                .expect("the log holds fewer than 2^64 events"),
        )
    }
}

impl From<u64> for Offset {
    fn from(offset: u64) -> Self {
        Offset(offset)
    }
}

impl From<Offset> for u64 {
    fn from(offset: Offset) -> Self {
        offset.0
    }
}

impl fmt::Display for Offset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

/// One record of the log, its value a `V`: the bytes appended, or a topic's event decoded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event<V = Vec<u8>> {
    /// The topic it is on.
    pub topic: Topic,
    /// Its position in the log.
    pub offset: Offset,
    /// The key it is the value of: the empty key for an event published with none.
    pub key: String,
    /// The value; `None` removes the key.
    pub value: Option<V>,
    /// Who appended it, as the kernel names them.
    pub author: Principal,
    /// The log's time in milliseconds since the Unix epoch, never less than the event before.
    pub time: u64,
}

impl Event {
    /// Returns the event with its value decoded as a `V`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`](crate::Error::Reject) where the value is not postcard of a `V`.
    pub fn decode<V: DeserializeOwned>(self) -> Result<Event<V>> {
        let value = self.value.as_deref().map(crate::decode).transpose()?;
        Ok(Event {
            topic: self.topic,
            offset: self.offset,
            key: self.key,
            value,
            author: self.author,
            time: self.time,
        })
    }
}

/// One event to append.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Put {
    /// The topic to append to.
    pub topic: Topic,
    /// The key the event is the value of: the empty key for an event published with none.
    pub key: String,
    /// The value; `None` removes the key.
    pub value: Option<Vec<u8>>,
    /// What the key's newest event must be for the batch to be appended.
    pub when: Option<When>,
}

impl Put {
    /// Returns the put of `event` as its key's newest, on `E`'s topic.
    pub fn set<E: crate::Event>(event: &E) -> Put
    where
        E::Key: fmt::Display,
    {
        Put {
            topic: E::TOPIC,
            key: event.key().to_string(),
            value: Some(crate::encode(event)),
            when: None,
        }
    }

    /// Returns the put of `event` on `E`'s topic, whose events have no key: an event of the
    /// empty key.
    pub fn publish<E: crate::Event<Key = ()>>(event: &E) -> Put {
        Put {
            topic: E::TOPIC,
            key: String::new(),
            value: Some(crate::encode(event)),
            when: None,
        }
    }

    /// Returns the put of the removal of `key` on `E`'s topic.
    pub fn delete<E: crate::Event>(key: &E::Key) -> Put
    where
        E::Key: fmt::Display,
    {
        Put {
            topic: E::TOPIC,
            key: key.to_string(),
            value: None,
            when: None,
        }
    }

    /// Returns the put, appended only while `when` holds of its key's newest event.
    #[must_use]
    pub fn when(self, when: When) -> Put {
        Put {
            when: Some(when),
            ..self
        }
    }
}

/// What a conditional event requires of its key's newest event, as the log stood before its
/// batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum When {
    /// The key holds no event, or its newest removes it.
    Absent,
    /// The key's newest event is at this offset.
    At(Offset),
}

/// A request of `log` on one host to `log` on another: the crate `log`'s own wire value, which
/// this crate does not read. Gets the crate `log`'s answer, likewise.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Request(pub Vec<u8>);

impl native::Request for Request {
    const INTERFACE: &'static str = LOG;
    const FUNCTION: &'static str = "request";
    type Response = Vec<u8>;
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use expect_test::expect;

    use super::*;
    use crate::kernel::{Diagnostic, Status};
    use crate::{Event as _, Name, Placement};

    /// Returns the event `put` appends, at offset 7.
    fn appended(put: Put) -> Event {
        Event {
            topic: put.topic,
            offset: Offset::from(7),
            key: put.key,
            value: put.value,
            author: Principal::Component(Placement {
                component: Name::from_static("kernel"),
                host: Name::from_static("exeter"),
            }),
            time: 1,
        }
    }

    // A topic's event put by its key decodes as it was put, at its place in the log, and its
    // key's removal decodes as no value.
    #[test]
    fn an_event_put_by_its_key_decodes_as_it_was_put() {
        let status = Status {
            host: Name::from_static("exeter"),
            version: "1.0.0".into(),
            serial: Some(2),
            components: BTreeMap::new(),
        };
        let put = Put::set(&status).when(When::Absent);
        assert_eq!((put.key.as_str(), put.when), ("exeter", Some(When::Absent)));
        let event = appended(put).decode::<Status>().expect("a status");
        assert_eq!((event.offset, event.value), (Offset::from(7), Some(status)));
        let removal = appended(Put::delete::<Status>(&Name::from_static("exeter")));
        let removal = removal.decode::<Status>().expect("a removal");
        assert_eq!((removal.key.as_str(), removal.value), ("exeter", None));
    }

    // An event of a topic with no key is put at the empty key, and a value that is not postcard
    // of the type it is read as is refused.
    #[test]
    fn an_event_with_no_key_is_put_at_the_empty_key() {
        let line = Diagnostic {
            host: Name::from_static("exeter"),
            component: Name::from_static("log"),
            line: "started".into(),
        };
        let put = Put::publish(&line);
        assert_eq!((&put.topic, put.key.as_str()), (&Diagnostic::TOPIC, ""));
        assert!(matches!(
            appended(put).decode::<u8>(),
            Err(crate::Error::Reject(_))
        ));
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Request 44434f3d1b00a9d2
        "#]]
        .assert_eq(&schemas!(Request));
    }
}
