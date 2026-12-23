//! [`Database`], the database's operations through `locket:database`, and on top of it [`Topic`],
//! [`Pages`] and [`Followed`]: a topic typed by its event, its pages one after another, and the
//! table they fold to, as `schema` defines them for any [`schema::database::Database`]. Also
//! [`Contents`], a file's bytes, and the [`Writer`] that writes them.

use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBuilder};
use schema::database::{Conflict, Expected, File, Hash, Page, Position, Put, Record, Start};
use schema::{Caller, Placement, TopicName};
use wit_bindgen::{FutureReader, FutureWriter, StreamReader, StreamWriter};

use crate::bindings::{wit_future, wit_stream};
use crate::database::{read, types, write};
use crate::{Error, Result};

/// The topic of `E`, accessed by the component through `locket:database`.
pub type Topic<E> = schema::database::Topic<E, Database>;

/// The pages of a topic, read through `locket:database`.
pub type Pages = schema::database::Pages<Database>;

/// The topic of `E`, folded from its pages to its current state and kept up to date.
pub type Followed<E> = schema::database::Followed<E, Database>;

/// How a file's bytes ended: `ok`, or why they are incomplete, as the WIT carries it.
pub type End = schema::Result<()>;

/// The waits between attempts to read while the database does not answer: from a quarter of a
/// second, doubling to ten seconds, without end.
const WAITS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(250))
    .with_max_delay(Duration::from_secs(10))
    .without_max_times();

/// The database as accessed by the component: `append`, `next` and `file` of `locket:database`.
///
/// The component reads and writes its own topics, those its `component.toml` declares, and is
/// refused any other.
#[derive(Debug, Clone, Copy, Default)]
pub struct Database;

impl schema::database::Database for Database {
    type Contents = Contents;

    /// Appends `puts` to `topic` through `locket:database`.
    ///
    /// # Errors
    ///
    /// Returns [`schema::Error::Reject`] if the topic is not the component's, the
    /// topic does not take a put's key from its host, or a put exceeds the database's limits.
    /// Returns [`schema::Error::Retry`] if the database did not answer, in which case the batch may
    /// still have been appended.
    async fn append(
        &self,
        topic: &TopicName,
        puts: Vec<Put<Contents>>,
        cause: Option<Position>,
    ) -> schema::Result<std::result::Result<Position, Conflict>> {
        let puts = puts.into_iter().map(|put| write::Put {
            key: put.key,
            value: put.value,
            file: put.file.map(Contents::into_parts),
            expected: put.expected.map(|expected| match expected {
                Expected::Absent => write::Expected::Absent,
                Expected::Newest(position) => write::Expected::Newest(position.into()),
            }),
        });
        let cause = cause.map(u64::from);
        let appended = write::append(topic.to_string(), puts.collect(), cause).await?;
        Ok(appended.map(Position::from).map_err(|conflict| Conflict {
            index: conflict.index,
            newest: conflict.newest.map(Position::from),
        }))
    }

    /// Reads a page through `locket:database`, again after a wait while it does not answer.
    ///
    /// # Errors
    ///
    /// Returns [`schema::Error::Reject`] if the topic is not the component's, or the
    /// database does not have the position `start` names.
    async fn next(
        &self,
        topic: &TopicName,
        key: Option<&str>,
        start: Start,
    ) -> schema::Result<Page> {
        let mut waits = WAITS.build();
        loop {
            let start = match start {
                Start::All => read::Start::All,
                Start::Newest => read::Start::Newest,
                Start::After(position) => read::Start::After(position.into()),
            };
            match read::next(topic.to_string(), key.map(str::to_owned), start).await {
                Err(error) if error.is_transient() => {
                    crate::sleep(waits.next().expect("the waits are without end")).await;
                }
                answer => return page_of(answer?),
            }
        }
    }

    /// Reads a file through `locket:database`.
    ///
    /// # Errors
    ///
    /// Returns [`schema::Error::Reject`] if the topic is not the component's, or its
    /// event at `position` has no file, or none any more.
    async fn file(&self, topic: &TopicName, position: Position) -> schema::Result<Contents> {
        let (stream, end) = read::file(topic.to_string(), position.into()).await?;
        Ok(Contents { stream, end })
    }

    /// Writes a report of the event to standard error.
    fn undecodable(topic: &TopicName, position: Position, error: &postcard::Error) {
        eprintln!("the event of `{topic}` at {position} is not its type: {error}");
    }
}

/// A file's bytes: chunks, then how they ended. Written into a put, or read from the database.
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

    /// Returns every byte, once they have ended complete.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Request`] with the error of the writer or the database if the bytes ended
    /// incomplete, or do not match their hash: [`Error::Unfinished`] as `reject` where the writer
    /// was dropped before it finished.
    pub async fn collect(self) -> Result<Vec<u8>> {
        let bytes = self.stream.collect().await;
        self.end.await?;
        Ok(bytes)
    }

    /// Returns the stream of bytes and the future of their end, to read them a chunk at a time or
    /// to pass to another interface that takes a stream, such as the body of a `wasi:http`
    /// response.
    pub fn into_parts(self) -> (StreamReader<u8>, FutureReader<End>) {
        (self.stream, self.end)
    }
}

/// Returns the end of contents whose writer was dropped before it finished.
fn unfinished() -> End {
    Err(Error::Unfinished.into())
}

/// The writer of a file's bytes: chunk by chunk, then their end.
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
    /// Returns [`Error::Unread`] if the reader stopped reading.
    pub async fn write(&mut self, chunk: Vec<u8>) -> Result<()> {
        if self.stream.write_all(chunk).await.is_empty() {
            Ok(())
        } else {
            Err(Error::Unread)
        }
    }

    /// Ends the bytes as complete.
    pub async fn finish(self) {
        let Writer { stream, end } = self;
        drop(stream);
        drop(end.write(Ok(())).await);
    }
}

/// Converts `page` to the database's own type.
///
/// # Errors
///
/// Returns the errors of [`record_of`].
fn page_of(page: read::Page) -> schema::Result<Page> {
    let events = page.events.into_iter().map(record_of);
    Ok(Page {
        events: events.collect::<schema::Result<_>>()?,
        next: page.next.into(),
        last: page.last,
    })
}

/// Converts `event` to the database's own type.
///
/// # Errors
///
/// Returns [`schema::Error::Reject`] for an event whose writer is not a valid component and host
/// name, whose file's hash is not 32 bytes, or whose time is before the Unix epoch or out of
/// range.
fn record_of(event: types::Event) -> schema::Result<Record> {
    let by = match event.by {
        types::Caller::Component(types::Placement { component, host }) => {
            Caller::Component(Placement {
                component: component.parse()?,
                host: host.parse()?,
            })
        }
        types::Caller::User(types::User { user, host }) => Caller::User {
            user: user.parse()?,
            host: host.parse()?,
        },
    };
    let file = match event.file {
        Some(file) => Some(File {
            hash: Hash::try_from(&file.hash[..])?,
            size: file.size,
        }),
        None => None,
    };
    Ok(Record {
        position: event.position.into(),
        key: event.key,
        value: event.value,
        file,
        by,
        time: schema::database::millis(event.time.seconds, event.time.nanoseconds)?,
        cause: event.cause.map(Position::from),
    })
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use wasip3::clocks::system_clock::Instant;

    use super::*;

    /// Returns an event by `by` at `seconds`, with a file of `hash`, as read through
    /// `locket:database`.
    fn event(by: types::Caller, seconds: i64, hash: Vec<u8>) -> types::Event {
        types::Event {
            position: 3,
            key: None,
            value: None,
            file: Some(types::File { hash, size: 1 }),
            by,
            time: Instant {
                seconds,
                nanoseconds: 250_000_000,
            },
            cause: Some(2),
        }
    }

    /// Returns the user `alice` of `laptop`.
    fn alice() -> types::Caller {
        types::Caller::User(types::User {
            user: "alice".to_owned(),
            host: "laptop".to_owned(),
        })
    }

    #[test]
    fn an_event_is_read_with_its_writer_file_cause_and_time_in_milliseconds() {
        let hash = Hash::of(b"a");
        let read = record_of(event(alice(), 2, hash.0.to_vec()));
        let expected = Record {
            position: Position::from(3),
            key: None,
            value: None,
            file: Some(File { hash, size: 1 }),
            by: Caller::User {
                user: "alice".parse().expect("a user"),
                host: "laptop".parse().expect("a host"),
            },
            time: 2250,
            cause: Some(Position::from(2)),
        };
        assert_matches!(read, Ok(read) if read == expected);
    }

    #[test]
    fn an_event_whose_writer_file_or_time_does_not_parse_is_refused() {
        let unnamed = types::Caller::Component(types::Placement {
            component: "Not a name".to_owned(),
            host: "cloud".to_owned(),
        });
        let hash = || Hash::of(b"a").0.to_vec();
        for event in [
            event(unnamed, 2, hash()),
            event(alice(), 2, vec![0; 31]),
            event(alice(), -1, hash()),
        ] {
            assert_matches!(record_of(event), Err(schema::Error::Reject(_)));
        }
    }
}
