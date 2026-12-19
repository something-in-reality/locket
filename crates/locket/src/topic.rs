//! [`Database`], the database's operations through `locket:database`, and on top of it [`Topic`],
//! [`Subscription`] and [`Followed`]: a topic typed by its event, as `schema` defines them for any
//! [`schema::database::Database`]. Also [`Contents`], a body's bytes, and the [`Writer`] that
//! writes them.

use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use futures::Stream;
use schema::database::{Body, Conflict, Expected, Hash, Item, Offset, Put, Record, Start};
use schema::{Error, Placement, Principal, Result, Site, TopicName};
use wit_bindgen::{
    FutureReader, FutureWriter, JoinHandle, StreamReader, StreamResult, StreamWriter,
};

use crate::bindings::{wit_future, wit_stream};
use crate::database as wit;

/// The topic of `E`, accessed by the component through `locket:database`.
pub type Topic<E> = schema::database::Topic<E, Database>;

/// A subscription to the topic of `E` through `locket:database`.
pub type Subscription<E> = schema::database::Subscription<E, Database>;

/// A subscription to the topic of `E` through `locket:database`, and the table it folds.
pub type Followed<E> = schema::database::Followed<E, Database>;

/// How a body's bytes ended: `ok`, or why they are incomplete.
pub type End = Result<()>;

/// The number of bytes that [`Contents::read`] asks for at a time.
const CHUNK: usize = 64 * 1024;

/// The database as accessed by the component: `append`, `subscribe` and `read` of
/// `locket:database`.
///
/// The component's grant names each topic and whether the component may write it; the database
/// refuses any operation that the grant does not allow. A subscription returns once the database
/// admits it; if the instance serving it is lost, the database resumes it without repeating any
/// item.
#[derive(Debug, Clone, Copy, Default)]
pub struct Database;

impl schema::database::Database for Database {
    type Error = Error;
    type Items = Items;
    type Contents = Contents;

    /// Appends `batch` through `locket:database`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] if the component has no grant to write a put's topic, may not
    /// write a put's key, or a put exceeds the database's limits. Returns [`Error::Retry`] if the
    /// primary did not answer, in which case the batch may still have been appended, or if it
    /// refused the batch by an older declaration than the one stored on the component's host.
    async fn append(
        &self,
        batch: Vec<Put<Contents>>,
    ) -> Result<std::result::Result<Offset, Conflict>> {
        let batch = batch.into_iter().map(|put| wit::Put {
            topic: put.topic.to_string(),
            key: put.key,
            value: put.value,
            body: put.body.map(Contents::into_parts),
            expected: put.expected.map(|expected| match expected {
                Expected::Absent => wit::Expected::Absent,
                Expected::Newest(offset) => wit::Expected::Newest(offset.into()),
            }),
        });
        let appended = wit::append(batch.collect()).await?;
        Ok(appended.map(Offset::from).map_err(|conflict| Conflict {
            index: conflict.index,
            newest: conflict.newest.map(Offset::from),
        }))
    }

    /// Subscribes through `locket:database`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] if the component has no grant to read the topic in a
    /// declaration at least as new as the one stored on its host.
    async fn subscribe(&self, topic: &TopicName, key: Option<&str>, start: Start) -> Result<Items> {
        let start = match start {
            Start::All => wit::Start::All,
            Start::Newest => wit::Start::Newest,
            Start::After(offset) => wit::Start::After(offset.into()),
        };
        let key = key.map(str::to_owned);
        let (items, end) = wit::subscribe(topic.to_string(), key, start).await?;
        Ok(Items {
            topic: topic.clone(),
            read: Some(read(items)),
            end: Some(Box::pin(end.into_future())),
        })
    }

    /// Reads a body through `locket:database`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] if no event the component may read names the body.
    async fn read(&self, hash: &Hash) -> Result<Contents> {
        let (stream, end) = wit::read(hash.0.to_vec()).await?;
        Ok(Contents { stream, end })
    }

    /// Writes a report of the event to standard error.
    fn undecodable(topic: &TopicName, bookmark: Offset, error: &postcard::Error) {
        eprintln!("an event of `{topic}` at or before {bookmark} is not its type: {error}");
    }

    fn is_transient(error: &Error) -> bool {
        error.is_transient()
    }
}

/// A body's bytes: chunks, then how they ended. Written into a put, or read from the database.
pub struct Contents {
    stream: StreamReader<u8>,
    end: FutureReader<End>,
}

impl std::fmt::Debug for Contents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Contents").finish_non_exhaustive()
    }
}

impl Contents {
    /// Returns contents whose bytes the returned [`Writer`] writes. The contents are complete only
    /// once the writer finishes; dropped before it does, they end incomplete.
    pub fn writer() -> (Contents, Writer) {
        let (stream, bytes) = wit_stream::new::<u8>();
        let (end, ended) = wit_future::new::<End>(unfinished);
        let contents = Contents {
            stream: bytes,
            end: ended,
        };
        (contents, Writer { stream, end })
    }

    /// Returns contents of `bytes`, which a task of the component writes.
    pub fn bytes(bytes: Vec<u8>) -> Contents {
        let (contents, mut writer) = Contents::writer();
        let written: JoinHandle<()> = wit_bindgen::spawn_local(async move {
            if writer.write(bytes).await.is_ok() {
                writer.finish().await;
            }
        });
        drop(written);
        contents
    }

    /// Returns the next chunk, or `None` once the bytes have ended. Call
    /// [`finish`](Contents::finish) to find out whether they were complete.
    pub async fn read(&mut self) -> Option<Vec<u8>> {
        loop {
            let (result, chunk) = self.stream.read(Vec::with_capacity(CHUNK)).await;
            if !chunk.is_empty() {
                return Some(chunk);
            }
            if matches!(result, StreamResult::Dropped | StreamResult::Cancelled) {
                return None;
            }
        }
    }

    /// Returns how the bytes ended.
    ///
    /// # Errors
    ///
    /// Returns the error of the writer or the database if they ended incomplete, or do not match
    /// their hash.
    pub async fn finish(self) -> Result<()> {
        drop(self.stream);
        self.end.await
    }

    /// Returns every byte, once they have ended.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Contents::finish`].
    pub async fn collect(mut self) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        while let Some(chunk) = self.read().await {
            bytes.extend_from_slice(&chunk);
        }
        self.finish().await?;
        Ok(bytes)
    }

    /// Returns the stream of bytes and the future of their end, to pass to another interface that
    /// takes a stream, such as the body of a `wasi:http` response.
    pub fn into_parts(self) -> (StreamReader<u8>, FutureReader<End>) {
        (self.stream, self.end)
    }
}

/// Returns the end of contents whose writer was dropped before it finished.
fn unfinished() -> End {
    let reason = "the body's writer was dropped unfinished";
    Err(Error::Reject(reason.to_owned()))
}

/// The writer of a body's bytes: chunk by chunk, then their end.
pub struct Writer {
    stream: StreamWriter<u8>,
    end: FutureWriter<End>,
}

impl std::fmt::Debug for Writer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Writer").finish_non_exhaustive()
    }
}

impl Writer {
    /// Writes `chunk`, and returns once the reader has taken it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] if the reader stopped reading.
    pub async fn write(&mut self, chunk: Vec<u8>) -> Result<()> {
        if self.stream.write_all(chunk).await.is_empty() {
            Ok(())
        } else {
            Err(Error::Retry("the body's reader stopped reading".to_owned()))
        }
    }

    /// Ends the bytes as complete.
    pub async fn finish(self) {
        let Writer { stream, end } = self;
        drop(stream);
        drop(end.write(Ok(())).await);
    }
}

/// The items of a subscription through `locket:database`: each [`Item`], then the error that
/// ended the subscription, if there was one.
///
/// The read of an item is kept across calls, so a read dropped before it returns loses no item.
pub struct Items {
    topic: TopicName,
    /// The read of the next item, or `None` once the items have ended.
    read: Option<Read>,
    /// How the subscription ended, read once its items have ended.
    end: Option<Pin<Box<<FutureReader<End> as IntoFuture>::IntoFuture>>>,
}

/// The read of a stream's next item, which returns the stream and the item, or `None` at the end
/// of the stream.
type Read = Pin<Box<dyn Future<Output = (StreamReader<wit::Item>, Option<wit::Item>)> + Send>>;

/// Returns the read of the next item of `items`.
fn read(mut items: StreamReader<wit::Item>) -> Read {
    Box::pin(async move {
        let item = items.next().await;
        (items, item)
    })
}

impl std::fmt::Debug for Items {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Items")
            .field("topic", &self.topic)
            .finish_non_exhaustive()
    }
}

impl Stream for Items {
    type Item = Result<Item>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Item>>> {
        let this = self.get_mut();
        if let Some(reading) = &mut this.read {
            let (items, item) = ready!(reading.as_mut().poll(cx));
            this.read = None;
            if let Some(item) = item {
                this.read = Some(read(items));
                return Poll::Ready(Some(item_of(&this.topic, item)));
            }
        }
        if let Some(end) = &mut this.end {
            let ended = ready!(end.as_mut().poll(cx));
            this.end = None;
            if let Err(refusal) = ended {
                return Poll::Ready(Some(Err(refusal)));
            }
        }
        Poll::Ready(None)
    }
}

/// Converts `item` of `topic` to the database's own type.
///
/// # Errors
///
/// Returns [`Error::Reject`] for an event whose author is not a valid component and site name,
/// whose body's hash is not 32 bytes, or whose time is before the Unix epoch or out of range.
fn item_of(topic: &TopicName, item: wit::Item) -> Result<Item> {
    let event = match item {
        wit::Item::Bookmark(offset) => return Ok(Item::Bookmark(offset.into())),
        wit::Item::Event(event) => event,
    };
    let author = match event.author {
        wit::Principal::Component(placement) => Principal::Component(Placement {
            component: placement.component.parse()?,
            site: match placement.site {
                wit::Site::Host(host) => Site::Host(host.parse()?),
                wit::Site::Operator => Site::Operator,
            },
        }),
        wit::Principal::Operator => Principal::Operator,
    };
    let body = match event.body {
        Some(body) => Some(Body {
            hash: Hash::try_from(&body.hash[..])?,
            size: body.size,
        }),
        None => None,
    };
    let refused = || Error::Reject(format!("invalid event time: {:?}", event.time));
    let seconds = u64::try_from(event.time.seconds).map_err(|_| refused())?;
    let milliseconds = u64::from(event.time.nanoseconds / 1_000_000);
    let time = (seconds.checked_mul(1000))
        .and_then(|time| time.checked_add(milliseconds))
        .ok_or_else(refused)?;
    Ok(Item::Event(Record {
        topic: topic.clone(),
        offset: event.offset.into(),
        key: event.key,
        value: event.value,
        body,
        author,
        time,
    }))
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use schema::Event as _;
    use schema::kernel::Status;
    use wasip3::clocks::system_clock::Instant;

    use super::*;

    /// Returns an event by `author` at `seconds`, as yielded by `locket:database`.
    fn event(author: wit::Principal, seconds: i64, hash: Vec<u8>) -> wit::Item {
        wit::Item::Event(wit::Event {
            offset: 3,
            key: None,
            value: None,
            body: Some(wit::Body { hash, size: 1 }),
            author,
            time: Instant {
                seconds,
                nanoseconds: 250_000_000,
            },
        })
    }

    #[test]
    fn an_event_is_read_with_its_author_body_and_time_in_milliseconds() {
        let hash = Hash::of(b"a");
        let read = item_of(
            &Status::TOPIC,
            event(wit::Principal::Operator, 2, hash.0.to_vec()),
        );
        let read = read.expect("an event");
        let Item::Event(record) = read else {
            panic!("an event: {read:?}");
        };
        let body = Some(Body { hash, size: 1 });
        assert_eq!(
            (record.author, record.body, record.time),
            (Principal::Operator, body, 2250)
        );
    }

    #[test]
    fn an_event_whose_author_body_or_time_does_not_parse_is_refused() {
        let unnamed = wit::Principal::Component(wit::Placement {
            component: "Not a name".to_owned(),
            site: wit::Site::Host("cloud".to_owned()),
        });
        let hash = || Hash::of(b"a").0.to_vec();
        let refused = [
            item_of(&Status::TOPIC, event(unnamed, 2, hash())),
            item_of(
                &Status::TOPIC,
                event(wit::Principal::Operator, 2, vec![0; 31]),
            ),
            item_of(&Status::TOPIC, event(wit::Principal::Operator, -1, hash())),
            item_of(
                &Status::TOPIC,
                event(wit::Principal::Operator, i64::MAX, hash()),
            ),
        ];
        for read in refused {
            assert_matches!(read, Err(Error::Reject(_)));
        }
    }
}
