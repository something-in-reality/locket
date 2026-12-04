//! [`Entry`], a key's value on a topic, and [`Table`], a topic of entries folded.

use std::collections::BTreeMap;

use bytes::Bytes;
use futures_util::Stream;
use identity::Format;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::client::{Batch, Log, Subscription, Writer};
use crate::error::{Error, Result};
use crate::offset::Offset;
use crate::record::Record;
use crate::topic::Topic;

/// A key's value on a topic, or its removal: the log's own format of every topic but the core's.
///
/// The newest entry of a key is its value, so a topic of entries is a changelog, as Kafka Streams
/// names it, and its fold is a [`Table`].
///
/// # Examples
///
/// ```
/// use bytes::Bytes;
/// use identity::Format;
/// use log::Entry;
///
/// let set = Entry { key: "page".into(), value: Some(Bytes::from_static(b"two")) };
/// assert_eq!(set.encode(), b"\x00\x04page\x01\x03two");
/// let deleted = Entry { key: "page".into(), value: None };
/// assert_eq!(Entry::decode(&deleted.encode())?, deleted);
/// # Ok::<(), identity::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The key.
    pub key: String,
    /// Its value, or `None` for its removal.
    pub value: Option<Bytes>,
}

impl Format for Entry {
    const NAME: &'static str = "an entry";
}

/// A topic of [`Entry`]s folded to each key's newest value, kept current: the table of the topic,
/// as Kafka Streams pairs a table with its changelog.
///
/// [`Log::table`] folds it from the topic's first record. [`Table::set`] and [`Table::delete`]
/// return once the table holds their entry, so a table reads its own writes. Clones share the
/// fold.
///
/// # Examples
///
/// ```no_run
/// use bytes::Bytes;
/// use log::{Log, Topic};
///
/// # async fn keep(log: Log) -> log::Result<()> {
/// let notes = log.table("runner/site/notes".parse()?).await?;
/// notes.set("page", Bytes::from_static(b"two")).await?;
/// assert_eq!(notes.get("page"), Some(Bytes::from_static(b"two")));
/// assert_eq!(notes.keys(), ["page"]);
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Table {
    log: Log,
    topic: Topic,
    writer: Writer,
    folded: watch::Receiver<Folded>,
}

/// A table's fold: each key's newest value, and the offset of the last entry folded.
#[derive(Debug, Default)]
struct Folded {
    values: BTreeMap<String, Bytes>,
    end: Option<Offset>,
}

impl Folded {
    /// Folds `record` in: its value replaces its key's, or its removal removes the key.
    fn insert(&mut self, record: Record<Entry>) {
        let Entry { key, value } = record.payload;
        match value {
            Some(value) => self.values.insert(key, value),
            None => self.values.remove(&key),
        };
        self.end = self.end.max(Some(record.offset));
    }
}

impl Log {
    /// Returns the table of `topic`, folded from its first record and kept current.
    ///
    /// # Errors
    ///
    /// The errors of [`Log::fold_on`]: [`Error::Refused`] if the log refuses this endpoint's read
    /// of `topic`, and [`Error::TimedOut`] if it sends none of the history in time.
    pub async fn table(&self, topic: Topic) -> Result<Table> {
        let folded = self.fold_on(topic.clone(), Folded::insert).await?;
        Ok(Table {
            log: self.clone(),
            writer: self.writer(),
            topic,
            folded,
        })
    }
}

impl Table {
    /// Returns the topic.
    #[must_use]
    pub fn topic(&self) -> &Topic {
        &self.topic
    }

    /// Returns the value of `key`, or `None` if the table holds none.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<Bytes> {
        self.folded.borrow().values.get(key).cloned()
    }

    /// Returns each key the table holds a value of, in order.
    #[must_use]
    pub fn keys(&self) -> Vec<String> {
        self.folded.borrow().values.keys().cloned().collect()
    }

    /// Appends `value` as `key`'s, and returns its offset once the table holds it.
    ///
    /// # Errors
    ///
    /// The errors of [`Writer::commit`], [`Error::Refused`] among them where this endpoint does
    /// not append to the topic, and [`Error::TimedOut`] if the fold does not reach the entry
    /// within the log's timeout.
    pub async fn set(&self, key: &str, value: Bytes) -> Result<Offset> {
        self.put(key, Some(value)).await
    }

    /// Appends the removal of `key`, and returns its offset once the table holds it.
    ///
    /// # Errors
    ///
    /// As [`Table::set`].
    pub async fn delete(&self, key: &str) -> Result<Offset> {
        self.put(key, None).await
    }

    /// Returns each entry of the topic after `after`, or from its first, in the log's order, and
    /// each as it is appended, without end.
    ///
    /// Once the log is found empty again, the entries are the new log's, from its first. An entry
    /// this build cannot read is skipped and logged.
    pub fn entries(
        &self,
        after: Option<Offset>,
    ) -> impl Stream<Item = Result<(Offset, Entry)>> + Send + Unpin + 'static {
        let log = after.map_or_else(|| self.log.clone(), |after| self.log.after(after));
        Subscription::new(&log.timeout(None), self.topic.clone()).records::<Entry>()
    }

    /// Returns once the table holds the entry at `offset`, an entry of its topic, as of a
    /// [`Batch`] committed to it.
    ///
    /// # Errors
    ///
    /// [`Error::TimedOut`] if the fold does not reach `offset` within the log's timeout, and
    /// [`Error::Ended`] if the fold ends first.
    pub async fn held(&self, offset: Offset) -> Result<()> {
        let mut folded = self.folded.clone();
        let held = folded.wait_for(|folded| folded.end >= Some(offset));
        let held = match self.log.bound() {
            Some(bound) => {
                tokio::time::timeout(bound, held)
                    .await
                    .map_err(|_| Error::TimedOut {
                        topic: self.topic.clone(),
                        bound,
                    })?
            }
            None => held.await,
        };
        held.map(drop).map_err(|_| Error::Ended {
            topic: self.topic.clone(),
        })
    }

    /// Appends `value` as `key`'s, and returns its offset once the table holds it.
    async fn put(&self, key: &str, value: Option<Bytes>) -> Result<Offset> {
        let entry = Entry {
            key: key.to_owned(),
            value,
        };
        let mut batch = Batch::new();
        batch.put_on(self.topic.clone(), &entry);
        let offset = self.writer.commit(&batch).await?.start;
        self.held(offset).await?;
        Ok(offset)
    }
}
