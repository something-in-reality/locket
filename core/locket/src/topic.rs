//! [`Database`], the database through `locket:database`, the types of `schema` for it, and
//! [`Contents`], the bytes of a file.

use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBuilder, Retryable as _};
use schema::database::{
    Conflict, Database as _, Expected, File, Hash, Page, Position, Put, Record, Start,
};
use schema::{Caller, Placement, TopicName, Transient as _};
use wit_bindgen::{FutureReader, FutureWriter, StreamReader, StreamResult, StreamWriter};

use crate::bindings::{wit_future, wit_stream};
use crate::database::{read, types, write};
use crate::{Error, Result};

pub type Topic<E> = schema::database::Topic<E, Database>;

pub type Pages = schema::database::Pages<Database>;

pub type Followed<E> = schema::database::Followed<E, Database>;

/// How a file's bytes ended: `ok`, or why they are incomplete.
pub type End = schema::Result<()>;

/// The waits between attempts to read while the database does not answer.
const WAITS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(250))
    .with_max_delay(Duration::from_secs(10))
    .without_max_times();

/// The database as the component reaches it: its own topics, those that its `component.toml`
/// declares.
#[derive(Debug, Clone, Copy, Default)]
pub struct Database;

impl schema::database::Database for Database {
    type Contents = Contents;

    /// The batch may have been appended where the database did not answer.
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

    /// Asks again for as long as the database does not answer.
    async fn next(
        &self,
        topic: &TopicName,
        key: Option<&str>,
        start: Start,
    ) -> schema::Result<Page> {
        let read = || {
            let start = match start {
                Start::All => read::Start::All,
                Start::Newest => read::Start::Newest,
                Start::After(position) => read::Start::After(position.into()),
            };
            read::next(topic.to_string(), key.map(str::to_owned), start)
        };
        let read = read.retry(WAITS).sleep(crate::sleep);
        page_of(read.when(schema::Error::is_transient).await?)
    }

    async fn file(
        &self,
        topic: &TopicName,
        position: Position,
        start: u64,
    ) -> schema::Result<Contents> {
        let (stream, end) = read::file(topic.to_string(), position.into(), start).await?;
        Ok(Contents { stream, end })
    }

    fn undecodable(topic: &TopicName, position: Position, error: &postcard::Error) {
        eprintln!("the event of `{topic}` at {position} is not its type: {error}");
    }
}

/// The bytes of each read of a file.
const CHUNK: usize = 64 * 1024;

impl Database {
    /// Hands the bytes of `file`, the file of the event of `topic` at `position`, to `take`, chunk
    /// by chunk. A transfer that is interrupted goes on where it stopped, once the database
    /// answers. Returns once the whole is verified against the file's hash.
    pub async fn download(
        &self,
        topic: &TopicName,
        position: Position,
        file: &File,
        mut take: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let mut hasher = blake3::Hasher::new();
        let mut waits = WAITS.build();
        while let Err(error) = self.transfer(topic, position, &mut hasher, &mut take).await {
            let wait = waits.next().filter(|_| error.is_transient());
            crate::sleep(wait.ok_or(error)?).await;
        }
        if Hash::from(hasher.finalize()) == file.hash {
            return Ok(());
        }
        let damaged = format!("the file {} is damaged", file.hash);
        Err(schema::Error::Reject(damaged).into())
    }

    /// Hands the bytes that `hasher` has not taken yet to it and to `take`.
    async fn transfer(
        &self,
        topic: &TopicName,
        position: Position,
        hasher: &mut blake3::Hasher,
        take: &mut impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let Contents { mut stream, end } = self.file(topic, position, hasher.count()).await?;
        loop {
            let (read, chunk) = stream.read(Vec::with_capacity(CHUNK)).await;
            take(&chunk)?;
            hasher.update(&chunk);
            if !matches!(read, StreamResult::Complete(_)) {
                return Ok(end.await?);
            }
        }
    }
}

/// A file's bytes: chunks, then how they ended.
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
    /// Returns contents whose bytes the returned [`Writer`] writes. They end incomplete if that is
    /// dropped before it finishes.
    pub fn writer() -> (Contents, Writer) {
        let (stream, bytes) = wit_stream::new::<u8>();
        let (end, ended) = wit_future::new::<End>(unfinished);
        let contents = Contents {
            stream: bytes,
            end: ended,
        };
        (contents, Writer { stream, end })
    }

    /// Returns the stream of bytes and the future of their end, as other interfaces take them.
    pub fn into_parts(self) -> (StreamReader<u8>, FutureReader<End>) {
        (self.stream, self.end)
    }
}

fn unfinished() -> End {
    Err(Error::Unfinished.into())
}

/// The writer of a file's bytes.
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

fn page_of(page: read::Page) -> schema::Result<Page> {
    let events = page.events.into_iter().map(record_of);
    Ok(Page {
        events: events.collect::<schema::Result<_>>()?,
        next: page.next.into(),
        last: page.last,
    })
}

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
