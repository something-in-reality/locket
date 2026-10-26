//! The log's service: [`Server`], the protocol handler that enforces the access table over the
//! store, routed on [`ALPN`](crate::ALPN).

mod store;

use std::path::Path;
use std::sync::Arc;

use identity::EndpointId;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use irpc::WithChannels;
use tracing::{debug, warn};

use crate::access::Access;
use crate::error::Result;
use crate::offset::Offset;
use crate::protocol::{Answer, Item, Message, Open, Protocol, Subscribe};
use store::{READ, Store};

/// The log's service: the access table it enforces, and the store it serves.
///
/// The author of every record is the endpoint of the connection its writer opened on, and its time
/// is the log's clock, which holds or advances from each offset to the next. The service holds
/// every record.
///
/// # Examples
///
/// `belmont-log`, serving the log on its endpoint:
///
/// ```no_run
/// use iroh::Endpoint;
/// use iroh::protocol::Router;
/// use log::Access;
/// use log::server::Server;
///
/// # async fn serve(endpoint: Endpoint, access: Access) -> log::Result<()> {
/// let server = Server::open("/var/lib/belmont-log", access)?;
/// let router = Router::builder(endpoint).accept(log::ALPN, server).spawn();
/// # drop(router);
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Server {
    access: Arc<Access>,
    store: Store,
}

impl Server {
    /// Opens the store in `dir`, creating it when absent, with a keyspace for each topic `access`
    /// names, to serve under `access`.
    ///
    /// # Errors
    ///
    /// [`Error::Store`](crate::Error::Store) when the store fails to open, and
    /// [`Error::Layout`](crate::Error::Layout) and [`Error::Entry`](crate::Error::Entry) when it
    /// departs from the layout it writes.
    pub fn open(dir: impl AsRef<Path>, access: Access) -> Result<Server> {
        let store = Store::open(dir.as_ref(), access.topics.keys().map(String::as_str))?;
        Ok(Server {
            access: Arc::new(access),
            store,
        })
    }

    /// Answers one request of `author`'s.
    async fn handle(self, author: EndpointId, message: Message) {
        match message {
            Message::Open(open) => self.write(author, open).await,
            Message::Subscribe(subscribe) => self.subscribe(author, subscribe).await,
        }
    }

    /// Opens a writer of the topic for `author`, when it writes the topic, and stores each payload
    /// it sends.
    async fn write(&self, author: EndpointId, open: WithChannels<Open, Protocol>) {
        let WithChannels {
            inner: Open { topic },
            tx,
            mut rx,
            ..
        } = open;
        if !self.access.writes(author, &topic) {
            let reason = format!("expected a writer of `{topic}`, found {author}");
            tx.send(Answer::Refused(reason)).await.ok();
            return;
        }
        if tx.send(Answer::Opened).await.is_err() {
            return;
        }
        while let Ok(Some(payload)) = rx.recv().await {
            let answer = match self.store.append(&topic, author, payload).await {
                Ok(offset) => Answer::Appended(offset),
                Err(error) => {
                    warn!(%author, topic, %error, "storing an append");
                    Answer::Refused(format!("storing the payload: {error}"))
                }
            };
            if tx.send(answer).await.is_err() {
                return;
            }
        }
    }

    /// Sends the topic's records from the offset asked for to an admitted `author`: every record
    /// stored, the catch-up marker, then each record as it is stored.
    async fn subscribe(&self, author: EndpointId, subscribe: WithChannels<Subscribe, Protocol>) {
        let WithChannels {
            inner: Subscribe { topic, from, log },
            tx,
            ..
        } = subscribe;
        if !self.access.admits(author) || !self.store.holds(&topic) {
            let reason = format!(
                "expected an admitted endpoint and a topic of the log's, found {author} and `{topic}`"
            );
            tx.send(Item::Refused(reason)).await.ok();
            return;
        }
        let id = self.store.id();
        let (opened, mut next) = match log {
            Some(followed) if followed != id => (Item::Wiped(id), Offset::ZERO),
            _ => (Item::Opened(id), from),
        };
        if tx.send(opened).await.is_err() {
            return;
        }
        let mut head = self.store.head();
        let mut caught_up = false;
        loop {
            head.borrow_and_update();
            let records = match self.store.read(&topic, next).await {
                Ok(records) => records,
                Err(error) => {
                    warn!(%author, topic, %error, "reading the store");
                    tx.send(Item::Refused(format!("reading the store: {error}")))
                        .await
                        .ok();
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
            if !caught_up {
                caught_up = true;
                if tx.send(Item::CaughtUp).await.is_err() {
                    return;
                }
            }
            tokio::select! {
                () = tx.closed() => return,
                changed = head.changed() => if changed.is_err() {
                    return;
                },
            }
        }
    }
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
