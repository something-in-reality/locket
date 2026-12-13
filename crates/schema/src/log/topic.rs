//! [`Topic`], [`Subscription`] and [`Followed`]: a topic of the log, typed by its event, on top
//! of any [`Log`].

use std::fmt;
use std::marker::PhantomData;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures::{Stream, StreamExt as _};
use serde::de::DeserializeOwned;

use super::{Conflict, Error, Item, Log, Offset, Put, Record, Start, Table, When};
use crate::{Event, TopicName};

/// The topic of `E`, accessed through `L`, with its events read and written as `E`s.
///
/// The author's grant names the topic and whether the author may write it; the `log` host
/// rejects any operation that the grant does not allow.
pub struct Topic<E, L> {
    log: L,
    event: PhantomData<fn() -> E>,
}

impl<E: Event, L: fmt::Debug> fmt::Debug for Topic<E, L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Topic")
            .field("topic", &E::TOPIC)
            .field("log", &self.log)
            .finish()
    }
}

impl<E, L: Clone> Clone for Topic<E, L> {
    fn clone(&self) -> Self {
        Topic::from(self.log.clone())
    }
}

impl<E, L: Copy> Copy for Topic<E, L> {}

impl<E, L: Default> Default for Topic<E, L> {
    fn default() -> Self {
        Topic::from(L::default())
    }
}

impl<E, L> From<L> for Topic<E, L> {
    /// Returns the topic of `E`, accessed through `log`.
    fn from(log: L) -> Self {
        Topic {
            log,
            event: PhantomData,
        }
    }
}

impl<E, L: Default> Topic<E, L> {
    /// Returns the topic of `E`, accessed through the default value of the log `L`.
    #[must_use]
    pub fn new() -> Topic<E, L> {
        Topic::default()
    }
}

impl<E: Event, L: Log> Topic<E, L> {
    /// Returns the latest event of the empty key, if it has a value. This is the latest event of
    /// a topic whose events have no key.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Topic::get`].
    pub async fn newest(&self) -> Result<Option<Record<E>>, L::Error>
    where
        E: Event<Key = ()>,
    {
        self.read("").await
    }

    /// Returns the latest event of `key`, if it has a value, by subscribing to the key and
    /// reading up to the first bookmark. Like every read, it waits for the log.
    ///
    /// # Errors
    ///
    /// Returns the log's error if it rejects the subscription, and [`Error::Decode`] if the value
    /// is not a valid `E`.
    pub async fn get(&self, key: &E::Key) -> Result<Option<Record<E>>, L::Error>
    where
        E::Key: fmt::Display,
    {
        self.read(&key.to_string()).await
    }

    /// Publishes `event` as the latest event of its key, and returns its offset.
    ///
    /// # Errors
    ///
    /// Returns the log's error if it rejects the append, or if it fails to respond, in which case
    /// the event may still have been appended.
    pub async fn set(&self, event: &E) -> Result<Offset, L::Error>
    where
        E::Key: fmt::Display,
    {
        self.put(Put::set(event)).await
    }

    /// Publishes `event` as the latest event of its key if `when` holds for the key's latest
    /// event, and returns its offset; otherwise returns the conflict, which contains the offset of
    /// the key's latest event.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Topic::set`].
    pub async fn set_when(
        &self,
        event: &E,
        when: When,
    ) -> Result<Result<Offset, Conflict>, L::Error>
    where
        E::Key: fmt::Display,
    {
        self.log.append(vec![Put::set(event).when(when)]).await
    }

    /// Publishes `event` on a topic whose events have no key, and returns its offset.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Topic::set`].
    pub async fn publish(&self, event: &E) -> Result<Offset, L::Error>
    where
        E: Event<Key = ()>,
    {
        self.put(Put::publish(event)).await
    }

    /// Publishes the removal of `key`, and returns its offset.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Topic::set`].
    pub async fn delete(&self, key: &E::Key) -> Result<Offset, L::Error>
    where
        E::Key: fmt::Display,
    {
        self.put(Put::delete::<E>(key)).await
    }

    /// Subscribes to the topic from `start`, and returns once a `log` host admits the
    /// subscription.
    ///
    /// # Errors
    ///
    /// Returns the log's error if it rejects the subscription.
    pub async fn subscribe(&self, start: Start) -> Result<Subscription<E, L>, L::Error> {
        Subscription::new(&self.log, &E::TOPIC, None, start).await
    }

    /// Subscribes to only `key` of the topic from `start`, and returns once a `log` host admits
    /// the subscription.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Topic::subscribe`].
    pub async fn subscribe_key(
        &self,
        key: &E::Key,
        start: Start,
    ) -> Result<Subscription<E, L>, L::Error>
    where
        E::Key: fmt::Display,
    {
        Subscription::new(&self.log, &E::TOPIC, Some(&key.to_string()), start).await
    }

    /// Subscribes to the topic, and folds its current state.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Topic::subscribe`] and of [`Subscription::changed`].
    pub async fn follow(&self) -> Result<Followed<E, L>, L::Error> {
        Followed::new(self.subscribe(Start::Newest).await?).await
    }

    /// Subscribes to only `key` of the topic, and folds its current state.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Topic::follow`].
    pub async fn follow_key(&self, key: &E::Key) -> Result<Followed<E, L>, L::Error>
    where
        E::Key: fmt::Display,
    {
        Followed::new(self.subscribe_key(key, Start::Newest).await?).await
    }

    /// Appends `put`, which has no condition, and returns its offset.
    async fn put(&self, put: Put) -> Result<Offset, L::Error> {
        let appended = self.log.append(vec![put]).await?;
        appended.map_err(|conflict| Error::Conflict(conflict).into())
    }

    /// Returns the latest event of `key`, if it has a value.
    async fn read(&self, key: &str) -> Result<Option<Record<E>>, L::Error> {
        let topic = E::TOPIC;
        let newest = Subscription::<E, L>::new(&self.log, &topic, Some(key), Start::Newest);
        let Some(event) = newest.await?.stood().await?.pop() else {
            return Ok(None);
        };
        let event = event.decode::<E>().map_err(Error::Decode)?;
        Ok(event.value.is_some().then_some(event))
    }
}

/// A subscription to a topic with values of type `V`: a [`Stream`] of its [`Item`]s, which
/// [`Subscription::changed`] folds into a [`Table`]. If a `log` host is lost, the subscription
/// resumes without repeating any item; when dropped, it ends.
///
/// It is cancel safe: the read of an item outlives the call that started it, so a call dropped
/// before it returns loses no item, and the next call continues with that item.
pub struct Subscription<V, L: Log> {
    topic: TopicName,
    items: L::Items,
    value: PhantomData<fn() -> V>,
}

impl<V, L: Log> fmt::Debug for Subscription<V, L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Subscription")
            .field("topic", &self.topic)
            .finish_non_exhaustive()
    }
}

impl<V, L: Log> Stream for Subscription<V, L> {
    type Item = Result<Item, L::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.get_mut().items.poll_next_unpin(cx)
    }
}

impl<V, L: Log> Subscription<V, L> {
    /// Subscribes to `topic`, or only to its key `key`, from `start`, and returns once a `log`
    /// host of `log` admits the subscription.
    ///
    /// # Errors
    ///
    /// Returns the log's error if it rejects the subscription.
    pub async fn new(
        log: &L,
        topic: &TopicName,
        key: Option<&str>,
        start: Start,
    ) -> Result<Subscription<V, L>, L::Error> {
        Ok(Subscription {
            topic: topic.clone(),
            items: log.subscribe(topic, key, start).await?,
            value: PhantomData,
        })
    }

    /// Returns the next item, once the topic has one.
    ///
    /// # Errors
    ///
    /// Returns the failure that ends the subscription, and [`Error::Ended`] after it has ended.
    async fn item(&mut self) -> Result<Item, L::Error> {
        self.items.next().await.unwrap_or(Err(Error::Ended.into()))
    }

    /// Returns each event before the next bookmark. Called first, it returns the state of the
    /// topic when the subscription was admitted. If dropped before it returns, the events it has
    /// read are lost.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Subscription::changed`].
    pub async fn stood(&mut self) -> Result<Vec<Record>, L::Error> {
        let mut events = Vec::new();
        while let Item::Event(event) = self.item().await? {
            events.push(event);
        }
        Ok(events)
    }
}

impl<V: DeserializeOwned, L: Log> Subscription<V, L> {
    /// Folds each item into `table` up to the next bookmark, after which `table` contains the
    /// state of the topic at that bookmark. An event whose value is not a valid `V` is folded as
    /// [`Table::apply`] folds it, and reported with [`Log::undecodable`]. If a call is dropped
    /// before it returns, `table` keeps the items folded so far, and a later call continues
    /// folding up to the bookmark.
    ///
    /// # Errors
    ///
    /// Returns the failure that ends the subscription, and [`Error::Ended`] after it has ended.
    pub async fn changed(&mut self, table: &mut Table<V>) -> Result<(), L::Error> {
        loop {
            match table.apply(self.item().await?) {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(error) => L::undecodable(&self.topic, table.end(), &error),
            }
        }
    }

    /// Folds each item into `table` until its end is past `offset`. If the subscription includes
    /// the key of the event appended at `offset`, `table` then contains that event or a newer
    /// event of its key.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Subscription::changed`].
    pub async fn reach(&mut self, table: &mut Table<V>, offset: Offset) -> Result<(), L::Error> {
        while table.end() <= offset {
            self.changed(table).await?;
        }
        Ok(())
    }
}

/// A subscription and the [`Table`] it folds: the current state of a topic, kept up to date.
pub struct Followed<V, L: Log> {
    subscription: Subscription<V, L>,
    table: Table<V>,
}

impl<V, L: Log> fmt::Debug for Followed<V, L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Followed")
            .field("subscription", &self.subscription)
            .field("end", &self.table.end())
            .finish_non_exhaustive()
    }
}

impl<V: DeserializeOwned, L: Log> Followed<V, L> {
    /// Folds `subscription` up to its next bookmark, so that the table contains the current
    /// state of the topic.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Subscription::changed`].
    pub async fn new(mut subscription: Subscription<V, L>) -> Result<Followed<V, L>, L::Error> {
        let mut table = Table::default();
        subscription.changed(&mut table).await?;
        Ok(Followed {
            subscription,
            table,
        })
    }

    /// Returns the table: the state of the topic at the last folded bookmark, or later.
    pub fn table(&self) -> &Table<V> {
        &self.table
    }

    /// Folds the subscription into the table up to its next bookmark, and returns once the topic
    /// has changed. Cancel safe, like [`Subscription::changed`].
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Subscription::changed`].
    pub async fn changed(&mut self) -> Result<(), L::Error> {
        self.subscription.changed(&mut self.table).await
    }

    /// Folds the subscription into the table until its end is past `offset`, in the same way as
    /// [`Subscription::reach`].
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Subscription::changed`].
    pub async fn reach(&mut self, offset: Offset) -> Result<(), L::Error> {
        self.subscription.reach(&mut self.table, offset).await
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::sync::Mutex;

    use futures::FutureExt as _;
    use futures::channel::mpsc;
    use futures::executor::block_on;
    use futures::stream::{self, BoxStream};

    use super::*;
    use crate::kernel::Status;
    use crate::test::{CLOUD, GUEST, declaration, status};
    use crate::{Principal, encode};

    /// A log in memory: each append is stored, and a subscription yields the current state of
    /// the topic and a bookmark, and then ends.
    #[derive(Debug, Default)]
    struct Memory {
        events: Mutex<Vec<Record>>,
    }

    impl Log for Memory {
        type Error = Error;
        type Items = BoxStream<'static, Result<Item, Error>>;

        async fn append(&self, puts: Vec<Put>) -> Result<Result<Offset, Conflict>, Error> {
            let mut events = self.events.lock().expect("unpoisoned");
            let end =
                |events: &Vec<Record>| Offset::from(u64::try_from(events.len()).expect("few"));
            let first = end(&events);
            for put in puts {
                let offset = end(&events);
                events.push(Record {
                    topic: put.topic,
                    offset,
                    key: put.key,
                    value: put.value,
                    author: Principal::Operator,
                    time: 0,
                });
            }
            Ok(Ok(first))
        }

        async fn subscribe(
            &self,
            topic: &TopicName,
            key: Option<&str>,
            _: Start,
        ) -> Result<Self::Items, Error> {
            let events = self.events.lock().expect("unpoisoned").clone();
            let end = Offset::from(u64::try_from(events.len()).expect("few"));
            let held = events
                .into_iter()
                .filter(|event| event.topic == *topic && key.is_none_or(|key| event.key == key));
            let items: Vec<_> = held.map(Item::Event).chain([Item::Bookmark(end)]).collect();
            Ok(stream::iter(items.into_iter().map(Ok)).boxed())
        }

        fn undecodable(_: &TopicName, _: Offset, _: &postcard::Error) {}
    }

    /// Returns the event of `status` at `offset`, as yielded by a subscription.
    fn event(offset: u64, status: &Status) -> Item {
        Item::Event(Record {
            topic: Status::TOPIC,
            offset: Offset::from(offset),
            key: status.host.to_string(),
            value: Some(encode(status)),
            author: Principal::Operator,
            time: 0,
        })
    }

    #[test]
    fn a_topic_reads_back_each_keys_newest_event_as_its_type() {
        let declaration = declaration();
        let topic = Topic::<Status, Memory>::new();
        let (cloud, guest) = (status(&declaration, &CLOUD), status(&declaration, &GUEST));
        block_on(async {
            topic.set(&cloud).await.expect("appended");
            let offset = topic.set(&guest).await.expect("appended");
            let read = topic.get(&GUEST).await.expect("read");
            let read = read.map(|event| (event.offset, event.value));
            assert_eq!(read, Some((offset, Some(guest))));
            topic.delete(&CLOUD).await.expect("appended");
            assert_matches!(topic.get(&CLOUD).await, Ok(None));
        });
    }

    #[test]
    fn a_value_of_another_type_is_refused_by_a_read() {
        let topic = Topic::<Status, Memory>::new();
        block_on(async {
            let put = Put {
                topic: Status::TOPIC,
                key: CLOUD.to_string(),
                value: Some(vec![0xff]),
                when: None,
            };
            let appended = topic.log.append(vec![put]).await.expect("appended");
            appended.expect("unconditional");
            assert_matches!(topic.get(&CLOUD).await, Err(Error::Decode(_)));
        });
    }

    #[test]
    fn a_followed_topic_holds_it_as_it_stood() {
        let declaration = declaration();
        let topic = Topic::<Status, Memory>::new();
        let cloud = status(&declaration, &CLOUD);
        block_on(async {
            let offset = topic.set(&cloud).await.expect("appended");
            let followed = topic.follow().await.expect("folded");
            let held = followed.table().get(CLOUD.as_str());
            let held = held.map(|event| (event.offset, event.value.clone()));
            assert_eq!(held, Some((offset, Some(cloud))));
        });
    }

    #[test]
    fn a_subscription_that_has_ended_answers_ended() {
        let topic = Topic::<Status, Memory>::new();
        block_on(async {
            let mut followed = topic.follow().await.expect("folded");
            assert_matches!(followed.changed().await, Err(Error::Ended));
        });
    }

    #[test]
    fn a_fold_dropped_before_its_bookmark_keeps_what_it_read_and_the_next_fold_goes_on() {
        let declaration = declaration();
        let (cloud, guest) = (status(&declaration, &CLOUD), status(&declaration, &GUEST));
        let (items, read) = mpsc::unbounded();
        let mut subscription = Subscription::<Status, Memory> {
            topic: Status::TOPIC,
            items: read.boxed(),
            value: PhantomData,
        };
        let mut table = Table::default();
        items.unbounded_send(Ok(event(0, &cloud))).expect("held");
        let cut = subscription.changed(&mut table).now_or_never();
        assert!(cut.is_none(), "no bookmark is read");
        assert!(table.get(CLOUD.as_str()).is_some());
        items.unbounded_send(Ok(event(1, &guest))).expect("held");
        let bookmark = Item::Bookmark(Offset::from(2));
        items.unbounded_send(Ok(bookmark)).expect("held");
        block_on(subscription.reach(&mut table, Offset::from(1))).expect("folded");
        let keys: Vec<&str> = table.iter().map(|(key, _)| key).collect();
        assert_eq!(keys, [CLOUD.as_str(), GUEST.as_str()]);
        assert!(table.caught_up());
    }
}
