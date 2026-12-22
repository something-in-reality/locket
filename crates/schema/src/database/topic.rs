//! [`Topic`], [`Pages`] and [`Followed`]: a topic of the database, typed by its event, on top of any
//! [`Database`].

use std::fmt;
use std::marker::PhantomData;

use futures::future::BoxFuture;
use serde::de::DeserializeOwned;

use super::{Conflict, Database, Error, Expected, Page, Position, Put, Record, Start, Table};
use crate::{Event, Result, TopicName};

/// The topic of `E`, accessed through `D`, with its events read and written as `E`s.
///
/// The caller is connected to the database for each topic it reads and each it writes; any other
/// operation is refused.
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
    /// Returns the topic of `E`, accessed through `database`.
    fn from(database: D) -> Self {
        Topic {
            database,
            event: PhantomData,
        }
    }
}

impl<E, D: Default> Topic<E, D> {
    /// Returns the topic of `E`, accessed through the default value of `D`.
    #[must_use]
    pub fn new() -> Topic<E, D> {
        Topic::default()
    }
}

impl<E: Event, D: Database> Topic<E, D> {
    /// Returns the newest event without a key, if it has a value: the newest event of a topic
    /// whose events have no key.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Topic::get`].
    pub async fn newest(&self) -> Result<Option<Record<E>>>
    where
        E: Event<Key = ()>,
    {
        self.read_key(None).await
    }

    /// Returns the newest event of `key`, if it has a value. Like every read, it waits for the
    /// database.
    ///
    /// # Errors
    ///
    /// Returns the database's error if it refuses the read, and [`Error::Decode`] if the value is
    /// not a valid `E`.
    pub async fn get(&self, key: &E::Key) -> Result<Option<Record<E>>>
    where
        E::Key: fmt::Display,
    {
        self.read_key(Some(&key.to_string())).await
    }

    /// Publishes `event` as the newest event of its key, and returns its position.
    ///
    /// # Errors
    ///
    /// Returns the database's error if it refuses the append, or if it fails to answer, in which
    /// case the event may still have been appended.
    pub async fn set(&self, event: &E) -> Result<Position>
    where
        E::Key: fmt::Display,
    {
        self.put(Put::set(event)).await
    }

    /// Publishes `event` as the newest event of its key if the key has the value `expected`
    /// ([`Table::expected`]), and returns its position; otherwise returns the conflict, which holds
    /// the position of the key's newest event.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Topic::set`].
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

    /// Publishes `event` on a topic whose events have no key, and returns its position.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Topic::set`].
    pub async fn publish(&self, event: &E) -> Result<Position>
    where
        E: Event<Key = ()>,
    {
        self.put(Put::publish(event)).await
    }

    /// Publishes the removal of `key`, and returns its position.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Topic::set`].
    pub async fn delete(&self, key: &E::Key) -> Result<Position>
    where
        E::Key: fmt::Display,
    {
        self.put(Put::delete::<E>(key)).await
    }

    /// Returns the bytes of the file of the topic's event at `position`, verified as they are
    /// read.
    ///
    /// # Errors
    ///
    /// Returns the database's error if it refuses the read: where the event has no file, or the
    /// database no longer keeps it.
    pub async fn file(&self, position: Position) -> Result<D::Contents> {
        self.database.file(&E::TOPIC, position).await
    }

    /// Returns the pages of the topic from `start`.
    pub fn pages(&self, start: Start) -> Pages<D> {
        Pages::new(self.database.clone(), E::TOPIC, None, start)
    }

    /// Returns the topic folded to its current state, to be kept up to date.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Pages::next`].
    pub async fn follow(&self) -> Result<Followed<E, D>> {
        Followed::fold(self.database.clone(), E::TOPIC, None).await
    }

    /// Returns `key` of the topic folded to its current state, as [`Topic::follow`] does the
    /// whole topic.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Topic::follow`].
    pub async fn follow_key(&self, key: &E::Key) -> Result<Followed<E, D>>
    where
        E::Key: fmt::Display,
    {
        Followed::fold(self.database.clone(), E::TOPIC, Some(key.to_string())).await
    }

    /// Appends `put`, which has no condition, and returns its position.
    async fn put(&self, put: Put<D::Contents>) -> Result<Position> {
        let appended = self.database.append(&E::TOPIC, vec![put], None).await?;
        appended.map_err(|conflict| Error::Conflict(conflict).into())
    }

    /// Returns the newest event of `key`, or the newest event of the topic if `key` is `None`, if
    /// it has a value.
    async fn read_key(&self, key: Option<&str>) -> Result<Option<Record<E>>> {
        let mut page = self.database.next(&E::TOPIC, key, Start::Newest).await?;
        let newest = page.events.pop().map(Record::decode::<E>).transpose();
        Ok(newest.map_err(Error::Decode)?)
    }
}

/// The pages of a topic, or of one of its keys, in order: each begins where the one before ended,
/// so no event is missed and none is read twice.
///
/// The read of a page outlives the call that started it, so a call dropped before it returns loses
/// nothing, and the next call continues with that page.
pub struct Pages<D> {
    database: D,
    topic: TopicName,
    key: Option<String>,
    start: Start,
    reading: Option<BoxFuture<'static, Result<Page>>>,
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
    /// Returns the pages of `topic`, or only of its key `key`, from `start`, read through
    /// `database`.
    pub fn new(database: D, topic: TopicName, key: Option<String>, start: Start) -> Pages<D> {
        Pages {
            database,
            topic,
            key,
            start,
            reading: None,
        }
    }

    /// Returns the next page. After the last event of the topic, it waits for another, and returns
    /// an empty page where none comes for a minute. Cancel safe.
    ///
    /// # Errors
    ///
    /// Returns the database's error if it refuses the read, and reads the same page again when
    /// called again.
    pub async fn next(&mut self) -> Result<Page> {
        let Pages {
            database,
            topic,
            key,
            start,
            reading,
        } = self;
        let reading = reading.get_or_insert_with(|| {
            let (database, topic, key, start) =
                (database.clone(), topic.clone(), key.clone(), *start);
            Box::pin(async move { database.next(&topic, key.as_deref(), start).await })
        });
        let page = reading.await;
        self.reading = None;
        if let Ok(page) = &page {
            self.start = Start::After(page.next);
        }
        page
    }

    /// Returns each event of the pages up to the last one: from [`Start::All`] or
    /// [`Start::Newest`], what the topic holds. If dropped before it returns, the events it has
    /// read are lost.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Pages::next`].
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

/// A topic, or one of its keys, folded to its current state in a [`Table`] and kept up to date.
///
/// Where the database refuses the position the table is folded to, as after it is restored from an
/// older copy, the topic is folded again from its newest events, and the table is replaced once that
/// fold is complete.
pub struct Followed<V, D> {
    pages: Pages<D>,
    table: Table<V>,
    /// The table being folded from the start, until it is complete.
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
    /// Folds `topic`, or only its key `key`, through `database` from each key's newest value to
    /// its current state.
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

    /// Returns the table: the state of the topic at the position it is folded to.
    pub fn table(&self) -> &Table<V> {
        &self.table
    }

    /// Folds the pages up to the last one, and returns once that has changed the table. Cancel
    /// safe.
    ///
    /// # Errors
    ///
    /// Returns the database's error if it refuses the topic.
    pub async fn changed(&mut self) -> Result<()> {
        while !self.turn().await? {}
        Ok(())
    }

    /// Folds pages until the table's position is at or past `position`. If the topic, or the key
    /// that is followed, has the event at `position`, the table then holds that event or a newer
    /// one of its key.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Followed::changed`].
    pub async fn reach(&mut self, position: Position) -> Result<()> {
        while self.table.position() < position {
            self.turn().await?;
        }
        Ok(())
    }

    /// Folds the next page. Returns whether the table then holds the topic's current state, and a
    /// newer one than [`Followed::changed`] last returned with.
    async fn turn(&mut self) -> Result<bool> {
        let page = match self.pages.next().await {
            Err(crate::Error::Reject(_)) if self.fresh.is_none() => {
                self.pages.start = Start::Newest;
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
    use crate::Principal;
    use crate::kernel::Status;
    use crate::test::{CLOUD, GUEST, declaration, status};

    /// The events of one topic in memory, without files, a page for each. A read past the last
    /// waits forever, and one from a position past the last is refused. Clones share it.
    #[derive(Debug, Clone, Default)]
    struct Memory {
        events: Arc<Mutex<Vec<Record>>>,
    }

    impl Memory {
        /// Returns the page of the first event of `key` from `start`, or `None` where the read
        /// waits.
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
                    by: Principal::Operator,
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

        async fn file(&self, _: &TopicName, _: Position) -> Result<()> {
            Ok(())
        }

        fn undecodable(_: &TopicName, _: Position, _: &postcard::Error) {}
    }

    /// Returns the keys that `followed` binds.
    fn keys(followed: &Followed<Status, Memory>) -> Vec<Option<&str>> {
        followed.table().iter().map(|(key, _)| key).collect()
    }

    #[test]
    fn a_topic_reads_back_each_keys_newest_event_as_its_type() {
        let declaration = declaration();
        let topic = Topic::<Status, Memory>::new();
        let (cloud, guest) = (status(&declaration, &CLOUD), status(&declaration, &GUEST));
        block_on(async {
            topic.set(&cloud).await.expect("appended");
            let position = topic.set(&guest).await.expect("appended");
            let read = topic.get(&GUEST).await.expect("read");
            let read = read.map(|event| (event.position, event.value));
            assert_eq!(read, Some((position, Some(guest))));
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
        let declaration = declaration();
        let topic = Topic::<Status, Memory>::new();
        let (cloud, guest) = (status(&declaration, &CLOUD), status(&declaration, &GUEST));
        block_on(async {
            topic.set(&cloud).await.expect("appended");
            topic.set(&guest).await.expect("appended");
            let mut followed = topic.follow().await.expect("folded");
            assert_eq!(keys(&followed), [Some("cloud"), Some("guest")]);
            assert!(followed.changed().now_or_never().is_none(), "nothing new");
            let removed = topic.delete(&CLOUD).await.expect("appended");
            followed.reach(removed).await.expect("folded");
            assert_eq!(keys(&followed), [Some("guest")]);
        });
    }

    #[test]
    fn a_followed_topic_is_folded_again_where_the_database_lacks_its_position() {
        let declaration = declaration();
        let (cloud, guest) = (status(&declaration, &CLOUD), status(&declaration, &GUEST));
        let topic = Topic::<Status, Memory>::new();
        block_on(async {
            for _ in 0..3 {
                topic.set(&cloud).await.expect("appended");
            }
            let mut followed = topic.follow().await.expect("folded");
            topic.database.events.lock().expect("unpoisoned").clear();
            topic.set(&guest).await.expect("appended");
            followed.changed().await.expect("folded again");
            assert_eq!(keys(&followed), [Some("guest")]);
        });
    }

    #[test]
    fn a_read_dropped_before_its_page_comes_loses_no_event() {
        let declaration = declaration();
        let topic = Topic::<Status, Memory>::new();
        let mut pages = topic.pages(Start::After(Position::ZERO));
        assert!(pages.next().now_or_never().is_none(), "no event is read");
        block_on(async {
            for host in [&CLOUD, &GUEST] {
                let status = status(&declaration, host);
                topic.set(&status).await.expect("appended");
            }
            let read = pages.held().await.expect("read").into_iter();
            let positions: Vec<u64> = read.map(|event| event.position.into()).collect();
            assert_eq!(positions, [1, 2]);
        });
    }
}
