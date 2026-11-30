//! The log's service: [`Server`], the protocol handler that authorizes each append as it arrives
//! and serves the store, routed on [`ALPN`](crate::ALPN), and reached in process by its own host.

mod store;

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use futures_util::future::{self, Either};
use identity::EndpointId;
use iroh::Endpoint;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use irpc::WithChannels;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tracing::{debug, warn};

use crate::MAX_TOPIC;
use crate::client::{Log, Outage};
use crate::error::Result;
use crate::offset::Offset;
use crate::protocol::{Answer, Append, Item, Message, Payload, Protocol, Subscribe};
use store::{READ, Store};

/// How many requests wait for the service from a client in process.
const QUEUE: usize = 64;

/// How many appends of one stream wait in the store's queue for their answers.
const PIPELINE: usize = 256;

/// Whether an author writes a topic: the function the log asks for each append.
type Writes = dyn Fn(&EndpointId, &str) -> bool + Send + Sync;

/// The log's service: the function that authorizes each append, and the store it serves.
///
/// Every endpoint its host admits reads every topic, and a topic nobody has written reads as
/// empty. An append is stored when the function answers that its author writes its topic, asked
/// as the append arrives. The author of every record is the endpoint of the connection it arrived
/// on, and its time is the log's clock, which holds or advances from each offset to the next. The
/// service holds every record.
///
/// # Examples
///
/// The log's host, serving the log on its endpoint until its store stops writing, with one
/// writer of every topic:
///
/// ```no_run
/// use iroh::Endpoint;
/// use iroh::protocol::Router;
/// use log::server::Server;
///
/// # async fn serve(endpoint: Endpoint) -> log::Result<()> {
/// let writer = endpoint.id();
/// let server = Server::open("/var/lib/belmont/log", move |author, _| *author == writer)?;
/// let router = Router::builder(endpoint).accept(log::ALPN, server.clone()).spawn();
/// server.closed().await;
/// router.shutdown().await.ok();
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct Server {
    writes: Arc<Writes>,
    store: Store,
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl Server {
    /// Opens the store in `dir`, creating it when absent, to store each append whose author
    /// `writes` its topic, asked as the append arrives.
    ///
    /// # Errors
    ///
    /// [`Error::Store`](crate::Error::Store) when the store fails to open, and
    /// [`Error::Layout`](crate::Error::Layout) and [`Error::Entry`](crate::Error::Entry) when it
    /// departs from the layout it writes.
    pub fn open(
        dir: impl AsRef<Path>,
        writes: impl Fn(&EndpointId, &str) -> bool + Send + Sync + 'static,
    ) -> Result<Server> {
        Ok(Server {
            writes: Arc::new(writes),
            store: Store::open(dir.as_ref())?,
        })
    }

    /// Completes once the store stops writing: a commit failed, and fjall refuses every write
    /// after one. A service then exits, to restart from the store's journal.
    pub async fn closed(&self) {
        self.store.closed().await;
    }

    /// Returns a client of this log in process for `endpoint`, the log's own host's, which reaches
    /// the log without a connection. The endpoint's id is the author of its records, as a
    /// connection's remote id is.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime, which runs the requests.
    #[must_use]
    pub fn client(&self, endpoint: &Endpoint) -> Log {
        let author = endpoint.id();
        let (requests, mut received) = mpsc::channel(QUEUE);
        let server = self.clone();
        tokio::spawn(async move {
            while let Some(message) = received.recv().await {
                tokio::spawn(server.clone().handle(author, message));
            }
        });
        Log {
            client: irpc::Client::local(requests),
            from: Offset::default(),
            outage: Arc::new(Outage::new(author)),
        }
    }

    /// Answers one request of `author`'s.
    async fn handle(self, author: EndpointId, message: Message) {
        match message {
            Message::Append(append) => self.append(author, append).await,
            Message::Subscribe(subscribe) => self.subscribe(author, subscribe).await,
        }
    }

    /// Answers each payload `author` sends on the stream, in the order sent: stores it when
    /// `author` writes the topic as it arrives and, for a conditional append, the topic holds no
    /// record at or after its end; refuses it otherwise. The topic's keyspace opens at the first
    /// authorized payload. Payloads are queued for the store as they arrive, so those a writer
    /// sends together are committed together. A store failure ends the stream unanswered, and the
    /// writer sends the payload again on another.
    async fn append(&self, author: EndpointId, append: WithChannels<Append, Protocol>) {
        let WithChannels {
            inner: Append { topic },
            tx,
            mut rx,
            ..
        } = append;
        let (queued, mut queue) = mpsc::channel(PIPELINE);
        let queueing = async {
            let mut keyspace = None;
            while let Ok(Some(Payload { bytes, end })) = rx.recv().await {
                let refusal = refusal(&topic).or_else(|| {
                    let writes = (self.writes)(&author, &topic);
                    (!writes).then(|| format!("expected a writer of `{topic}`, found {author}"))
                });
                let answer = match refusal {
                    Some(reason) => Either::Left(future::ready(Ok(Answer::Refused(reason)))),
                    None => {
                        let opened = keyspace
                            .take()
                            .map_or_else(|| self.store.keyspace(&topic), Ok);
                        let submitted = match opened {
                            Ok(opened) => {
                                let submitted =
                                    self.store.submit(&opened, author, bytes, end).await;
                                keyspace = Some(opened);
                                submitted
                            }
                            Err(error) => Err(error),
                        };
                        match submitted {
                            Ok(answer) => Either::Right(answer),
                            Err(error) => Either::Left(future::ready(Err(error))),
                        }
                    }
                };
                if queued.send(answer).await.is_err() {
                    return;
                }
            }
        };
        let answering = async {
            let tx = tx;
            while let Some(answer) = queue.recv().await {
                match answer.await {
                    Ok(answer) => {
                        if tx.send(answer).await.is_err() {
                            return;
                        }
                    }
                    Err(error) => {
                        warn!(%author, topic, %error, "storing an append");
                        return;
                    }
                }
            }
        };
        tokio::join!(queueing, answering);
    }

    /// Sends the topic's records from the offset asked for: every record below the log's end as
    /// the subscription opens, the catch-up marker, then each record as it is stored. A
    /// subscription reads and never creates storage: a topic nobody has written reads as empty
    /// until its first append. A store
    /// failure ends the stream unanswered, and the subscriber subscribes again.
    async fn subscribe(&self, author: EndpointId, subscribe: WithChannels<Subscribe, Protocol>) {
        let WithChannels {
            inner: Subscribe { topic, from, log },
            tx,
            ..
        } = subscribe;
        if let Some(reason) = refusal(&topic) {
            tx.send(Item::Refused(reason)).await.ok();
            return;
        }
        let id = self.store.id();
        let (opened, mut next) = match log {
            Some(followed) if followed != id => (Item::Reset(id), Offset::default()),
            _ => (Item::Opened(id), from),
        };
        let mut end = self.store.end();
        let mut history = Some(*end.borrow_and_update());
        if tx.send(opened).await.is_err() {
            return;
        }
        loop {
            let records = match self.store.read(&topic, next, history).await {
                Ok(records) => records,
                Err(error) => {
                    warn!(%author, topic, %error, "reading the store");
                    return;
                }
            };
            let more = records.len() == READ;
            for record in records {
                next = record.offset.next();
                if tx.send(Item::Record(record)).await.is_err() {
                    return;
                }
            }
            if more {
                continue;
            }
            if history.take().is_some() {
                if tx.send(Item::Live).await.is_err() {
                    return;
                }
                continue;
            }
            tokio::select! {
                () = tx.closed() => return,
                changed = end.changed() => if changed.is_err() {
                    return;
                },
            }
        }
    }
}

/// Returns why the log refuses `topic` as a name, when it does: a topic is 1 to [`MAX_TOPIC`]
/// bytes.
fn refusal(topic: &str) -> Option<String> {
    (topic.is_empty() || topic.len() > MAX_TOPIC)
        .then(|| format!("expected a topic of 1 to {MAX_TOPIC} bytes, found `{topic}`"))
}

impl ProtocolHandler for Server {
    /// Answers each request on `connection`, each on a task of its own, as the endpoint at its
    /// other end, until the connection ends, which aborts the requests it left unanswered. A
    /// connection its peer left without closing, as when the peer's process is killed or its
    /// machine sleeps, ends as a closed one does; a request that fails to read on an open
    /// connection is logged and ends it.
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let author = connection.remote_id();
        debug!(%author, "accepted a connection");
        let mut handlers = JoinSet::new();
        loop {
            while handlers.try_join_next().is_some() {}
            match irpc::rpc::read_request::<Protocol>(&connection).await {
                Ok(Some(message)) => drop(handlers.spawn(self.clone().handle(author, message))),
                Ok(None) => return Ok(()),
                Err(error) if connection.close_reason().is_some() => {
                    debug!(%author, %error, "the connection ended");
                    return Ok(());
                }
                Err(error) => {
                    warn!(%author, %error, "reading a request");
                    return Err(error.into());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use futures_util::future;
    use irpc::channel::mpsc;

    use super::*;

    /// A payload of the test's topic.
    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    struct Note(u32);

    impl identity::Format for Note {
        const NAME: &'static str = "a note";
    }

    impl crate::Payload for Note {
        const TOPIC: &'static str = "note";
    }

    // The payloads a writer appends together are stored in their order, and committed in groups:
    // the log's end moves fewer times than once for each four payloads.
    #[tokio::test(flavor = "multi_thread")]
    async fn payloads_appended_together_commit_in_groups() {
        const COUNT: u32 = 512;
        let dir = tempfile::tempdir().expect("a directory");
        let endpoint = Endpoint::builder(iroh::endpoint::presets::Minimal)
            .relay_mode(iroh::RelayMode::Disabled)
            .bind()
            .await
            .expect("an endpoint");
        let server = Server::open(dir.path(), |_, _| true).expect("the store");
        let mut end = server.store.end();
        let commits = tokio::spawn(async move {
            let mut commits = 0;
            while end.changed().await.is_ok() {
                commits += 1;
                if u64::from(*end.borrow_and_update()) >= u64::from(COUNT) {
                    break;
                }
            }
            commits
        });
        let notes: Vec<Note> = (0..COUNT).map(Note).collect();
        let mut writer = server.client(&endpoint).writer::<Note>();
        let appended = writer.append_all(&notes).await;
        let offsets: Vec<u64> = appended
            .into_iter()
            .map(|offset| u64::from(offset.expect("an offset")))
            .collect();
        assert_eq!(offsets, (0..u64::from(COUNT)).collect::<Vec<_>>());
        let commits = commits.await.expect("the count");
        assert!(commits <= COUNT / 4, "{commits} commits of {COUNT} appends");
    }

    // A subscription's catch-up marker follows the records stored as it opens, across reads of
    // the history, and precedes a record appended once it opened.
    #[tokio::test]
    async fn catch_up_follows_the_records_stored_as_the_subscription_opens() {
        let dir = tempfile::tempdir().expect("a directory");
        let author = identity::SecretKey::from_bytes(&[2; 32]).public();
        let server =
            Server::open(dir.path(), move |writer, _| *writer == author).expect("the store");
        let keyspace = server.store.keyspace("note").expect("the topic's keyspace");
        let append = || async {
            match server
                .store
                .submit(&keyspace, author, Vec::new(), None)
                .await?
                .await?
            {
                Answer::Appended(offset) => Ok::<_, crate::Error>(offset),
                Answer::Conflict(_) | Answer::Refused(_) => unreachable!("an unconditional append"),
            }
        };
        let mut history = future::try_join_all((0..=READ).map(|_| append()))
            .await
            .expect("the history");
        history.sort();

        let (tx, mut items) = mpsc::channel(1);
        let subscribe = Subscribe {
            topic: "note".to_owned(),
            from: Offset::default(),
            log: None,
        };
        let subscription = tokio::spawn(
            server
                .clone()
                .handle(author, Message::Subscribe((subscribe, tx).into())),
        );
        let opened = items.recv().await.expect("an item");
        assert!(matches!(opened, Some(Item::Opened(_))), "{opened:?}");
        let live = append().await.expect("a live record");
        let mut sent = Vec::new();
        let after = loop {
            match items.recv().await.expect("an item") {
                Some(Item::Record(record)) => sent.push(record.offset),
                other => break other,
            }
        };
        assert_eq!(sent, history);
        assert_eq!(after, Some(Item::Live));
        let next = items.recv().await.expect("an item");
        assert!(
            matches!(&next, Some(Item::Record(record)) if record.offset == live),
            "{next:?}"
        );
        drop(items);
        subscription.await.expect("the subscription ends");
    }
}
