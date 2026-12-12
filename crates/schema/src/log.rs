//! What the log holds, is asked to append, and yields: a [`Record`] at an [`Offset`]; a [`Put`],
//! conditional on [`When`], and the [`Conflict`] of one whose condition does not hold; and an
//! [`Item`] of a subscription from a [`Start`], which a [`Table`] folds.
//!
//! [`Log`] is the log's two verbs, `append` and `subscribe`, as one principal reaches it: the
//! crate `log` implements it in a kernel, and the crate `locket` through `locket:log` in a
//! component. Over it, a [`Topic`] is one of locket's topics read and written as its event's
//! type; a [`Subscription`] is the topic as it stands and then as it changes, which a [`Table`]
//! folds; and [`Followed`] is a subscription with the table it folds.
//!
//! An event of one of locket's topics is put by [`Put::set`], [`Put::publish`] and
//! [`Put::delete`], and read back as its type by [`Record::decode`].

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

/// The log's two verbs, as one principal reaches it: every append is its author's, every read
/// admitted by its author's grants.
///
/// An append answers once and classes its failure. Every read waits for the log and resumes
/// itself: a subscription, and a key's newest event, its fold to the first bookmark; it fails
/// only where the log refuses it for good. A caller that needs a deadline states it at its call.
pub trait Log {
    /// Why the log did not do what it was asked.
    type Error: From<Error>;

    /// The items of a subscription a `log` host admitted: the events the topic holds, a
    /// bookmark, then each batch appended and its bookmark. Across the loss of a `log` host the
    /// subscription is resumed after the last item yielded, with no item repeated. It ends after
    /// the first failure that does not pass, which it yields.
    type Items: Stream<Item = Result<Item, Self::Error>> + Unpin;

    /// Appends `puts`, every one or none, at consecutive offsets, and returns the first; or the
    /// conflict of the first put whose condition does not hold.
    fn append(
        &self,
        puts: Vec<Put>,
    ) -> impl Future<Output = Result<Result<Offset, Conflict>, Self::Error>>;

    /// Subscribes to `topic`, or to its key `key` alone, from `start`, and returns its items once
    /// a `log` host admits it, waiting while none answers.
    fn subscribe(
        &self,
        topic: &TopicName,
        key: Option<&str>,
        start: Start,
    ) -> impl Future<Output = Result<Self::Items, Self::Error>>;

    /// Reports `error`, an event of `topic` before `end` whose value is not its topic's type,
    /// which a [`Table`] folded as no value.
    fn undecodable(topic: &TopicName, end: Offset, error: &postcard::Error);
}

/// Why a [`Topic`] or a [`Subscription`] failed on its own side of the [`Log`].
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The subscription has ended: it yielded the failure that ended it.
    #[error("the subscription has ended")]
    Ended,
    /// An append that stated no condition was answered with a conflict.
    #[error("an unconditional append conflicted")]
    Conflict(Conflict),
    /// An event's value is not postcard of its topic's type.
    #[error("an event is not its topic's type")]
    Decode(#[source] postcard::Error),
}

impl Transient for Error {
    /// Nothing the typed topic refuses passes.
    fn is_transient(&self) -> bool {
        false
    }
}

/// A position in the log: one sequence across every topic, from zero. A topic's offsets
/// therefore have gaps.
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum When {
    /// The key holds no event, or its newest removes it.
    Absent,
    /// The key's newest event is at this offset.
    At(Offset),
}

/// Why a batch was not appended: one put's condition did not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Conflict {
    /// The put, by its place in the batch.
    pub index: u32,
    /// The offset of its key's newest event; `None` where the key holds none.
    pub newest: Option<Offset>,
}

/// The events a subscription begins with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Schema)]
pub enum Start {
    /// Every event the topic holds, then every event appended, in order.
    All,
    /// The newest event of each key the topic holds, in order, then each event appended, less
    /// any that a newer event of its key, read in the same batch, replaces.
    Newest,
}

/// What a subscription yields, an event's value a `V`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Item<V = Vec<u8>> {
    /// An event of the topic.
    Event(Record<V>),
    /// Every event of the subscription before this offset has been yielded. One follows the
    /// events the topic held when the subscription was admitted, and one each batch read after;
    /// each is at or above the one before.
    Bookmark(Offset),
}

/// A topic folded to the newest event of each key, each value a `V`: what a subscription's
/// items leave, applied in order.
///
/// A removal unbinds its key. A value that is no `V` binds its key to no value and keeps its
/// offset, so the fold is a function of the topic alone.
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
    /// Returns the newest event of `key`, where it binds a value.
    pub fn get(&self, key: &str) -> Option<&Record<V>> {
        self.newest.get(key).filter(|event| event.value.is_some())
    }

    /// Returns each key that binds a value and its newest event, in the keys' order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Record<V>)> {
        let bound = self.newest.iter();
        let bound = bound.filter(|(_, event)| event.value.is_some());
        bound.map(|(key, event)| (key.as_str(), event))
    }

    /// Returns what a put of `key` requires for the key to be as the table holds it: its newest
    /// event at the offset folded, or absent where the table holds none.
    pub fn when(&self, key: &str) -> When {
        let newest = self.newest.get(key);
        newest.map_or(When::Absent, |event| When::At(event.offset))
    }

    /// Returns the offset every item folded is before: the one after the last event, or the
    /// last bookmark's.
    pub fn end(&self) -> Offset {
        self.end
    }

    /// Returns whether a bookmark is folded: the table has held its topic as it stood.
    pub fn caught_up(&self) -> bool {
        self.caught_up
    }
}

impl<V: DeserializeOwned> Table<V> {
    /// Folds `item` in, and returns whether it is a bookmark: the table then holds its topic as
    /// it stood before the bookmark's offset.
    ///
    /// # Errors
    ///
    /// Returns postcard's error where the item is an event whose value is not postcard of a
    /// `V`. The event is folded: its key is bound to no value.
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

    /// Returns the event of `host`'s status at `offset`: `value`, or its removal.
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

    // A `log` host keeps each put in its Raft log and each record in its store, and sends both
    // to the other hosts.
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
