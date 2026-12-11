//! What the log holds and is asked to append: a [`Record`] at an [`Offset`], and a [`Put`],
//! conditional on [`When`]. The log hands them to the kernel and to `object`.
//!
//! An event of one of locket's topics is put by [`Put::set`], [`Put::publish`] and
//! [`Put::delete`], and read back as its type by [`Record::decode`].
//!
//! `log` runs on every host: a client everywhere, and the store on the `log` hosts.

use std::fmt;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{Principal, Result, TopicName};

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
pub struct Record<V = Vec<u8>> {
    /// The topic it is on.
    pub topic: TopicName,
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

impl Record {
    /// Returns the event with its value decoded as a `V`.
    ///
    /// # Errors
    ///
    /// Returns postcard's error where the value is not postcard of a `V`.
    pub fn decode<V: DeserializeOwned>(self) -> Result<Record<V>, postcard::Error> {
        let value = self.value.as_deref().map(crate::decode).transpose()?;
        Ok(Record {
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
    pub topic: TopicName,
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
