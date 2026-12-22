//! [`Database`]: the database as a component of this kernel reaches it, through the connections of
//! its `locket:database/read` and `locket:database/write` to the host that runs `database`.

use std::fmt;
use std::sync::{Arc, Weak};
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBuilder};
use bytes::Bytes;
use futures::stream::BoxStream;
use schema::database::{Append, Conflict, Next, Page, Position, Put, ReadFile, Start};
use schema::{Name, Request, Result, TopicName};

use crate::Message;
use crate::inner::{Connected, Inner};
use crate::refused::Refused;

/// The waits between attempts to read while the database does not answer: from a quarter of a
/// second, doubling to ten seconds, without end.
const WAITS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(250))
    .with_max_delay(Duration::from_secs(10))
    .without_max_times();

/// The database as a component of a kernel reaches it: the component writes what is appended, and
/// its connections admit each call. It does not keep the kernel running: once that stops, each
/// call fails.
#[derive(Clone)]
pub struct Database {
    kernel: Weak<Inner>,
    component: Name,
}

impl fmt::Debug for Database {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Database")
            .field("component", &self.component)
            .finish_non_exhaustive()
    }
}

impl Database {
    /// Returns the database as the component `component` of `kernel` reaches it.
    pub(crate) fn new(kernel: &Arc<Inner>, component: &Name) -> Database {
        Database {
            kernel: Arc::downgrade(kernel),
            component: component.clone(),
        }
    }

    /// Sends `request` to the database and returns the response.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Connected::call`], and the database's.
    async fn call<R: Request>(
        &self,
        request: impl Into<Message<R>>,
    ) -> Result<Message<R::Response>> {
        let request = request.into().map(|value| schema::encode(&value));
        let target = Connected::new(self.kernel.clone(), self.component.clone(), R::INTERFACE);
        let response = target.call(R::FUNCTION, request).await?;
        Ok(response.try_map(|value| schema::decode(&value))?)
    }

    /// Returns whether the kernel runs.
    fn runs(&self) -> bool {
        let kernel = self.kernel.upgrade();
        kernel.is_some_and(|kernel| !kernel.is_stopped())
    }
}

impl schema::database::Database for Database {
    type Contents = BoxStream<'static, Result<Bytes>>;

    async fn append(
        &self,
        topic: &TopicName,
        puts: Vec<Put<Self::Contents>>,
        cause: Option<Position>,
    ) -> Result<std::result::Result<Position, Conflict>> {
        let mut streams = Vec::new();
        let puts = (puts.into_iter()).map(|put| put.map_file(|file| streams.push(file)));
        let value = Append {
            topic: topic.to_string(),
            puts: puts.collect(),
            cause,
        };
        Ok(self.call::<Append>(Message { value, streams }).await?.value)
    }

    async fn next(&self, topic: &TopicName, key: Option<&str>, start: Start) -> Result<Page> {
        let mut waits = WAITS.build();
        loop {
            let request = Next {
                topic: topic.to_string(),
                key: key.map(str::to_owned),
                start,
            };
            match self.call(request).await {
                Err(error) if error.is_transient() && self.runs() => {
                    tracing::debug!("failed to read `{topic}`: {error}");
                    let wait = waits.next().expect("the waits are without end");
                    tokio::time::sleep(wait).await;
                }
                answer => return Ok(answer?.value),
            }
        }
    }

    async fn file(&self, topic: &TopicName, position: Position) -> Result<Self::Contents> {
        let request = ReadFile {
            topic: topic.to_string(),
            position,
        };
        let streams = self.call(request).await?.streams;
        let file = streams.into_iter().next().ok_or(Refused::Streamless)?;
        Ok(file)
    }

    fn undecodable(topic: &TopicName, position: Position, error: &postcard::Error) {
        tracing::warn!("the event of `{topic}` at {position} is not its type: {error}");
    }
}
