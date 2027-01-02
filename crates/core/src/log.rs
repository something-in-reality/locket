use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    error::Error,
    fmt::Display,
    io,
    pin::pin,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::sleep,
};

use crate::{Call, Digest, Encoded, Event, Key, Position, Record};

/// The log of a locket.
///
/// While the log is unavailable, its futures are pending. A caller that waits for a limited time
/// uses [`tokio::time::timeout`]. Dropping the future of [`append`](Log::append) ends the wait, and
/// the batch may still be appended.
///
/// [`tokio::time::timeout`]: https://docs.rs/tokio/latest/tokio/time/fn.timeout.html
pub trait Log: Send + Sync + Sized {
    /// Returns the same log, whose futures complete as soon as events are ordered.
    ///
    /// They do not wait until the events are durable, so nothing that depends on them can leave the
    /// process. A log that is connected to that of another host returns itself.
    #[must_use]
    fn ordered(&self) -> Self;

    /// Returns the current events, or those after a position, whose keys start with one of
    /// `prefixes`.
    ///
    /// Without `after`, the page contains every current event, and may be empty. With `after`, it
    /// contains the events that follow this position, whether current or not, and the call waits
    /// until there is one. If there are many, the page contains the first of them.
    ///
    /// The current events are never those of an earlier position than one that this log or a clone has
    /// returned before the call.
    ///
    /// Reading after the position of the previous page returns every event once:
    ///
    /// ```
    /// # use locket_core::{Event, Key, Log};
    /// # async fn follow(log: impl Log, handle: impl Fn(Event)) {
    /// let mut after = None;
    /// loop {
    ///     let page = log.read(&[Key::ALL], after).await;
    ///     page.events.into_iter().for_each(&handle);
    ///     after = Some(page.position);
    /// }
    /// # }
    /// ```
    fn read(&self, prefixes: &[Key], after: Option<Position>) -> impl Future<Output = Page> + Send;

    /// Appends all events of `batch`, or none, and returns the position of the last one.
    ///
    /// Appending a batch again returns its position. A batch without events returns the position up
    /// to which what it has read is unchanged.
    ///
    /// # Errors
    ///
    /// Returns an error if the batch conflicts with a later event, if the log does not have a blob that
    /// it references, or if it is too large.
    fn append(&self, batch: Batch) -> impl Future<Output = Result<Position, AppendError>> + Send;

    /// Stores a blob and returns its digest.
    ///
    /// # Errors
    ///
    /// Returns the error of `contents` if it can't be read to its end, or that of the storage.
    fn store(
        &self,
        contents: impl AsyncRead + Send,
    ) -> impl Future<Output = io::Result<Digest>> + Send;

    /// Returns the contents of a blob from a byte on, or `None` if the log does not have it.
    ///
    /// Reading fails if the log becomes unavailable. A caller that has read a part continues after it
    /// with another `load`. If `offset` is 0, reading also fails at the end, with `InvalidData`, if the
    /// contents do not have the digest. Before the end, they are not verified. Dropping them ends the
    /// transfer.
    fn load(
        &self,
        digest: Digest,
        offset: u64,
    ) -> impl Future<Output = Option<impl AsyncRead + Send>> + Send;
}

/// Events in the order of their positions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    /// The events.
    pub events: Vec<Event>,
    /// The position up to which the log has been read.
    pub position: Position,
}

/// Events that are appended together, computed from the log as it was at a position.
///
/// The batch *conflicts* if the log has an event after this position whose key is in `events`, or
/// starts with a key in `reads`. It can also conflict if it is appended a long time after the log was
/// read, since the log deletes events.
///
/// # Examples
///
/// ```
/// # use locket_core::{Batch, FailedUnit, Log, Outcome, Page, Switched};
/// # async fn example(log: impl Log, page: Page) -> Result<(), locket_core::AppendError> {
/// let mut batch = Batch::after(page.position);
/// batch.publish("server", Some(&Switched { number: 42, outcome: Outcome::Switched }));
/// batch.publish::<FailedUnit>("server/stalwart.service", None);
/// log.append(batch).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Batch {
    /// A random number that identifies the batch. Two batches with the same contents are different.
    pub id: u128,
    /// The position up to which the log had been read.
    pub after: Position,
    /// The call that computed the batch, if it was one of an app.
    pub call: Option<Call>,
    /// The keys and prefixes that the events depend on.
    pub reads: BTreeSet<Key>,
    /// The values to set, or to remove if they are `None`.
    pub events: BTreeMap<Key, Option<Encoded>>,
}

impl Batch {
    /// Creates an empty batch, computed from the log as it was at `position`.
    #[must_use]
    pub fn after(position: Position) -> Self {
        Self {
            id: rand::random(),
            after: position,
            call: None,
            reads: BTreeSet::new(),
            events: BTreeMap::new(),
        }
    }

    /// Sets the value `id` of the type `T`, or removes it.
    ///
    /// It replaces what the batch already contains for the same key.
    pub fn publish<T: Record>(&mut self, id: impl Display, value: Option<&T>) {
        self.events.insert(T::key(id), value.map(Encoded::new));
    }
}

/// Makes the values of the type `T` below `prefix` equal to `values`, which are given by their ids.
///
/// If the log refuses them for another reason than a conflict, none of them changes.
pub async fn publish<T: Record>(log: &impl Log, prefix: &str, values: BTreeMap<String, T>) {
    loop {
        let page = log.read(&[T::key(prefix)], None).await;
        let batch = changes(&page, &values);
        if batch.events.is_empty() {
            return;
        }
        match log.append(batch).await {
            Err(AppendError::Conflict) => {}
            Err(error) => return tracing::error!("an event is not published: {error}"),
            Ok(_) => return,
        }
    }
}

fn changes<T: Record>(current: &Page, values: &BTreeMap<String, T>) -> Batch {
    let mut batch = Batch::after(current.position);
    for (id, value) in values {
        batch.publish(id, Some(value));
    }
    for Event { key, value, .. } in &current.events {
        match batch.events.get(key) {
            Some(new) if new == value => drop(batch.events.remove(key)),
            None => drop(batch.events.insert(key.clone(), None)),
            _ => {}
        }
    }
    batch
}

/// Writes all contents of a blob to what `create` returns, or returns `None` if the log does not have
/// the blob.
///
/// If reading fails, the blob is loaded again, into what another call of `create` returns. So the
/// contents that are returned are complete and have the digest.
///
/// # Errors
///
/// Returns the error of `create`, that of writing, or `InvalidData` if the contents do not have the
/// digest.
pub async fn load_into<W: AsyncWrite + Unpin>(
    log: &impl Log,
    digest: Digest,
    create: impl Fn() -> io::Result<W>,
) -> io::Result<Option<W>> {
    let mut part = vec![0; 1 << 16];
    loop {
        let Some(contents) = log.load(digest, 0).await else { return Ok(None) };
        let (mut contents, mut to) = (pin!(contents), create()?);
        let error = loop {
            match contents.read(&mut part).await {
                Ok(0) => {
                    to.flush().await?;
                    return Ok(Some(to));
                }
                Ok(size) => to.write_all(&part[..size]).await?,
                Err(error) if error.kind() == io::ErrorKind::InvalidData => return Err(error),
                Err(error) => break error,
            }
        };
        tracing::warn!("the blob {digest} is loaded again: {error}");
        sleep(Duration::from_secs(1)).await;
    }
}

/// Repeats `operation` each second until it succeeds.
///
/// The journal gets each cause of a failure once, after `problem`.
pub async fn retry<T, F: Future<Output = io::Result<T>>>(
    problem: &str,
    operation: impl Fn() -> F,
) -> T {
    let mut causes = HashSet::new();
    loop {
        match operation().await {
            Ok(value) => return value,
            Err(error) => {
                let cause = error.source().map_or_else(|| error.to_string(), ToString::to_string);
                if causes.insert(cause.clone()) {
                    tracing::warn!("{problem}: {cause}");
                }
            }
        }
        sleep(Duration::from_secs(1)).await;
    }
}

/// An error returned when the log rejects a [`Batch`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum AppendError {
    /// The batch was computed from an earlier state of the log. The caller reads again, and decides
    /// again what it appends: it does not follow that a key has changed.
    #[error("the batch was computed from an earlier state of the log")]
    Conflict,
    /// The log does not have a blob that the batch references.
    #[error("the blob {0} is not stored")]
    MissingBlob(Digest),
    /// The value of the key is larger than 1 MiB, or the batch is larger than 8 MiB.
    ///
    /// Larger contents are stored as blobs.
    #[error("the value of `{0}` is larger than 1 MiB, or the batch is larger than 8 MiB")]
    TooLarge(Key),
}
