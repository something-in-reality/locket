use std::fmt;
use std::sync::Arc;

use backon::Retryable as _;
use kernel::{Message, WAITS};
use parking_lot::Mutex;
use schema::database::{Next, Page, Read, Start};
use schema::declaration::Signed;
use schema::kernel::Declared;
use schema::wire::Call;
use schema::{Error, Name, Request, Result, TopicName};

use crate::machine::Kernels;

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
    pub(crate) fn new(kernels: Arc<dyn Kernels>) -> Locketd {
        Locketd {
            kernels,
            unanswered: Arc::default(),
        }
    }

    /// Returns `text`, which says that the database does not answer, with the reason where one is
    /// known.
    pub(crate) fn unanswered(&self, text: String) -> String {
        match self.refusal() {
            Some(why) => format!("{text}: {why}"),
            None => text,
        }
    }

    /// Returns why the database refused the last read, while the read is made again.
    pub(crate) fn refusal(&self) -> Option<String> {
        self.unanswered.lock().clone()
    }

    pub(crate) async fn call<R: Request>(
        &self,
        host: Option<&Name>,
        request: impl Into<Message<R>>,
    ) -> Result<Message<R::Response>> {
        self.ask(None, host, request.into()).await
    }

    /// Sends `request` to `component`, or to the one that answers the user, on `host`, or on the
    /// host that the declaration gives.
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
        let request = request.map(|request| Call {
            component: component.cloned(),
            host: host.cloned(),
            interface: R::INTERFACE,
            function: R::FUNCTION.to_owned(),
            values: schema::encode(&request),
        });
        let answer = net::local::call(connection, request).await?;
        Ok(answer.try_map(|value| schema::decode(&value))?)
    }

    /// Returns the declaration that this machine runs, and before it an older one that a release before runs, if that
    /// one is there; with `after`, the digest of one, once the newest is another.
    pub(crate) async fn declared(&self, after: Option<Vec<u8>>) -> Result<Vec<Signed>> {
        Ok(self.call(None, Declared { after }).await?.value)
    }
}

impl Read for Locketd {
    async fn next(&self, topic: &TopicName, key: Option<&str>, start: Start) -> Result<Page> {
        let read = || {
            let request = Next {
                topic: topic.to_string(),
                key: key.map(str::to_owned),
                start,
            };
            self.call(None, request)
        };
        let read = (read.retry(WAITS))
            .when(Error::is_transient)
            .notify(|error, _| *self.unanswered.lock() = Some(error.to_string()));
        let read = read.await;
        *self.unanswered.lock() = None;
        Ok(read?.value)
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::time::Duration;

    use futures::FutureExt as _;
    use futures::future::BoxFuture;
    use identity::{RelayUrl, SecretKey};
    use net::local::Duplex;

    use super::*;

    struct Stopped;

    impl Kernels for Stopped {
        fn local(&self) -> BoxFuture<'_, io::Result<Box<dyn Duplex>>> {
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
        let topic = TopicName::from_static("locket.resource.v1");
        let read = locketd.next(&topic, None, Start::All);
        let read = tokio::time::timeout(Duration::from_secs(60), read).await;
        assert!(read.is_err(), "it waits: {read:?}");
        assert_eq!(
            locketd.unanswered("no answer".to_owned()),
            "no answer: this machine's `locketd` does not answer: connection refused"
        );
    }
}
