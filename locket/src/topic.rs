//! [`Topic`], a topic of the log read and written as its event's type through `locket:log`, and
//! [`Subscription`], the topic as it stands and then as it changes, which a
//! [`Table`](schema::log::Table) folds.

use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;

use schema::log::{Conflict, Item, Offset, Put, Record, Start, Table, When};
use schema::{Error, Event, Placement, Principal, Result};
use wit_bindgen::{FutureReader, StreamReader};

use crate::component::types::Error as Refusal;
use crate::log::log as wit;

/// `E`'s topic, as the component reaches it: its events read and written as `E`s.
///
/// The component's grant names the topic and whether it writes it; the `log` host refuses what
/// the grant does not state.
pub struct Topic<E> {
    event: PhantomData<fn() -> E>,
}

impl<E: Event> fmt::Debug for Topic<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Topic").field(&E::TOPIC).finish()
    }
}

impl<E> Clone for Topic<E> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<E> Copy for Topic<E> {}

impl<E> Default for Topic<E> {
    fn default() -> Self {
        Topic::new()
    }
}

impl<E> Topic<E> {
    /// Returns `E`'s topic.
    #[must_use]
    pub const fn new() -> Topic<E> {
        Topic { event: PhantomData }
    }
}

impl<E: Event> Topic<E> {
    /// Returns the newest event of the empty key, where it holds a value: the newest event of a
    /// topic whose events have no key.
    ///
    /// # Errors
    ///
    /// As [`Topic::get`].
    pub async fn newest(&self) -> Result<Option<Record<E>>>
    where
        E: Event<Key = ()>,
    {
        self.read(String::new()).await
    }

    /// Returns the newest event of `key`, where it holds a value: a subscription to the key,
    /// read to its first bookmark.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the component is not granted to read the topic, or the
    /// value is no `E`.
    pub async fn get(&self, key: &E::Key) -> Result<Option<Record<E>>>
    where
        E::Key: fmt::Display,
    {
        self.read(key.to_string()).await
    }

    /// Publishes `event` as its key's newest, and returns its offset.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the component is not granted to write the topic or the
    /// event is past the log's limits, and [`Error::Retry`] where no `log` host that leads
    /// answered: the event may still have been appended.
    pub async fn set(&self, event: &E) -> Result<Offset>
    where
        E::Key: fmt::Display,
    {
        unconditional(append(Put::set(event)).await?)
    }

    /// Publishes `event` as its key's newest while `when` holds of the key's newest event, and
    /// returns its offset; or the conflict, which names the offset of the key's newest event.
    ///
    /// # Errors
    ///
    /// As [`Topic::set`].
    pub async fn set_when(
        &self,
        event: &E,
        when: When,
    ) -> Result<std::result::Result<Offset, Conflict>>
    where
        E::Key: fmt::Display,
    {
        append(Put::set(event).when(when)).await
    }

    /// Publishes `event` on a topic whose events have no key, and returns its offset.
    ///
    /// # Errors
    ///
    /// As [`Topic::set`].
    pub async fn publish(&self, event: &E) -> Result<Offset>
    where
        E: Event<Key = ()>,
    {
        unconditional(append(Put::publish(event)).await?)
    }

    /// Publishes the removal of `key`, and returns its offset.
    ///
    /// # Errors
    ///
    /// As [`Topic::set`].
    pub async fn delete(&self, key: &E::Key) -> Result<Offset>
    where
        E::Key: fmt::Display,
    {
        unconditional(append(Put::delete::<E>(key)).await?)
    }

    /// Subscribes to the topic from `start`, once a `log` host admits it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the component is not granted to read the topic.
    pub async fn subscribe(&self, start: Start) -> Result<Subscription<E>> {
        Subscription::admitted(None, start).await
    }

    /// Subscribes to `key` alone of the topic from `start`, once a `log` host admits it.
    ///
    /// # Errors
    ///
    /// As [`Topic::subscribe`].
    pub async fn subscribe_key(&self, key: &E::Key, start: Start) -> Result<Subscription<E>>
    where
        E::Key: fmt::Display,
    {
        Subscription::admitted(Some(key.to_string()), start).await
    }

    /// Returns the newest event of `key`, where it holds a value.
    async fn read(&self, key: String) -> Result<Option<Record<E>>> {
        let mut newest = Subscription::<E>::admitted(Some(key), Start::Newest).await?;
        let mut read = None;
        while let Item::Event(event) = newest.next().await? {
            read = Some(event);
        }
        let Some(event) = read else {
            return Ok(None);
        };
        let event = event.decode::<E>()?;
        Ok(event.value.is_some().then_some(event))
    }
}

/// Appends `put`, and returns its offset, or the conflict where its condition does not hold.
async fn append(put: Put) -> Result<std::result::Result<Offset, Conflict>> {
    let put = wit::Put {
        topic: put.topic.to_string(),
        key: put.key,
        value: put.value,
        when: put.when.map(|when| match when {
            When::Absent => wit::When::Absent,
            When::At(offset) => wit::When::At(offset.into()),
        }),
    };
    let appended = wit::append(vec![put]).await?;
    Ok(appended.map(Offset::from).map_err(|conflict| Conflict {
        index: conflict.index,
        newest: conflict.newest.map(Offset::from),
    }))
}

/// Returns the offset of an append that stated no condition.
fn unconditional(appended: std::result::Result<Offset, Conflict>) -> Result<Offset> {
    appended.map_err(|_| Error::Reject(String::from("an unconditional append conflicted")))
}

/// A subscription to `E`'s topic: each [`Item`] of it, which [`Subscription::changed`] folds
/// into a [`Table`]. Across the loss of a `log` host the kernel resumes it, with no item
/// repeated; dropped, it ends.
///
/// Its methods are cancel safe: the read of an item outlives the call that began it, so a call
/// dropped before it returns loses no item, and the next call takes the item up.
pub struct Subscription<E> {
    /// The read of the next item; `None` once the items have ended.
    read: Option<Read>,
    /// How the subscription ended, read once its items end.
    end: Option<FutureReader<std::result::Result<(), Refusal>>>,
    event: PhantomData<fn() -> E>,
}

/// The read of a stream's next item: the stream again, and the item, `None` at its end.
type Read = Pin<Box<dyn Future<Output = (StreamReader<wit::Item>, Option<wit::Item>)> + Send>>;

/// Returns the read of the next item of `items`.
fn read(mut items: StreamReader<wit::Item>) -> Read {
    Box::pin(async move {
        let item = items.next().await;
        (items, item)
    })
}

impl<E: Event> fmt::Debug for Subscription<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Subscription").field(&E::TOPIC).finish()
    }
}

impl<E: Event> Subscription<E> {
    /// Subscribes to `E`'s topic, or to `key` alone of it, from `start`.
    async fn admitted(key: Option<String>, start: Start) -> Result<Subscription<E>> {
        let start = match start {
            Start::All => wit::Start::All,
            Start::Newest => wit::Start::Newest,
        };
        let (items, end) = wit::subscribe(E::TOPIC.to_string(), key, start).await?;
        Ok(Subscription {
            read: Some(read(items)),
            end: Some(end),
            event: PhantomData,
        })
    }

    /// Returns the next item of the subscription, once the topic holds one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] once the subscription has ended: a newer declaration no longer
    /// lets the component read the topic.
    pub async fn next(&mut self) -> Result<Item> {
        if let Some(reading) = &mut self.read {
            let (items, item) = reading.await;
            self.read = item.is_some().then(|| read(items));
            if let Some(item) = item {
                return Ok(item_of::<E>(item));
            }
        }
        if let Some(end) = self.end.take() {
            end.await?;
        }
        Err(Error::Reject(String::from("the subscription has ended")))
    }

    /// Folds each item into `table` up to the next bookmark: `table` then holds the topic as it
    /// stood. An event whose value is no `E` is folded as [`Table::apply`] folds it, and written
    /// to standard error. A call dropped before it returns leaves `table` with the items folded
    /// so far, and a later call folds on to the bookmark.
    ///
    /// # Errors
    ///
    /// As [`Subscription::next`].
    pub async fn changed(&mut self, table: &mut Table<E>) -> Result<()> {
        loop {
            match table.apply(self.next().await?) {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(error) => eprintln!(
                    "an event of `{}` before {:?} is not its type: {error}",
                    E::TOPIC,
                    table.end()
                ),
            }
        }
    }

    /// Folds each item into `table` until its end is past `offset`: `table` then holds the event
    /// appended at `offset`, or a newer one of its key, where the subscription yields its key.
    ///
    /// # Errors
    ///
    /// As [`Subscription::next`].
    pub async fn reach(&mut self, table: &mut Table<E>, offset: Offset) -> Result<()> {
        while table.end() <= offset {
            self.changed(table).await?;
        }
        Ok(())
    }
}

/// Returns `item` of `E`'s topic as the log's own type.
fn item_of<E: Event>(item: wit::Item) -> Item {
    let event = match item {
        wit::Item::Bookmark(offset) => return Item::Bookmark(offset.into()),
        wit::Item::Event(event) => event,
    };
    let milliseconds =
        event.time.seconds.saturating_mul(1000) + i64::from(event.time.nanoseconds / 1_000_000);
    Item::Event(Record {
        topic: E::TOPIC,
        offset: event.offset.into(),
        key: event.key,
        value: event.value,
        author: principal(event.author),
        time: u64::try_from(milliseconds).unwrap_or_default(),
    })
}

/// Returns `author` as the log's own type: nobody, where a name is none of locket's.
fn principal(author: wit::Principal) -> Principal {
    match author {
        wit::Principal::Component(placement) => {
            let named = placement
                .component
                .parse()
                .ok()
                .zip(placement.host.parse().ok());
            named.map_or(Principal::Anonymous, |(component, host)| {
                Principal::Component(Placement { component, host })
            })
        }
        wit::Principal::Operator => Principal::Operator,
        wit::Principal::Anonymous => Principal::Anonymous,
    }
}
