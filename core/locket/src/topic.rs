//! [`Database`], the database through `locket:database`, the types of `schema` for it, and
//! [`Contents`], bytes with their end.

use std::time::{Duration, SystemTime};

use backon::{BackoffBuilder as _, ExponentialBuilder, Retryable as _};
use schema::database::{File, Hash, Id, Page, Position, Put, Read, Record, Start};
use schema::{Caller, Placement, TopicName, Transient as _};
use wasip3::random::random::get_random_u64;
use wit_bindgen::{FutureReader, FutureWriter, StreamReader, StreamResult, StreamWriter};

use crate::bindings::{wit_future, wit_stream};
use crate::database::{read, types, write};
use crate::{Error, Result};

pub type Topic<E> = schema::database::Topic<E, Database>;

pub type Pages = schema::database::Pages<Database>;

pub type Followed<E> = schema::database::Followed<E, Database>;

/// How bytes ended: `ok`, or why they are incomplete.
pub type End = schema::Result<()>;

/// The waits between attempts while the database does not answer.
const WAITS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(250))
    .with_max_delay(Duration::from_secs(10))
    .without_max_times();

/// The database as the component reaches it: its own topics, those that its host's `locket.components` declares.
#[derive(Debug, Clone, Copy, Default)]
pub struct Database;

impl Read for Database {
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
}

impl schema::database::Database for Database {
    async fn append(
        &self,
        topic: &TopicName,
        puts: Vec<Put>,
        cause: Option<Position>,
    ) -> schema::Result<Position> {
        let puts = puts.into_iter().map(|put| write::Put {
            key: put.key,
            value: put.value,
            file: put.file.map(|file| types::File {
                id: (file.id.0, file.id.1),
                hash: file.hash.0.to_vec(),
                size: file.size,
            }),
        });
        let puts: Vec<write::Put> = puts.collect();
        let Id(time, number) = Id::new(SystemTime::now(), get_random_u64());
        let append = || {
            let cause = cause.map(u64::from);
            write::append((time, number), topic.to_string(), puts.clone(), cause)
        };
        let append = append.retry(WAITS).sleep(crate::sleep);
        Ok(append.when(schema::Error::is_transient).await?.into())
    }
}

/// The bytes of each read of a file.
const CHUNK: usize = 64 * 1024;

impl Database {
    /// Stores `contents`, for an event to name within a week.
    pub async fn store(&self, contents: Contents) -> schema::Result<File> {
        file_of(write::store(contents.into_parts()).await?)
    }

    /// Returns the bytes of the file of the event of `topic` at `position`, from the byte `start`. From 0
    /// they are verified as they are read.
    pub async fn file(
        &self,
        topic: &TopicName,
        position: Position,
        start: u64,
    ) -> schema::Result<Contents> {
        let (stream, end) = read::file(topic.to_string(), position.into(), start).await?;
        Ok(Contents { stream, end })
    }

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

/// Bytes, such as those of a file: chunks, then how they ended.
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

/// The writer of [`Contents`].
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

fn file_of(file: types::File) -> schema::Result<File> {
    Ok(File {
        id: Id(file.id.0, file.id.1),
        hash: Hash::try_from(&file.hash[..])?,
        size: file.size,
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
    Ok(Record {
        position: event.position.into(),
        key: event.key,
        value: event.value,
        file: event.file.map(file_of).transpose()?,
        by,
        time: schema::database::millis(event.time.seconds, event.time.nanoseconds)?,
        cause: event.cause.map(Position::from),
    })
}
