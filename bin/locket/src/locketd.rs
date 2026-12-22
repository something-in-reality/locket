//! [`Locketd`]: the kernel of the machine the command runs on, asked as the user who runs the
//! command. Every other host is reached through it, and so is the database.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBuilder};
use bytes::Bytes;
use futures::stream::BoxStream;
use kernel::Message;
use parking_lot::Mutex;
use schema::database::{Append, Conflict, Database, Next, Page, Position, Put, ReadFile, Start};
use schema::declaration::Signed;
use schema::kernel::Declared;
use schema::{Error, Name, Request, Result, TopicName};

use crate::machine::Kernels;

/// The waits between attempts of a call that may pass later: from a quarter of a second, doubling to
/// ten seconds, without end.
pub(crate) const WAITS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(250))
    .with_max_delay(Duration::from_secs(10))
    .without_max_times();

/// The kernel of the machine the command runs on. Each call has a connection of its own.
#[derive(Clone)]
pub(crate) struct Locketd {
    kernels: Arc<dyn Kernels>,
    /// Why the database did not answer the last read, until it answers one.
    unanswered: Arc<Mutex<Option<String>>>,
}

impl fmt::Debug for Locketd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Locketd")
    }
}

impl Locketd {
    /// Returns the machine's own kernel, which `kernels` reach.
    pub(crate) fn new(kernels: Arc<dyn Kernels>) -> Locketd {
        Locketd {
            kernels,
            unanswered: Arc::default(),
        }
    }

    /// Returns `text`, which says that the database does not answer, with the reason where one is known.
    pub(crate) fn unanswered(&self, text: String) -> String {
        match &*self.unanswered.lock() {
            Some(why) => format!("{text}: {why}"),
            None => text,
        }
    }

    /// Sends `request` to the component of `host` that answers the user, or, without a host, to the
    /// one that answers for this machine, and returns its response.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Locketd::ask`].
    pub(crate) async fn call<R: Request>(
        &self,
        host: Option<&Name>,
        request: impl Into<Message<R>>,
    ) -> Result<Message<R::Response>> {
        self.ask(None, host, request.into()).await
    }

    /// Sends `request` to `component` of `host`, or, where that is `None`, to the one component that
    /// answers the user, and returns its response.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] if this machine's `locketd` does not answer, and the errors of
    /// [`net::local::request`].
    pub(crate) async fn ask<R: Request>(
        &self,
        component: Option<&Name>,
        host: Option<&Name>,
        request: Message<R>,
    ) -> Result<Message<R::Response>> {
        let connection = self.kernels.local().await;
        let connection = connection.map_err(|error| {
            Error::Retry(format!("this machine's `locketd` does not answer: {error}"))
        })?;
        net::local::request(connection, component, host, request).await
    }

    /// Returns the declaration that this machine runs, then a newer one whose format its kernel does
    /// not read, if any; with `after`, the digest of one, once the newest is another.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Locketd::call`].
    pub(crate) async fn declared(&self, after: Option<Vec<u8>>) -> Result<Vec<Signed>> {
        Ok(self.call(None, Declared { after }).await?.value)
    }
}

impl Database for Locketd {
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
        let request = Message::<Append> { value, streams };
        Ok(self.ask(None, None, request).await?.value)
    }

    async fn next(&self, topic: &TopicName, key: Option<&str>, start: Start) -> Result<Page> {
        let mut waits = WAITS.build();
        loop {
            let request = Next {
                topic: topic.to_string(),
                key: key.map(str::to_owned),
                start,
            };
            match self.call(None, request).await {
                Err(Error::Retry(why)) => {
                    *self.unanswered.lock() = Some(why);
                    let wait = waits.next().expect("the waits are without end");
                    tokio::time::sleep(wait).await;
                }
                answer => {
                    *self.unanswered.lock() = None;
                    return Ok(answer?.value);
                }
            }
        }
    }

    async fn file(&self, topic: &TopicName, position: Position) -> Result<Self::Contents> {
        let request = ReadFile {
            topic: topic.to_string(),
            position,
        };
        let streams = self.call(None, request).await?.streams;
        let file = streams.into_iter().next();
        file.ok_or_else(|| Error::Retry("the database answered no file".to_owned()))
    }

    fn undecodable(topic: &TopicName, position: Position, error: &postcard::Error) {
        tracing::warn!("the event of `{topic}` at {position} is not its type: {error}");
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use futures::FutureExt as _;
    use futures::future::BoxFuture;
    use identity::{RelayUrl, SecretKey};

    use super::*;
    use crate::machine::Connection;

    /// A machine whose `locketd` does not run.
    struct Stopped;

    impl Kernels for Stopped {
        fn local(&self) -> BoxFuture<'_, io::Result<Box<dyn Connection>>> {
            async { Err(io::ErrorKind::ConnectionRefused.into()) }.boxed()
        }

        fn endpoint(
            &self,
            _: SecretKey,
            _: Option<RelayUrl>,
        ) -> BoxFuture<'_, net::Result<net::Endpoint>> {
            unreachable!("a read asks the machine's own kernel")
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_read_that_waits_for_the_database_says_why() {
        let locketd = Locketd::new(Arc::new(Stopped));
        let topic = TopicName::from_static("locket.thing.v1");
        let read = locketd.next(&topic, None, Start::All);
        let read = tokio::time::timeout(Duration::from_secs(60), read).await;
        assert!(read.is_err(), "it waits: {read:?}");
        assert_eq!(
            locketd.unanswered("no answer".to_owned()),
            "no answer: this machine's `locketd` does not answer: connection refused"
        );
    }
}
