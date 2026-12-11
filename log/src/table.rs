//! The reads [`Subscription`](crate::Subscription) replaces, for the callers not yet moved to
//! it: a topic's keys, its events from an offset as an [`Item`], and a [`Table`] kept current.

use std::collections::{BTreeMap, VecDeque};
use std::pin::pin;
use std::time::Duration;

use futures::stream::{self, Stream};
use futures::StreamExt as _;
use schema::TopicName;
use serde::de::DeserializeOwned;
use tokio::sync::watch;

use crate::client::Log;
use crate::error::{Error, Result};
use crate::event::{Offset, Record};
use crate::topic::Topic;
use crate::wire::Operation;

/// The most events one read of a subscription takes.
const PAGE: usize = 256;

/// The wait before a table subscribes again after its first transient failure; it doubles with
/// each failure after, up to [`LONGEST`].
const FIRST: Duration = Duration::from_millis(100);

/// The longest wait before a table subscribes again.
const LONGEST: Duration = Duration::from_secs(10);

/// What a subscription of a topic yields: an event, or that every event the topic held when it
/// was subscribed has been yielded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item<V = Vec<u8>> {
    /// An event of the topic.
    Record(Record<V>),
    /// Every event the topic held is yielded; each after is appended since.
    Live,
}

/// A topic folded to the newest event of each key whose value is postcard of a `V`: a removal,
/// or a value that is no `V`, unbinds its key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table<V> {
    newest: BTreeMap<String, Record<V>>,
    end: Offset,
}

impl<V> Default for Table<V> {
    fn default() -> Self {
        Table {
            newest: BTreeMap::new(),
            end: Offset::default(),
        }
    }
}

impl<V> Table<V> {
    /// Returns the newest event of `key`, where it binds a value.
    pub fn get(&self, key: &str) -> Option<&Record<V>> {
        self.newest.get(key)
    }

    /// Returns each key that binds a value and its newest event, in the keys' order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Record<V>)> {
        self.newest.iter().map(|(key, event)| (key.as_str(), event))
    }

    /// Returns the offset after the last event folded.
    pub fn end(&self) -> Offset {
        self.end
    }
}

impl<V: DeserializeOwned> Table<V> {
    /// Folds `event` in: its value binds its key, or its removal, or a value that is no `V`,
    /// unbinds it.
    fn insert(&mut self, event: Record) {
        self.end = self.end.max(event.offset.next());
        let key = event.key.clone();
        match event.decode::<V>() {
            Ok(event) if event.value.is_some() => {
                self.newest.insert(key, event);
            }
            _ => {
                self.newest.remove(&key);
            }
        }
    }
}

impl Log {
    /// Returns up to `limit` of the keys of `topic` whose newest event holds a value, in order,
    /// after `after` where given; the empty key first, where an event with no key holds one.
    ///
    /// # Errors
    ///
    /// As [`Log::get`].
    pub async fn keys(
        &self,
        topic: &TopicName,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<String>> {
        let operation = Operation::Keys {
            topic: topic.clone(),
            after: after.map(str::to_owned),
            limit,
        };
        self.call(operation, true).await
    }

    /// Returns up to `limit` of the topic's events from `from`, in order.
    async fn range(&self, topic: &TopicName, from: Offset, limit: usize) -> Result<Vec<Record>> {
        let operation = Operation::Range {
            topic: topic.clone(),
            from,
            limit,
        };
        self.call(operation, true).await
    }

    /// Waits for the topic's first event at or after `from`.
    async fn next(&self, topic: &TopicName, from: Offset) -> Result<Record> {
        loop {
            let operation = Operation::Next {
                topic: topic.clone(),
                from,
            };
            if let Some(event) = self.call(operation, true).await? {
                return Ok(event);
            }
        }
    }

    /// Returns each event of `topic` from `from`, in order: those the topic holds, then
    /// [`Item::Live`], then each as it is appended. It ends after the first error, which it
    /// yields; a reader that outlasts a transient one subscribes again after the last event it
    /// took.
    pub fn subscribe(
        &self,
        topic: &TopicName,
        from: Offset,
    ) -> impl Stream<Item = Result<Item>> + Send + 'static + use<> {
        let state = Ranged {
            log: self.clone(),
            topic: topic.clone(),
            from,
            read: VecDeque::new(),
            held: false,
            live: false,
        };
        stream::unfold(Some(state), |state| async move {
            let mut state = state?;
            match state.item().await {
                Ok(item) => Some((Ok(item), Some(state))),
                Err(error) => Some((Err(error), None)),
            }
        })
    }

    /// Returns the table of `topic`: each key's newest event whose value is a `V`, once the
    /// events the topic holds are folded, then kept current while a receiver is held. After a
    /// transient failure it subscribes again with backoff; after another it holds what it folded.
    ///
    /// # Errors
    ///
    /// As [`Log::get`], where the events the topic holds are not read.
    pub async fn table<V>(&self, topic: &TopicName) -> Result<watch::Receiver<Table<V>>>
    where
        V: DeserializeOwned + Send + Sync + 'static,
    {
        let mut table = Table::default();
        let mut events = Box::pin(self.subscribe(topic, Offset::default()));
        while let Some(item) = events.next().await {
            match item? {
                Item::Record(event) => table.insert(event),
                Item::Live => break,
            }
        }
        let (sender, receiver) = watch::channel(table);
        let (log, topic) = (self.clone(), topic.clone());
        tokio::spawn(async move {
            tokio::select! {
                biased;
                () = sender.closed() => {}
                () = keep(&log, &topic, events, &sender) => {}
            }
        });
        Ok(receiver)
    }
}

impl<E: schema::Event> Topic<E> {
    /// Returns each event of the topic from `from` as an `E`, as [`Log::subscribe`] does; an
    /// event whose value is no `E` ends it with [`Error::Decode`].
    pub fn subscribe(
        &self,
        from: Offset,
    ) -> impl Stream<Item = Result<Item<E>>> + Send + 'static + use<E>
    where
        E: 'static,
    {
        self.log.subscribe(&E::TOPIC, from).map(|item| match item? {
            Item::Record(event) => Ok(Item::Record(event.decode().map_err(Error::Decode)?)),
            Item::Live => Ok(Item::Live),
        })
    }

    /// Returns the table of the topic, as [`Log::table`] does.
    ///
    /// # Errors
    ///
    /// As [`Log::table`].
    pub async fn table(&self) -> Result<watch::Receiver<Table<E>>>
    where
        E: Send + Sync + 'static,
    {
        self.log.table(&E::TOPIC).await
    }
}

/// A subscription's place in its topic: the events read and not yet yielded, and whether the
/// events the topic held are read and yielded.
struct Ranged {
    log: Log,
    topic: TopicName,
    /// The offset the next read begins at.
    from: Offset,
    read: VecDeque<Record>,
    /// Whether the last page read held every event the topic held.
    held: bool,
    /// Whether [`Item::Live`] is yielded.
    live: bool,
}

impl Ranged {
    /// Returns the next item: an event read, [`Item::Live`] once those the topic held are
    /// yielded, or the next event appended.
    async fn item(&mut self) -> Result<Item> {
        loop {
            if let Some(event) = self.read.pop_front() {
                self.from = event.offset.next();
                return Ok(Item::Record(event));
            }
            if self.live {
                let event = self.log.next(&self.topic, self.from).await?;
                self.from = event.offset.next();
                return Ok(Item::Record(event));
            }
            if self.held {
                self.live = true;
                return Ok(Item::Live);
            }
            let page = self.log.range(&self.topic, self.from, PAGE).await?;
            self.held = page.len() < PAGE;
            self.read.extend(page);
        }
    }
}

/// Folds into `table` each event of `topic` that `events`, a subscription of it, yields, and
/// subscribes again after the last event folded once a transient failure ends it, with backoff.
/// Returns after any other failure.
async fn keep<V: DeserializeOwned>(
    log: &Log,
    topic: &TopicName,
    events: impl Stream<Item = Result<Item>>,
    table: &watch::Sender<Table<V>>,
) {
    let mut failures = 0;
    let mut ended = fold(events, table, &mut failures).await;
    while ended.is_transient() {
        failures += 1;
        tokio::time::sleep(crate::backoff(FIRST, LONGEST, failures)).await;
        let from = table.borrow().end();
        ended = fold(log.subscribe(topic, from), table, &mut failures).await;
    }
    tracing::warn!(%topic, error = %ended, "table no longer follows its topic");
}

/// Folds into `table` each event `events` yields, and returns the error that ends it; clears
/// `failures` at each event.
async fn fold<V: DeserializeOwned>(
    events: impl Stream<Item = Result<Item>>,
    table: &watch::Sender<Table<V>>,
    failures: &mut u32,
) -> Error {
    let mut events = pin!(events);
    while let Some(item) = events.next().await {
        match item {
            Ok(Item::Record(event)) => {
                *failures = 0;
                table.send_modify(|table| table.insert(event));
            }
            Ok(Item::Live) => {}
            Err(error) => return error,
        }
    }
    Error::unavailable("the subscription ended")
}
