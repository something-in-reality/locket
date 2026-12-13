//! The values that the log stores, accepts for appending, and yields: a [`Record`] at an
//! [`Offset`]; a [`Put`], conditional on [`When`], and the [`Conflict`] of a put whose condition
//! does not hold; and an [`Item`] of a subscription from a [`Start`], which a [`Table`] folds.
//!
//! [`Log`] is the log's two operations, `append` and `subscribe`, as seen by one principal: the
//! crate `log` implements it in a kernel, and the crate `locket` implements it through
//! `locket:log` in a component. On top of it, a [`Topic`] is one of locket's topics, read and
//! written as its event type; a [`Subscription`] is the current state of the topic followed by
//! its changes, which a [`Table`] folds; and [`Followed`] is a subscription together with the
//! table it folds.
//!
//! An event of one of locket's topics is written with [`Put::set`], [`Put::publish`] and
//! [`Put::delete`], and read back as its type with [`Record::decode`].

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;

use futures::Stream;
use postcard_schema::Schema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{Principal, Result, TopicName, Transient};

mod topic;

pub use topic::{Followed, Subscription, Topic};

/// The log's two operations, as seen by one principal: every append is authored by that
/// principal, and every read is admitted by the principal's grants.
///
/// An append returns once and classifies its failure. Every read waits for the log and resumes
/// on its own; this applies to a subscription and to reading a key's latest event, which folds
/// the topic up to the first bookmark. A read fails only if the log rejects it permanently. A
/// caller that needs a deadline sets one on its call.
pub trait Log {
    /// The reason the log did not perform the requested operation.
    type Error: From<Error>;

    /// The items of a subscription that a `log` host admitted: the events in the topic, a
    /// bookmark, then each appended batch followed by its bookmark. If a `log` host is lost, the
    /// subscription resumes after the last yielded item, without repeating any item. It ends
    /// after the first non-transient failure, which it yields.
    type Items: Stream<Item = Result<Item, Self::Error>> + Unpin;

    /// Appends all of `puts` or none of them, at consecutive offsets, and returns the offset of
    /// the first; otherwise returns the conflict of the first put whose condition does not hold.
    fn append(
        &self,
        puts: Vec<Put>,
    ) -> impl Future<Output = Result<Result<Offset, Conflict>, Self::Error>>;

    /// Subscribes to `topic`, or only to its key `key`, from `start`, and returns the items once
    /// a `log` host admits the subscription, waiting while no host responds.
    fn subscribe(
        &self,
        topic: &TopicName,
        key: Option<&str>,
        start: Start,
    ) -> impl Future<Output = Result<Self::Items, Self::Error>>;

    /// Reports `error` for an event of `topic` before `end` whose value is not of the topic's
    /// type, and which a [`Table`] folded as no value.
    fn undecodable(topic: &TopicName, end: Offset, error: &postcard::Error);
}

/// The reason a [`Topic`] or a [`Subscription`] failed on its own side of the [`Log`].
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The subscription has ended, after yielding the failure that ended it.
    #[error("subscription ended")]
    Ended,
    /// An append without a condition received a conflict.
    #[error("unconditional append conflicted")]
    Conflict(Conflict),
    /// An event's value is not the postcard encoding of its topic's type.
    #[error("event does not match its topic's type")]
    Decode(#[source] postcard::Error),
}

impl Transient for Error {
    /// No error from the typed topic is transient.
    fn is_transient(&self) -> bool {
        false
    }
}

/// A position in the log: a single sequence across all topics, starting at zero. The offsets of
/// one topic therefore have gaps.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    Schema,
)]
pub struct Offset(u64);

impl Offset {
    /// Returns the offset after this one.
    ///
    /// # Panics
    ///
    /// Panics if the log exceeds 2^64 events.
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

/// One record of the log, with a value of type `V`: the appended bytes, or a decoded event of a
/// topic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Record<V = Vec<u8>> {
    /// The topic of the record.
    pub topic: TopicName,
    /// The position of the record in the log.
    pub offset: Offset,
    /// The key of the record: the empty key for an event published without one.
    pub key: String,
    /// The value, or `None` to remove the key.
    pub value: Option<V>,
    /// The principal that appended the record, as named by the kernel.
    pub author: Principal,
    /// The log's time in milliseconds since the Unix epoch, never less than that of the previous
    /// event.
    pub time: u64,
}

impl Record {
    /// Returns the event with its value decoded as a `V`.
    ///
    /// # Errors
    ///
    /// Returns postcard's error if the value is not the postcard encoding of a `V`.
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Put {
    /// The topic to append to.
    pub topic: TopicName,
    /// The key of the event: the empty key for an event published without one.
    pub key: String,
    /// The value, or `None` to remove the key.
    pub value: Option<Vec<u8>>,
    /// The condition that the key's latest event must meet for the batch to be appended.
    pub when: Option<When>,
}

impl Put {
    /// Returns the put of `event` as the latest event of its key, on the topic of `E`.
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

    /// Returns the put of `event` on the topic of `E`, whose events have no key, as an event of
    /// the empty key.
    pub fn publish<E: crate::Event<Key = ()>>(event: &E) -> Put {
        Put {
            topic: E::TOPIC,
            key: String::new(),
            value: Some(crate::encode(event)),
            when: None,
        }
    }

    /// Returns a put that removes `key` on the topic of `E`.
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

    /// Returns the put, to be appended only if `when` holds for its key's latest event.
    #[must_use]
    pub fn when(self, when: When) -> Put {
        Put {
            when: Some(when),
            ..self
        }
    }
}

/// The condition that a conditional event places on its key's latest event, evaluated against
/// the log before its batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum When {
    /// The key has no event, or its latest event removes it.
    Absent,
    /// The key's latest event is at this offset.
    At(Offset),
}

/// The reason a batch was not appended: the condition of one put did not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Conflict {
    /// The position of the put in the batch.
    pub index: u32,
    /// The offset of the latest event of the put's key, or `None` if the key has none.
    pub newest: Option<Offset>,
}

/// The events that a subscription starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub enum Start {
    /// Every event in the topic, then every appended event, in order.
    All,
    /// The latest event of each key in the topic, in order, then each appended event, except an
    /// event that is replaced by a newer event of its key read in the same batch.
    Newest,
}

/// An item that a subscription yields, with event values of type `V`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Item<V = Vec<u8>> {
    /// An event of the topic.
    Event(Record<V>),
    /// Every event of the subscription before this offset has been yielded. One bookmark
    /// follows the events that the topic contained when the subscription was admitted, and one
    /// follows each batch read after that; each is at or above the previous one.
    Bookmark(Offset),
}

/// A topic folded to the latest event of each key, with values of type `V`: the result of
/// applying a subscription's items in order.
///
/// A removal unbinds its key. A value that is not a valid `V` binds its key to no value and keeps
/// its offset, so the fold depends only on the topic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table<V> {
    newest: BTreeMap<String, Record<V>>,
    end: Offset,
    caught_up: bool,
}

impl<V> Default for Table<V> {
    fn default() -> Self {
        Table {
            newest: BTreeMap::new(),
            end: Offset::default(),
            caught_up: false,
        }
    }
}

impl<V> Table<V> {
    /// Returns the latest event of `key`, if it binds a value.
    pub fn get(&self, key: &str) -> Option<&Record<V>> {
        self.newest.get(key).filter(|event| event.value.is_some())
    }

    /// Returns each key that binds a value, with its latest event, in key order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Record<V>)> {
        let bound = self.newest.iter();
        let bound = bound.filter(|(_, event)| event.value.is_some());
        bound.map(|(key, event)| (key.as_str(), event))
    }

    /// Returns the condition that a put of `key` needs so that it applies only if the key is
    /// unchanged from the table: its latest event at the folded offset, or absent if the table
    /// has no event for the key.
    pub fn when(&self, key: &str) -> When {
        let newest = self.newest.get(key);
        newest.map_or(When::Absent, |event| When::At(event.offset))
    }

    /// Returns the offset that every folded item is before: the offset after the last event, or
    /// the offset of the last bookmark.
    pub fn end(&self) -> Offset {
        self.end
    }

    /// Returns whether a bookmark has been folded, meaning the table has contained the complete
    /// state of its topic at some point.
    pub fn caught_up(&self) -> bool {
        self.caught_up
    }
}

impl<V: DeserializeOwned> Table<V> {
    /// Folds `item` into the table, and returns whether it is a bookmark, in which case the
    /// table contains the state of its topic before the bookmark's offset.
    ///
    /// # Errors
    ///
    /// Returns postcard's error if the item is an event whose value is not the postcard encoding
    /// of a `V`. The event is still folded, and its key is bound to no value.
    pub fn apply(&mut self, item: Item) -> Result<bool, postcard::Error> {
        let event = match item {
            Item::Bookmark(offset) => {
                self.end = self.end.max(offset);
                self.caught_up = true;
                return Ok(true);
            }
            Item::Event(event) => event,
        };
        self.end = self.end.max(event.offset.next());
        let Some(value) = &event.value else {
            self.newest.remove(&event.key);
            return Ok(false);
        };
        let (value, defect) = match crate::decode::<V>(value) {
            Ok(value) => (Some(value), None),
            Err(defect) => (None, Some(defect)),
        };
        let folded = Record {
            topic: event.topic,
            offset: event.offset,
            key: event.key.clone(),
            value,
            author: event.author,
            time: event.time,
        };
        self.newest.insert(event.key, folded);
        defect.map_or(Ok(false), Err)
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;
    use crate::kernel::Status;
    use crate::test::{CLOUD, GUEST, declaration, status};
    use crate::{Event as _, Name};

    /// Returns the status event of `host` at `offset`, with `value`, or a removal if `value` is
    /// `None`.
    fn event(offset: u64, host: &Name, value: Option<Vec<u8>>) -> Item {
        Item::Event(Record {
            topic: Status::TOPIC,
            offset: Offset::from(offset),
            key: host.to_string(),
            value,
            author: Principal::Operator,
            time: 0,
        })
    }

    #[test]
    fn a_table_is_the_fold_of_each_keys_newest_event() {
        let declaration = declaration();
        let (cloud, guest) = (status(&declaration, &CLOUD), status(&declaration, &GUEST));
        let older = Status {
            serial: None,
            ..cloud.clone()
        };
        let items = [
            event(0, &CLOUD, Some(crate::encode(&older))),
            event(1, &GUEST, Some(crate::encode(&guest))),
            event(4, &CLOUD, Some(crate::encode(&cloud))),
            event(5, &GUEST, None),
            Item::Bookmark(Offset::from(9)),
        ];
        let mut table = Table::<Status>::default();
        let bookmarks = items.map(|item| table.apply(item).expect("a status"));
        assert_eq!(bookmarks, [false, false, false, false, true]);
        let newest = Record {
            topic: Status::TOPIC,
            offset: Offset::from(4),
            key: CLOUD.to_string(),
            value: Some(cloud),
            author: Principal::Operator,
            time: 0,
        };
        assert_eq!(
            table.iter().collect::<Vec<_>>(),
            [(CLOUD.as_str(), &newest)]
        );
        assert_eq!(table.when(CLOUD.as_str()), When::At(Offset::from(4)));
        assert_eq!(table.when(GUEST.as_str()), When::Absent);
        assert_eq!((table.end(), table.caught_up()), (Offset::from(9), true));
    }

    #[test]
    fn a_value_of_another_type_binds_its_key_to_none_and_keeps_its_offset() {
        let mut table = Table::<Status>::default();
        let status = status(&declaration(), &CLOUD);
        table
            .apply(event(0, &CLOUD, Some(crate::encode(&status))))
            .expect("a status");
        let defect = table.apply(event(3, &CLOUD, Some(vec![0xff])));
        assert!(defect.is_err());
        assert_eq!(table.get(CLOUD.as_str()), None);
        assert_eq!(table.when(CLOUD.as_str()), When::At(Offset::from(3)));
        assert_eq!(table.end(), Offset::from(4));
    }

    // A `log` host stores each put in its Raft log and each record in its store, and sends both
    // to the other hosts, so these schemas are pinned.
    #[test]
    fn schemas() {
        expect![[r#"
            Record aab08f66d94e4c8e
            Put d255bd41022ba17e
            Offset c10094b6072d260a
            When fa8671fb025175ef
            Conflict c41715d7ecd23734
            Start 676f5c1fd20b5e7c
            Item 4b49244a66d04639
        "#]]
        .assert_eq(&schemas!(Record, Put, Offset, When, Conflict, Start, Item));
    }
}
