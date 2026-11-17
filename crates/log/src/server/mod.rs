//! The log's service: [`Server`], the protocol handler that enforces the access table over the
//! store, routed on [`ALPN`](crate::ALPN), and reached in process by its own host.

mod store;

use std::path::Path;
use std::sync::Arc;

use identity::EndpointId;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use irpc::WithChannels;
use tokio::sync::{mpsc, watch};
use tracing::{debug, warn};

use crate::access::Access;
use crate::client::Log;
use crate::error::Result;
use crate::offset::Offset;
use crate::protocol::{Answer, Item, Message, Open, Protocol, Subscribe};
use store::{MAX_TOPIC, READ, Store};

/// How many requests wait for the service from a client in process.
const QUEUE: usize = 64;

/// The log's service: the access table it enforces, and the store it serves.
///
/// Every endpoint its host admits reads every topic, and a topic nobody has written reads as
/// empty. A writer opens when the access table names its endpoint as the topic's writer, and stays
/// authorized until it closes, across a replacement of the table. The author of every record is
/// the endpoint of the connection its writer opened on, and its time is the log's clock, which
/// holds or advances from each offset to the next. The service holds every record.
///
/// # Examples
///
/// The log's host, serving the log on its endpoint until its store stops writing:
///
/// ```no_run
/// use iroh::Endpoint;
/// use iroh::protocol::Router;
/// use log::Access;
/// use log::server::Server;
///
/// # async fn serve(endpoint: Endpoint, access: Access) -> log::Result<()> {
/// let server = Server::open("/var/lib/belmont/log", access)?;
/// let router = Router::builder(endpoint).accept(log::ALPN, server.clone()).spawn();
/// server.closed().await;
/// router.shutdown().await.ok();
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Server {
    access: Arc<watch::Sender<Access>>,
    store: Store,
}

impl Server {
    /// Opens the store in `dir`, creating it when absent, to serve under `access`.
    ///
    /// # Errors
    ///
    /// [`Error::Store`](crate::Error::Store) when the store fails to open, and
    /// [`Error::Layout`](crate::Error::Layout) and [`Error::Entry`](crate::Error::Entry) when it
    /// departs from the layout it writes.
    pub fn open(dir: impl AsRef<Path>, access: Access) -> Result<Server> {
        Ok(Server {
            access: Arc::new(watch::Sender::new(access)),
            store: Store::open(dir.as_ref())?,
        })
    }

    /// Replaces the access table. Each writer opened after the call is authorized under `access`;
    /// a writer already open keeps its authorization until it closes.
    pub fn set_access(&self, access: Access) {
        self.access.send_replace(access);
    }

    /// Completes once the store stops writing: a commit failed, and fjall refuses every write
    /// after one. A service then exits, to restart from the store's journal.
    pub async fn closed(&self) {
        self.store.closed().await;
    }

    /// Returns a client of this log in process, whose records `author` writes: the endpoint of the
    /// log's own host, which reaches its log without a connection.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime, which runs the requests.
    #[must_use]
    pub fn client(&self, author: EndpointId) -> Log {
        let (requests, mut received) = mpsc::channel(QUEUE);
        let server = self.clone();
        tokio::spawn(async move {
            while let Some(message) = received.recv().await {
                tokio::spawn(server.clone().handle(author, message));
            }
        });
        Log {
            client: irpc::Client::local(requests),
        }
    }

    /// Answers one request of `author`'s.
    async fn handle(self, author: EndpointId, message: Message) {
        match message {
            Message::Open(open) => self.write(author, open).await,
            Message::Subscribe(subscribe) => self.subscribe(author, subscribe).await,
        }
    }

    /// Opens a writer of the topic for `author`, when it writes the topic, and stores each payload
    /// it sends. A store failure ends the stream unanswered, and the writer reopens and sends the
    /// payload again.
    async fn write(&self, author: EndpointId, open: WithChannels<Open, Protocol>) {
        let WithChannels {
            inner: Open { topic },
            tx,
            mut rx,
            ..
        } = open;
        let refusal = refusal(&topic).or_else(|| {
            let writes = self.access.borrow().writes(author, &topic);
            (!writes).then(|| format!("expected a writer of `{topic}`, found {author}"))
        });
        if let Some(reason) = refusal {
            tx.send(Answer::Refused(reason)).await.ok();
            return;
        }
        let keyspace = match self.store.keyspace(&topic) {
            Ok(keyspace) => keyspace,
            Err(error) => {
                warn!(%author, topic, %error, "opening the topic's keyspace");
                return;
            }
        };
        if tx.send(Answer::Opened).await.is_err() {
            return;
        }
        while let Ok(Some(payload)) = rx.recv().await {
            let offset = match self.store.append(&keyspace, author, payload).await {
                Ok(offset) => offset,
                Err(error) => {
                    warn!(%author, topic, %error, "storing an append");
                    return;
                }
            };
            if tx.send(Answer::Appended(offset)).await.is_err() {
                return;
            }
        }
    }

    /// Sends the topic's records from the offset asked for: every record below the log's end as
    /// the subscription opens, the catch-up marker, then each record as it is stored. A store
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
        let keyspace = match self.store.keyspace(&topic) {
            Ok(keyspace) => keyspace,
            Err(error) => {
                warn!(%author, topic, %error, "opening the topic's keyspace");
                return;
            }
        };
        let id = self.store.id();
        let (opened, mut next) = match log {
            Some(followed) if followed != id => (Item::Wiped(id), Offset::default()),
            _ => (Item::Opened(id), from),
        };
        let mut end = self.store.end();
        let mut history = Some(*end.borrow_and_update());
        if tx.send(opened).await.is_err() {
            return;
        }
        loop {
            let records = match self.store.read(&keyspace, next, history).await {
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
                if tx.send(Item::CaughtUp).await.is_err() {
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
    /// other end.
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let author = connection.remote_id();
        debug!(%author, "accepted a connection");
        while let Some(message) = irpc_iroh::read_request::<Protocol>(&connection).await? {
            tokio::spawn(self.clone().handle(author, message));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use futures_util::future;
    use irpc::channel::mpsc;

    use super::*;

    // A subscription's catch-up marker follows the records stored as it opens, across reads of
    // the history, and precedes a record appended once it opened.
    #[tokio::test]
    async fn catch_up_follows_the_records_stored_as_the_subscription_opens() {
        let dir = tempfile::tempdir().expect("a directory");
        let author = identity::SecretKey::from_bytes(&[2; 32]).public();
        let access = Access::from_iter([("note", [author])]);
        let server = Server::open(dir.path(), access).expect("the store");
        let keyspace = server.store.keyspace("note").expect("the topic's keyspace");
        let append = || server.store.append(&keyspace, author, Vec::new());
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
        assert_eq!(after, Some(Item::CaughtUp));
        let next = items.recv().await.expect("an item");
        assert!(
            matches!(&next, Some(Item::Record(record)) if record.offset == live),
            "{next:?}"
        );
        drop(items);
        subscription.await.expect("the subscription ends");
    }
}
