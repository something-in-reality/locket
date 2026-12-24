//! A topic of the database, typed by its event.

use std::fmt;
use std::marker::PhantomData;

use serde::de::DeserializeOwned;

use super::{Conflict, Database, Error, Expected, Page, Position, Put, Record, Start, Table};
use crate::{Event, Result, TopicName};

/// The topic of `E`, read and written as `E`s through `D`.
pub struct Topic<E, D> {
    database: D,
    event: PhantomData<fn() -> E>,
}

impl<E: Event, D: fmt::Debug> fmt::Debug for Topic<E, D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Topic")
            .field("topic", &E::TOPIC)
            .field("database", &self.database)
            .finish()
    }
}

impl<E, D: Clone> Clone for Topic<E, D> {
    fn clone(&self) -> Self {
        Topic::from(self.database.clone())
    }
}

impl<E, D: Copy> Copy for Topic<E, D> {}

impl<E, D: Default> Default for Topic<E, D> {
    fn default() -> Self {
        Topic::from(D::default())
    }
}

impl<E, D> From<D> for Topic<E, D> {
    fn from(database: D) -> Self {
        Topic {
            database,
            event: PhantomData,
        }
    }
}

impl<E, D: Default> Topic<E, D> {
    #[must_use]
    pub fn new() -> Topic<E, D> {
        Topic::default()
    }
}

impl<E: Event, D: Database> Topic<E, D> {
    /// Returns the newest event of a topic whose events have no key.
    pub async fn newest(&self) -> Result<Option<Record<E>>>
    where
        E: Event<Key = ()>,
    {
        self.read_key(None).await
    }

    /// Returns the newest event of `key`, if it has a value.
    pub async fn get(&self, key: &E::Key) -> Result<Option<Record<E>>>
    where
        E::Key: fmt::Display,
    {
        self.read_key(Some(&key.to_string())).await
    }

    /// Publishes `event` as the newest of its key.
    pub async fn set(&self, event: &E) -> Result<Position>
    where
        E::Key: fmt::Display,
    {
        self.put(Put::set(event)).await
    }

    /// Publishes `event` as the newest of its key, if the key is as `expected`
    /// ([`Table::expected`]).
    pub async fn update(
        &self,
        event: &E,
        expected: Expected,
    ) -> Result<std::result::Result<Position, Conflict>>
    where
        E::Key: fmt::Display,
    {
        let put = Put::set(event).expected(expected);
        self.database.append(&E::TOPIC, vec![put], None).await
    }

    /// Publishes `event`, which has no key.
    pub async fn publish(&self, event: &E) -> Result<Position>
    where
        E: Event<Key = ()>,
    {
        self.put(Put::publish(event)).await
    }

    /// Publishes the removal of `key`.
    pub async fn delete(&self, key: &E::Key) -> Result<Position>
    where
        E::Key: fmt::Display,
    {
        self.put(Put::delete::<E>(key)).await
    }

    /// Returns the bytes of the file of the event at `position`, from the byte `start`. From 0 they
    /// are verified as they are read.
    pub async fn file(&self, position: Position, start: u64) -> Result<D::Contents> {
        self.database.file(&E::TOPIC, position, start).await
    }

    pub fn pages(&self, start: Start) -> Pages<D> {
        Pages::new(self.database.clone(), E::TOPIC, None, start)
    }

    /// Returns the topic folded to its current state, to be kept up to date.
    pub async fn follow(&self) -> Result<Followed<E, D>> {
        Followed::fold(self.database.clone(), E::TOPIC, None).await
    }

    /// Returns one key of the topic folded to its current state, to be kept up to date.
    pub async fn follow_key(&self, key: &E::Key) -> Result<Followed<E, D>>
    where
        E::Key: fmt::Display,
    {
        Followed::fold(self.database.clone(), E::TOPIC, Some(key.to_string())).await
    }

    async fn put(&self, put: Put<D::Contents>) -> Result<Position> {
        let appended = self.database.append(&E::TOPIC, vec![put], None).await?;
        appended.map_err(|conflict| Error::Conflict(conflict).into())
    }

    async fn read_key(&self, key: Option<&str>) -> Result<Option<Record<E>>> {
        let mut page = self.database.next(&E::TOPIC, key, Start::Newest).await?;
        let newest = page.events.pop().map(Record::decode::<E>).transpose();
        Ok(newest.map_err(Error::Decode)?)
    }
}

/// The pages of a topic, or of one of its keys, in order: no event is missed, and none is read
/// twice.
pub struct Pages<D> {
    database: D,
    topic: TopicName,
    key: Option<String>,
    start: Start,
}

impl<D> fmt::Debug for Pages<D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pages")
            .field("topic", &self.topic)
            .field("key", &self.key)
            .field("start", &self.start)
            .finish_non_exhaustive()
    }
}

impl<D: Database> Pages<D> {
    pub fn new(database: D, topic: TopicName, key: Option<String>, start: Start) -> Pages<D> {
        Pages {
            database,
            topic,
            key,
            start,
        }
    }

    /// Has the next page be the first from `start` again.
    pub fn begin(&mut self, start: Start) {
        self.start = start;
    }

    pub async fn next(&mut self) -> Result<Page> {
        let read = (self.database).next(&self.topic, self.key.as_deref(), self.start);
        let page = read.await?;
        self.start = Start::After(page.next);
        Ok(page)
    }

    /// Returns each event up to the last page.
    pub async fn held(&mut self) -> Result<Vec<Record>> {
        let mut events = Vec::new();
        loop {
            let page = self.next().await?;
            events.extend(page.events);
            if page.last {
                return Ok(events);
            }
        }
    }
}

/// A topic, or one of its keys, folded to a [`Table`] and kept up to date.
pub struct Followed<V, D> {
    pages: Pages<D>,
    table: Table<V>,
    /// The table that is folded from the start, until it is complete.
    fresh: Option<Table<V>>,
    /// Whether an event was folded since [`Followed::changed`] last returned.
    unseen: bool,
}

impl<V, D> fmt::Debug for Followed<V, D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Followed")
            .field("pages", &self.pages)
            .field("position", &self.table.position())
            .finish_non_exhaustive()
    }
}

impl<V: DeserializeOwned, D: Database> Followed<V, D> {
    async fn fold(database: D, topic: TopicName, key: Option<String>) -> Result<Followed<V, D>> {
        let mut followed = Followed {
            pages: Pages::new(database, topic, key, Start::Newest),
            table: Table::default(),
            fresh: Some(Table::default()),
            unseen: false,
        };
        while followed.fresh.is_some() {
            followed.turn().await?;
        }
        Ok(followed)
    }

    pub fn table(&self) -> &Table<V> {
        &self.table
    }

    /// Folds pages until the table has changed.
    pub async fn changed(&mut self) -> Result<()> {
        while !self.turn().await? {}
        Ok(())
    }

    /// Folds pages until the table's position is at or past `position`.
    pub async fn reach(&mut self, position: Position) -> Result<()> {
        while self.table.position() < position {
            self.turn().await?;
        }
        Ok(())
    }

    async fn turn(&mut self) -> Result<bool> {
        let page = match self.pages.next().await {
            Err(crate::Error::Reject(_)) if self.fresh.is_none() => {
                self.pages.begin(Start::Newest);
                self.fresh = Some(Table::default());
                return Ok(false);
            }
            page => page?,
        };
        let last = page.last;
        self.unseen |= !page.events.is_empty();
        let topic = &self.pages.topic;
        let table = self.fresh.as_mut().unwrap_or(&mut self.table);
        table.fold(page, |position, error| {
            D::undecodable(topic, position, error);
        });
        if !last {
            return Ok(false);
        }
        if let Some(fresh) = self.fresh.take() {
            self.table = fresh;
            self.unseen = true;
        }
        Ok(std::mem::take(&mut self.unseen))
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::sync::{Arc, Mutex};
    use std::task::Poll;

    use futures::FutureExt as _;
    use futures::executor::block_on;

    use super::*;
    use crate::declaration::Declaration;
    use crate::kernel::Status;
    use crate::test::{CLOUD, VM, status, user};

    #[derive(Debug, Clone, Default)]
    struct Memory {
        events: Arc<Mutex<Vec<Record>>>,
    }

    impl Memory {
        fn page(&self, key: Option<&str>, start: Start) -> Option<Result<Page>> {
            let events = self.events.lock().expect("unpoisoned");
            let end = events.last().map_or(Position::ZERO, |event| event.position);
            let after = match start {
                Start::After(after) if after > end => {
                    return Some(Err(crate::Error::Reject("no such position".to_owned())));
                }
                Start::After(after) => after,
                Start::All | Start::Newest => Position::ZERO,
            };
            let mut left = (events.iter()).filter(|event| {
                event.position > after && key.is_none_or(|key| event.key.as_deref() == Some(key))
            });
            let event = left.next().cloned();
            if event.is_none() && matches!(start, Start::After(_)) {
                return None;
            }
            let last = left.next().is_none();
            let next = (event.as_ref().filter(|_| !last)).map_or(end, |event| event.position);
            Some(Ok(Page {
                events: event.into_iter().collect(),
                next,
                last,
            }))
        }
    }

    impl Database for Memory {
        type Contents = ();

        async fn append(
            &self,
            _: &TopicName,
            puts: Vec<Put<()>>,
            cause: Option<Position>,
        ) -> Result<std::result::Result<Position, Conflict>> {
            let mut events = self.events.lock().expect("unpoisoned");
            let end = |events: &Vec<Record>| {
                Position::from(u64::try_from(events.len()).expect("few")).next()
            };
            let first = end(&events);
            for put in puts {
                let position = end(&events);
                events.push(Record {
                    position,
                    key: put.key,
                    value: put.value,
                    file: None,
                    by: user(),
                    time: 0,
                    cause,
                });
            }
            Ok(Ok(first))
        }

        async fn next(&self, _: &TopicName, key: Option<&str>, start: Start) -> Result<Page> {
            futures::future::poll_fn(|_| self.page(key, start).map_or(Poll::Pending, Poll::Ready))
                .await
        }

        async fn file(&self, _: &TopicName, _: Position, _: u64) -> Result<()> {
            Ok(())
        }

        fn undecodable(_: &TopicName, _: Position, _: &postcard::Error) {}
    }

    fn keys(followed: &Followed<Status, Memory>) -> Vec<Option<&str>> {
        followed.table().iter().map(|(key, _)| key).collect()
    }

    #[test]
    fn a_topic_reads_back_each_keys_newest_event_as_its_type() {
        let declaration = Declaration::default();
        let topic = Topic::<Status, Memory>::new();
        let (cloud, vm) = (status(&declaration, &CLOUD), status(&declaration, &VM));
        block_on(async {
            topic.set(&cloud).await.expect("appended");
            let position = topic.set(&vm).await.expect("appended");
            let read = topic.get(&VM).await.expect("read");
            let read = read.map(|event| (event.position, event.value));
            assert_eq!(read, Some((position, Some(vm))));
        });
    }

    #[test]
    fn a_value_of_another_type_is_refused_by_a_read() {
        let topic = Topic::<Status, Memory>::new();
        block_on(async {
            let put = Put {
                key: Some(CLOUD.to_string()),
                value: Some(vec![0xff]),
                file: None,
                expected: None,
            };
            let appended = topic.database.append(&Status::TOPIC, vec![put], None).await;
            let appended = appended.expect("appended");
            appended.expect("unconditional");
            assert_matches!(topic.get(&CLOUD).await, Err(crate::Error::Reject(_)));
        });
    }

    #[test]
    fn a_followed_topic_begins_with_every_event_stored_and_reaches_each_one_after() {
        let declaration = Declaration::default();
        let topic = Topic::<Status, Memory>::new();
        let (cloud, vm) = (status(&declaration, &CLOUD), status(&declaration, &VM));
        block_on(async {
            topic.set(&cloud).await.expect("appended");
            topic.set(&vm).await.expect("appended");
            let mut followed = topic.follow().await.expect("folded");
            assert_eq!(keys(&followed), [Some("cloud"), Some("vm")]);
            assert!(followed.changed().now_or_never().is_none(), "nothing new");
            let removed = topic.delete(&CLOUD).await.expect("appended");
            followed.reach(removed).await.expect("folded");
            assert_eq!(keys(&followed), [Some("vm")]);
        });
    }

    #[test]
    fn a_followed_topic_is_folded_again_where_the_database_lacks_its_position() {
        let declaration = Declaration::default();
        let (cloud, vm) = (status(&declaration, &CLOUD), status(&declaration, &VM));
        let topic = Topic::<Status, Memory>::new();
        block_on(async {
            for _ in 0..3 {
                topic.set(&cloud).await.expect("appended");
            }
            let mut followed = topic.follow().await.expect("folded");
            topic.database.events.lock().expect("unpoisoned").clear();
            topic.set(&vm).await.expect("appended");
            followed.changed().await.expect("folded again");
            assert_eq!(keys(&followed), [Some("vm")]);
        });
    }

    #[test]
    fn a_read_dropped_before_its_page_comes_loses_no_event() {
        let declaration = Declaration::default();
        let topic = Topic::<Status, Memory>::new();
        let mut pages = topic.pages(Start::After(Position::ZERO));
        assert!(pages.next().now_or_never().is_none(), "no event is read");
        block_on(async {
            for host in [&CLOUD, &VM] {
                let status = status(&declaration, host);
                topic.set(&status).await.expect("appended");
            }
            let read = pages.held().await.expect("read").into_iter();
            let positions: Vec<u64> = read.map(|event| event.position.into()).collect();
            assert_eq!(positions, [1, 2]);
        });
    }
}
