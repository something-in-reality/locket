//! The log's server: [`Server`], the protocol handler that authorizes each append as it arrives
//! and serves the store, routed on [`ALPN`](crate::ALPN), and reached in process by its own host;
//! and the log's replication: a follower copies the leader's records into its own store at their
//! offsets ([`Server::follow`]) until the leader ends the log on its store and hands it over
//! ([`Server::hand_over`]), and [`ask`] answers whether the log's id answers a follower.

mod store;

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use backon::BackoffBuilder as _;
use futures_util::future::{self, Either};
use identity::{EndpointId, Id};
use iroh::Endpoint;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use irpc::WithChannels;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

use crate::client::{BACKOFF, Log};
use crate::error::{Error, Result};
use crate::offset::Offset;
use crate::protocol::{
    Answer, Append, Follow, Followed, Item, Message, Payload, Protocol, Subscribe,
};
use crate::{ALPN, MAX_TOPIC};
pub use store::Mode;
use store::{READ, Store};

/// How long a follower that took the lead waits for its leader to end the stream once it has
/// acknowledged the end, so the acknowledgement is delivered before the follower's connection
/// closes.
const DELIVERED: Duration = Duration::from_secs(5);

/// How many requests wait for the server from a client in process.
const QUEUE: usize = 64;

/// How many appends of one stream wait in the store's queue for their answers.
const PIPELINE: usize = 256;

/// Whether an author writes a topic: the function the log asks for each append.
type Writes = dyn Fn(&EndpointId, &str) -> bool + Send + Sync;

/// Whether an endpoint follows the log: the function the log asks for each follower's stream.
type Follows = dyn Fn(&EndpointId) -> bool + Send + Sync;

/// The log's server: the function that authorizes each append, and the store it serves.
///
/// Every endpoint its host admits reads every topic, and a topic nobody has written reads as
/// empty. An append is stored when the function answers that its author writes its topic, asked
/// as the append arrives. The author of every record is the endpoint of the connection it arrived
/// on, and its time is the log's clock, which holds or advances from each offset to the next. The
/// server holds every record.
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
///
/// The log is replicated as Kafka replicates a partition, with one follower: a store is the
/// log's leader, a replica that follows it, or one the log has ended on ([`Mode`]). A follower,
/// an endpoint the function given to [`Server::follows`] answers for, reads every record from an
/// offset and each as it is stored; once the log has ended on the leader's store, the follower
/// reads the end marker after the last record and leads from it.
#[derive(Clone)]
pub struct Server {
    writes: Arc<Writes>,
    follows: Arc<Follows>,
    store: Store,
    caught_up: watch::Sender<usize>,
    acknowledged: watch::Sender<Option<Offset>>,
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
            follows: Arc::new(|_| false),
            store: Store::open(dir.as_ref())?,
            caught_up: watch::Sender::new(0),
            acknowledged: watch::Sender::new(None),
        })
    }

    /// Returns the server with each follower's stream authorized by `follows`, asked as the
    /// stream opens; without it the log has no follower.
    #[must_use]
    pub fn follows(self, follows: impl Fn(&EndpointId) -> bool + Send + Sync + 'static) -> Server {
        Server {
            follows: Arc::new(follows),
            ..self
        }
    }

    /// Creates the store in `dir` as a replica of the log it will follow, unless a store is
    /// there, so a process that opens it follows the log and never leads an empty one.
    ///
    /// # Errors
    ///
    /// [`Error::Store`](crate::Error::Store) when the store fails to create.
    pub fn create_replica(dir: impl AsRef<Path>) -> Result<()> {
        Store::create_replica(dir.as_ref())
    }

    /// Returns whether `dir` holds a store, which [`Server::open`] opens as it is; otherwise
    /// `open` creates a store that leads a new, empty log.
    #[must_use]
    pub fn exists(dir: impl AsRef<Path>) -> bool {
        Store::exists(dir.as_ref())
    }

    /// Returns the store's mode.
    #[must_use]
    pub fn mode(&self) -> Mode {
        *self.store.mode().borrow()
    }

    /// Follows the log at `log`, dialled with `endpoint`, into this store from its end, a store
    /// the log ended on first becoming a replica of its next leader: adopts the log's id while
    /// the store holds no record, ingests each record at its offset, and on the leader's end
    /// marker leads from it, and returns the marker for the caller to acknowledge
    /// ([`Ended::acknowledge`]) once it serves the log. A store that already leads at the marker's
    /// offset takes it again. The stream is opened again after the backoff while the log does not
    /// answer; records stored before a stream ends stay stored.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`](crate::Error::Refused) when the log refuses this follower,
    /// [`Error::Layout`](crate::Error::Layout) when the store holds another log's records, and
    /// [`Error::Unwritable`](crate::Error::Unwritable) and
    /// [`Error::Store`](crate::Error::Store) when a record or the lead fails to store.
    pub async fn follow(&self, endpoint: &Endpoint, log: Id<identity::Log>) -> Result<Ended> {
        if let Mode::Ended(_) = self.mode() {
            self.store.follow().await?;
        }
        let client = irpc::Client::<Protocol>::iroh(endpoint.clone(), EndpointId::from(log), ALPN);
        let mut backoff = BACKOFF.build();
        let mut keyspaces = HashMap::new();
        loop {
            let from = *self.store.end().borrow();
            let opened = client.bidi_streaming(Follow { from }, BUFFER, BUFFER).await;
            let (acknowledge, mut followed) = match opened {
                Ok(opened) => opened,
                Err(error) => {
                    debug!(%error, "following the log");
                    tokio::time::sleep(backoff.next().expect("the backoff has no limit")).await;
                    continue;
                }
            };
            let mut pending = VecDeque::new();
            let ended = loop {
                let Ok(Some(item)) = followed.recv().await else {
                    break None;
                };
                match item {
                    Followed::Opened(id) => self.store.adopt(id)?,
                    Followed::Refused(reason) => return Err(Error::Refused { reason }),
                    Followed::Record(topic, record) => {
                        backoff = BACKOFF.build();
                        if !keyspaces.contains_key(&topic) {
                            let keyspace = self.store.keyspace(&topic)?;
                            keyspaces.insert(topic.clone(), keyspace);
                        }
                        pending.push_back(self.store.ingest(&keyspaces[&topic], record).await?);
                        if pending.len() > PIPELINE
                            && let Some(stored) = pending.pop_front()
                        {
                            stored.await?;
                        }
                    }
                    Followed::End(end) => break Some(end),
                }
            };
            for stored in pending {
                stored.await?;
            }
            let Some(end) = ended else {
                debug!("the followed stream ended");
                tokio::time::sleep(backoff.next().expect("the backoff has no limit")).await;
                continue;
            };
            self.store.lead(end).await?;
            info!(%end, "the log ends on its leader here; leading from it");
            return Ok(Ended {
                end,
                acknowledge,
                followed,
            });
        }
    }

    /// Hands the log over to its follower: once a follower has read every record, ends the log on
    /// this store, which then takes no append, so the follower reads the end marker after the
    /// last record; once the follower acknowledges the marker, makes this store a replica of the
    /// log the follower leads. A log that has already ended on this store waits for the
    /// acknowledgement alone, and a replica has nothing to hand over. Returns whether the
    /// follower acknowledged the end within `bound` of its sending; the store stays ended when it
    /// did not.
    ///
    /// # Errors
    ///
    /// [`Error::Store`](crate::Error::Store) when a change of mode fails to store.
    pub async fn hand_over(&self, bound: Duration) -> Result<bool> {
        let end = match self.mode() {
            Mode::Replica => return Ok(true),
            Mode::Ended(end) => end,
            Mode::Leader => {
                let mut caught_up = self.caught_up.subscribe();
                caught_up.wait_for(|count| *count > 0).await.ok();
                self.store.end_log().await?
            }
        };
        info!(%end, "the log ends here; waiting for the follower to acknowledge it");
        let mut acknowledged = self.acknowledged.subscribe();
        let acked = acknowledged.wait_for(|acked| *acked == Some(end));
        if tokio::time::timeout(bound, acked).await.is_err() {
            return Ok(false);
        }
        self.store.follow().await?;
        info!(%end, "the follower acknowledged the end; this store follows it");
        Ok(true)
    }

    /// Completes once the store stops writing: a commit failed, and fjall refuses every write
    /// after one. A server then exits, to restart from the store's journal.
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
        Log::from_client(irpc::Client::local(requests), author)
    }

    /// Answers one request of `author`'s.
    async fn handle(self, author: EndpointId, message: Message) {
        match message {
            Message::Append(append) => self.append(author, append).await,
            Message::Subscribe(subscribe) => self.subscribe(author, subscribe).await,
            Message::Follow(follow) => self.follow_stream(author, follow).await,
        }
    }

    /// Sends `author`, a follower, every record from the offset asked for in offset order, then
    /// each as it is stored; once the log has ended on this store and every record is sent, the
    /// end marker, and notes the follower's acknowledgement of it. A stream that has read every
    /// record counts among the followers caught up, which [`Server::hand_over`] waits for; one
    /// asked from past the log's end, as [`ask`]'s, reads nothing. A store failure ends the
    /// stream.
    async fn follow_stream(&self, author: EndpointId, follow: WithChannels<Follow, Protocol>) {
        let WithChannels {
            inner: Follow { from },
            tx,
            mut rx,
            ..
        } = follow;
        if !(self.follows)(&author) {
            let reason = format!("{author} not permitted to follow the log");
            tx.send(Followed::Refused(reason)).await.ok();
            return;
        }
        if tx.send(Followed::Opened(self.store.id())).await.is_err() {
            return;
        }
        let (mut end, mut mode) = (self.store.end(), self.store.mode());
        let mut next = from;
        let mut counted = None;
        loop {
            let last = *end.borrow_and_update();
            let records = match self.store.read_all(next, last).await {
                Ok(records) => records,
                Err(error) => {
                    warn!(%author, %error, "reading the store");
                    return;
                }
            };
            let more = records.len() == READ;
            for (topic, record) in records {
                next = record.offset.next();
                if tx.send(Followed::Record(topic, record)).await.is_err() {
                    return;
                }
            }
            if more {
                continue;
            }
            if counted.is_none() && next == last {
                counted = Some(Counted::new(&self.caught_up));
            }
            let current = *mode.borrow_and_update();
            if let Mode::Ended(ended) = current
                && next == ended
            {
                if tx.send(Followed::End(ended)).await.is_err() {
                    return;
                }
                if let Ok(Some(acked)) = rx.recv().await
                    && acked == ended
                {
                    self.acknowledged.send_replace(Some(ended));
                }
                return;
            }
            tokio::select! {
                () = tx.closed() => return,
                changed = end.changed() => if changed.is_err() {
                    return;
                },
                changed = mode.changed() => if changed.is_err() {
                    return;
                },
            }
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
            // The queue closes as the stream of payloads ends, which ends the answering.
            let queued = queued;
            let mut keyspace = None;
            while let Ok(Some(Payload { bytes, end })) = rx.recv().await {
                let refusal = refusal(&topic).or_else(|| {
                    let writes = (self.writes)(&author, &topic);
                    (!writes).then(|| format!("{author} not permitted to write `{topic}`"))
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
                    Err(Error::Unwritable { reason }) => {
                        debug!(%author, topic, reason, "the store takes no append");
                        return;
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

/// How many items a follower's stream buffers.
const BUFFER: usize = 64;

/// One follower's stream counted among those that have read every record, while it lives.
struct Counted(watch::Sender<usize>);

impl Counted {
    /// Counts one more among `count`.
    fn new(count: &watch::Sender<usize>) -> Self {
        count.send_modify(|count| *count += 1);
        Counted(count.clone())
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

/// The end marker a follower read, after which its store leads the log, and the stream it
/// acknowledges it on ([`Server::follow`]).
#[derive(Debug)]
pub struct Ended {
    end: Offset,
    acknowledge: irpc::channel::mpsc::Sender<Offset>,
    followed: irpc::channel::mpsc::Receiver<Followed>,
}

impl Ended {
    /// Returns the offset the log ended at on its former leader, where this store leads it from.
    #[must_use]
    pub fn end(&self) -> Offset {
        self.end
    }

    /// Acknowledges the end to the former leader, which then becomes a replica, and waits up to
    /// five seconds for it to end the stream, so the acknowledgement is delivered before the
    /// connection closes. An acknowledgement the leader misses is sent again when it offers the
    /// marker again.
    pub async fn acknowledge(mut self) {
        if self.acknowledge.send(self.end).await.is_ok() {
            let delivered = async { while let Ok(Some(_)) = self.followed.recv().await {} };
            tokio::time::timeout(DELIVERED, delivered).await.ok();
        }
    }
}

/// How the log's id answers a follower ([`ask`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    /// The log takes the endpoint as its follower.
    Opened,
    /// The log answers, and refuses the endpoint as its follower.
    Refused,
    /// Nothing answers the log's id within the bound.
    Unanswered,
}

/// Asks the log at `log`, dialled with `endpoint`, whether it takes the endpoint as its
/// follower, waiting at most `bound` for its answer.
pub async fn ask(endpoint: &Endpoint, log: Id<identity::Log>, bound: Duration) -> Asked {
    let client = irpc::Client::<Protocol>::iroh(endpoint.clone(), EndpointId::from(log), ALPN);
    let from = Offset::from(u64::MAX);
    let asked = async {
        let (_acknowledge, mut followed) =
            client.bidi_streaming(Follow { from }, 1, 1).await.ok()?;
        followed.recv().await.ok().flatten()
    };
    match tokio::time::timeout(bound, asked).await {
        Ok(Some(Followed::Opened(_))) => Asked::Opened,
        Ok(Some(Followed::Refused(_))) => Asked::Refused,
        Ok(_) | Err(_) => Asked::Unanswered,
    }
}

/// Returns why the log refuses `topic` as a name, when it does: a topic is 1 to [`MAX_TOPIC`]
/// bytes.
fn refusal(topic: &str) -> Option<String> {
    (topic.is_empty() || topic.len() > MAX_TOPIC)
        .then(|| format!("invalid topic `{topic}`: must be 1 to {MAX_TOPIC} bytes"))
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
    use iroh::protocol::Router;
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
                Answer::Appended(offset) => Ok::<_, Error>(offset),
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

    /// Binds an endpoint under `key` on loopback alone, found through `lookup`.
    async fn bound(key: u8, lookup: &iroh::address_lookup::memory::MemoryLookup) -> Endpoint {
        let endpoint = Endpoint::builder(iroh::endpoint::presets::Minimal)
            .secret_key(identity::SecretKey::from_bytes(&[key; 32]))
            .relay_mode(iroh::RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .expect("a loopback address")
            .address_lookup(lookup.clone())
            .bind()
            .await
            .expect("an endpoint");
        lookup.add_endpoint_info(endpoint.addr());
        endpoint
    }

    // The end marker is taken again: a follower that leads from the marker and stops before it
    // acknowledges it, and a leader whose log ended on its store and which starts again without
    // the acknowledgement: the leader sends the marker again, the follower, which already leads
    // at that end, acknowledges it, and the leader hands over.
    #[tokio::test(flavor = "multi_thread")]
    async fn end_marker_delivered_again_is_acknowledged_again() {
        let lookup = iroh::address_lookup::memory::MemoryLookup::new();
        let (first, second) = (
            tempfile::tempdir().expect("a directory"),
            tempfile::tempdir().expect("a directory"),
        );
        let replica = second.path().join("log");
        let log: Id<identity::Log> = identity::SecretKey::from_bytes(&[1; 32])
            .public()
            .to_string()
            .parse()
            .expect("an id");
        let follower = bound(3, &lookup).await;
        let followed = follower.id();
        let serve = |server: &Server, endpoint: Endpoint| {
            Router::builder(endpoint)
                .accept(ALPN, server.clone())
                .spawn()
        };

        let leader = Server::open(first.path(), |_, _| true)
            .expect("the store")
            .follows(move |endpoint| *endpoint == followed);
        let mut writer = leader.client(&follower).writer::<Note>();
        let notes: Vec<Note> = (0..3).map(Note).collect();
        assert!(writer.append_all(&notes).await.iter().all(Result::is_ok));
        let end = leader.store.end_log().await.expect("the log ends");
        assert_eq!(end, Offset::from(3));
        let router = serve(&leader, bound(1, &lookup).await);
        Server::create_replica(&replica).expect("the replica");
        let copy = Server::open(&replica, |_, _| true).expect("the replica's store");
        let ended = copy.follow(&follower, log).await.expect("the follow");
        assert_eq!(ended.end(), end);
        drop(ended);
        assert_eq!(copy.mode(), Mode::Leader);
        assert_eq!(leader.mode(), Mode::Ended(end));
        router.shutdown().await.expect("the router stops");
        drop((router, leader, writer));
        // The store unlocks once the tasks and the writer thread that hold it have ended.
        let reopened = loop {
            match Server::open(first.path(), |_, _| true) {
                Ok(reopened) => break reopened,
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        };
        let leader = reopened.follows(move |endpoint| *endpoint == followed);
        assert_eq!(leader.mode(), Mode::Ended(end));
        let router = serve(&leader, bound(1, &lookup).await);
        let handing = tokio::spawn({
            let leader = leader.clone();
            async move { leader.hand_over(crate::ANSWER).await }
        });
        let ended = copy.follow(&follower, log).await.expect("the follow again");
        ended.acknowledge().await;
        let acknowledged = handing
            .await
            .expect("the handover's task")
            .expect("the handover");
        assert!(acknowledged);
        assert_eq!(leader.mode(), Mode::Replica);
        assert_eq!(copy.mode(), Mode::Leader);
        assert_eq!(copy.store.id(), leader.store.id());
        router.shutdown().await.expect("the router stops");
    }
}
