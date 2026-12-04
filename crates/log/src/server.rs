//! The log's [`Server`] and its replication to its followers.

mod store;

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use backon::BackoffBuilder as _;
use futures_util::future::{self, Either};
use identity::{EndpointId, Id, Report};
use iroh::Endpoint;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler, RouterBuilder};
use irpc::WithChannels;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

use crate::client::{BACKOFF, Log};
use crate::error::{Error, Result};
use crate::offset::Offset;
use crate::protocol::{
    Answer, Append, Commit, Committed, Follow, Followed, Item, Message, Payload, Protocol, Put,
    Subscribe,
};
use crate::{ALPNS, Follower, MAX_TOPIC, dial};
pub use store::Mode;
use store::{READ, Store};

/// How long a follower that took the lead waits for its former leader to end the stream after
/// acknowledging the end, so the acknowledgement is delivered.
const DELIVERED: Duration = Duration::from_secs(5);

/// How many requests wait for the server from a client in process.
const QUEUE: usize = 64;

/// How many appends of one stream wait in the store's queue for their answers.
const PIPELINE: usize = 256;

/// Whether an author writes a topic, asked for each record of a batch.
type Writes = dyn Fn(&EndpointId, &str) -> bool + Send + Sync;

/// How an endpoint follows the log, if it does, asked for each follower's stream.
type Follows = dyn Fn(&EndpointId) -> Option<Follower> + Send + Sync;

/// The log's server: an iroh protocol handler over a fjall store.
///
/// Every endpoint its host admits reads every topic; a topic nobody has written reads as empty.
/// A batch is stored whole if its author writes each record's topic, asked as it arrives, and
/// stored not at all otherwise. A record's author is the endpoint of the connection it arrived on, and its time the log's clock, which never
/// decreases. The server holds every record.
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
/// let server = Server::open("/var/lib/locket/log", move |author, _| *author == writer)?;
/// let router = server.route(Router::builder(endpoint)).spawn();
/// server.closed().await;
/// router.shutdown().await.ok();
/// # Ok(())
/// # }
/// ```
///
/// The log is replicated as Kafka replicates a partition. A store leads the log, follows it as a
/// replica, or has ended it ([`Mode`]). A follower, an endpoint [`Server::follows`] admits, reads
/// every record from an offset and each as it is stored; once the log has ended on the leader's
/// store, the successor reads the end marker and leads from it, and each replica follows it
/// there.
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
    /// Opens or creates the store in `dir`, storing each append whose author `writes` its topic.
    ///
    /// # Errors
    ///
    /// [`Error::Store`](crate::Error::Store) if the store cannot be opened, and
    /// [`Error::Layout`](crate::Error::Layout) or [`Error::Entry`](crate::Error::Entry) if it
    /// holds other than what it writes.
    pub fn open(
        dir: impl AsRef<Path>,
        writes: impl Fn(&EndpointId, &str) -> bool + Send + Sync + 'static,
    ) -> Result<Server> {
        Ok(Server {
            writes: Arc::new(writes),
            follows: Arc::new(|_| None),
            store: Store::open(dir.as_ref())?,
            caught_up: watch::Sender::new(0),
            acknowledged: watch::Sender::new(None),
        })
    }

    /// Returns the server with each follower's stream authorized by `follows` as it opens, which
    /// answers how the endpoint follows the log, or `None` for one that does not.
    ///
    /// Without it the log has no follower.
    #[must_use]
    pub fn follows(
        self,
        follows: impl Fn(&EndpointId) -> Option<Follower> + Send + Sync + 'static,
    ) -> Server {
        Server {
            follows: Arc::new(follows),
            ..self
        }
    }

    /// Returns the server with its store on `machine`, an identity of the machine that holds no
    /// disk of it, before it serves: a store first records it; a store recorded on another
    /// machine, as one restored from a disk's snapshot onto a new machine, takes a new log id, so
    /// the log is as the snapshot holds it and every fold and replica of it starts again from the
    /// first offset. `None` changes nothing.
    ///
    /// # Errors
    ///
    /// [`Error::Store`](crate::Error::Store) if the machine or the id cannot be stored.
    pub fn machine(self, machine: Option<&str>) -> Result<Server> {
        if let Some(machine) = machine {
            self.store.place(machine)?;
        }
        Ok(self)
    }

    /// Creates the store in `dir` as a replica, unless a store is there, so a process that opens
    /// it follows the log and never leads an empty one.
    ///
    /// # Errors
    ///
    /// [`Error::Store`](crate::Error::Store) if the store cannot be created.
    pub fn create_replica(dir: impl AsRef<Path>) -> Result<()> {
        Store::create_replica(dir.as_ref())
    }

    /// Returns whether `dir` holds a store; if not, [`Server::open`] creates one that leads a
    /// new, empty log.
    #[must_use]
    pub fn exists(dir: impl AsRef<Path>) -> bool {
        Store::exists(dir.as_ref())
    }

    /// Returns `router` accepting the log on each of [`ALPNS`].
    #[must_use]
    pub fn route(&self, router: RouterBuilder) -> RouterBuilder {
        ALPNS
            .iter()
            .fold(router, |router, alpn| router.accept(*alpn, self.clone()))
    }

    /// Returns the store's mode.
    #[must_use]
    pub fn mode(&self) -> Mode {
        *self.store.mode().borrow()
    }

    /// Follows the log at `log`, dialled with `endpoint`, into this store from its end, until the
    /// leader's end marker; then leads from it.
    ///
    /// Each record is stored at its offset; an empty store adopts the log's id, a replica
    /// holding another id's records discards them and follows from the first offset, and a store
    /// the log ended on first becomes a replica. Returns the marker for the caller to acknowledge
    /// ([`Ended::acknowledge`]) once it serves the log; a store already leading at the marker's
    /// offset takes it again. While the log does not answer, the stream is reopened after the
    /// backoff; records stored before a stream ends stay stored.
    ///
    /// # Errors
    ///
    /// - [`Error::Refused`](crate::Error::Refused) if the log refuses this follower.
    /// - [`Error::Layout`](crate::Error::Layout) if the store, not a replica, holds another log's
    ///   records.
    /// - [`Error::Unwritable`](crate::Error::Unwritable) or [`Error::Store`](crate::Error::Store)
    ///   if a record or the lead cannot be stored.
    pub async fn follow(&self, endpoint: &Endpoint, log: Id<identity::Log>) -> Result<Ended> {
        if let Mode::Ended(_) = self.mode() {
            self.store.follow().await?;
        }
        let client = dial(endpoint, log).client();
        let mut backoff = BACKOFF.build();
        let mut keyspaces = HashMap::new();
        'follow: loop {
            let from = *self.store.end().borrow();
            let opened = client.bidi_streaming(Follow { from }, BUFFER, BUFFER).await;
            let (acknowledge, mut followed) = match opened {
                Ok(opened) => opened,
                Err(error) => {
                    debug!(error = %Report::new(&error), "failed to follow log");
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
                    Followed::Opened(id) => {
                        if self.store.adopt(id).await? {
                            info!("discarded the records of the log's previous id");
                            continue 'follow;
                        }
                    }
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
                debug!("followed stream ended");
                tokio::time::sleep(backoff.next().expect("the backoff has no limit")).await;
                continue;
            };
            self.store.lead(end).await?;
            info!(%end, "leading from end of log");
            return Ok(Ended {
                end,
                acknowledge,
                followed,
            });
        }
    }

    /// Hands the log over to its successor, returning whether the successor acknowledged the end
    /// within `bound` of its sending.
    ///
    /// Once the successor has read every record, ends the log on this store, which then takes no
    /// append, so the successor reads the end marker; once it acknowledges, this store becomes a
    /// replica. A log already ended here waits for the acknowledgement alone; a replica has
    /// nothing to hand over. Unacknowledged, the store stays ended.
    ///
    /// # Errors
    ///
    /// [`Error::Store`](crate::Error::Store) if a change of mode cannot be stored.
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
        info!(%end, "awaiting successor to acknowledge end of log");
        let mut acknowledged = self.acknowledged.subscribe();
        let acked = acknowledged.wait_for(|acked| *acked == Some(end));
        if tokio::time::timeout(bound, acked).await.is_err() {
            return Ok(false);
        }
        self.store.follow().await?;
        info!(%end, "following successor after end of log");
        Ok(true)
    }

    /// Completes once the store stops writing, after a failed commit, as fjall refuses every
    /// later write. A server then exits, to restart from the store's journal.
    pub async fn closed(&self) {
        self.store.closed().await;
    }

    /// Returns an in-process client of this log for `endpoint`, the log's own host's, whose id
    /// authors its records.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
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
            Message::Commit(commit) => self.commit(author, commit).await,
            Message::Subscribe(subscribe) => self.subscribe(author, subscribe).await,
            Message::Follow(follow) => self.follow_stream(author, follow).await,
        }
    }

    /// Sends `author`, a follower, every record from the offset asked for, then each as it is
    /// stored, then, to the successor, the end marker once the log has ended on this store; notes
    /// its acknowledgement.
    ///
    /// A successor's stream that has read every record counts as caught up, which
    /// [`Server::hand_over`] waits for; one asked from past the log's end, as [`ask`]'s, reads
    /// nothing. A replica's stream lasts until this server stops serving it. A store failure ends
    /// the stream.
    async fn follow_stream(&self, author: EndpointId, follow: WithChannels<Follow, Protocol>) {
        let WithChannels {
            inner: Follow { from },
            tx,
            mut rx,
            ..
        } = follow;
        let Some(follower) = (self.follows)(&author) else {
            let reason = format!("`{author}` not permitted to follow log");
            tx.send(Followed::Refused(reason)).await.ok();
            return;
        };
        let successor = follower == Follower::Successor;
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
                    warn!(%author, error = %Report::new(&error), "failed to read store");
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
            if successor && counted.is_none() && next == last {
                counted = Some(Counted::new(&self.caught_up));
            }
            let current = *mode.borrow_and_update();
            if let Mode::Ended(ended) = current
                && next == ended
                && successor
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

    /// Answers `author`'s batch once the store answers it ([`Server::submit`]). A store failure
    /// leaves it unanswered, and the writer sends it again.
    async fn commit(&self, author: EndpointId, commit: WithChannels<Commit, Protocol>) {
        let WithChannels {
            inner: Commit { puts },
            tx,
            ..
        } = commit;
        match self.submit(author, puts).await.await {
            Ok(answer) => drop(tx.send(answer).await),
            Err(Error::Unwritable { reason }) => {
                debug!(%author, reason, "batch refused");
            }
            Err(error) => warn!(%author, error = %Report::new(&error), "failed to store batch"),
        }
    }

    /// Answers each payload of the previous release's stream of appends `author` sends, in
    /// order, each committed as a batch of one ([`Server::submit`]). Payloads are queued as they
    /// arrive, so those sent together commit together. A store failure ends the stream
    /// unanswered, and the writer sends again on another.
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
            while let Ok(Some(Payload { bytes, end })) = rx.recv().await {
                let topic = topic.clone();
                let answer = self.submit(author, vec![Put { topic, bytes, end }]).await;
                if queued.send(answer).await.is_err() {
                    return;
                }
            }
        };
        let answering = async {
            let tx = tx;
            while let Some(answer) = queue.recv().await {
                let answer = match answer.await {
                    Ok(Committed::Stored(offsets)) => Answer::Appended(offsets.start),
                    Ok(Committed::Conflict { newest, .. }) => Answer::Conflict(newest),
                    Ok(Committed::Refused(reason)) => Answer::Refused(reason),
                    Err(Error::Unwritable { reason }) => {
                        debug!(%author, topic, reason, "append refused");
                        return;
                    }
                    Err(error) => {
                        warn!(%author, topic, error = %Report::new(&error), "failed to store append");
                        return;
                    }
                };
                if tx.send(answer).await.is_err() {
                    return;
                }
            }
        };
        tokio::join!(queueing, answering);
    }

    /// Queues `author`'s batch, `puts`, in the store, and returns the future of its answer.
    ///
    /// The batch is refused, and nothing stored, if it is empty or `author` does not write a
    /// record's topic; each topic's keyspace opens once every record is authorized.
    async fn submit(
        &self,
        author: EndpointId,
        puts: Vec<Put>,
    ) -> impl Future<Output = Result<Committed>> + use<> {
        let refusal = if puts.is_empty() {
            Some(String::from("an empty batch"))
        } else {
            puts.iter().find_map(|Put { topic, .. }| {
                refusal(topic).or_else(|| {
                    let writes = (self.writes)(&author, topic);
                    (!writes).then(|| format!("`{author}` not permitted to write `{topic}`"))
                })
            })
        };
        if let Some(reason) = refusal {
            return Either::Left(future::ready(Ok(Committed::Refused(reason))));
        }
        let stored = puts.into_iter().map(|Put { topic, bytes, end }| {
            let keyspace = self.store.keyspace(&topic)?;
            Ok(store::Put {
                keyspace,
                payload: bytes,
                end,
            })
        });
        let submitted = match stored.collect::<Result<Vec<_>>>() {
            Ok(puts) => self.store.submit(author, puts).await,
            Err(error) => Err(error),
        };
        match submitted {
            Ok(answer) => Either::Right(answer),
            Err(error) => Either::Left(future::ready(Err(error))),
        }
    }

    /// Sends the topic's records from the offset asked for: those stored when the subscription
    /// opens, the catch-up marker, then each as it is stored. Once the store takes another id, as
    /// a replica does after its leader's restore, it sends the reset and the new log's records
    /// from the first offset in the same way.
    ///
    /// A subscription never creates storage. A store failure ends the stream unanswered, and the
    /// subscriber subscribes again.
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
        let mut id = self.store.id();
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
            let held = self.store.id();
            if held != id {
                id = held;
                next = Offset::default();
                history = Some(*end.borrow_and_update());
                if tx.send(Item::Reset(id)).await.is_err() {
                    return;
                }
            }
            let records = match self.store.read(&topic, next, history).await {
                Ok(records) => records,
                Err(error) => {
                    warn!(%author, topic, error = %Report::new(&error), "failed to read store");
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

/// One follower's stream counted as caught up while it lives.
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

/// The end marker a follower read, after which its store leads the log ([`Server::follow`]).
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

    /// Acknowledges the end to the former leader, which then becomes a replica.
    ///
    /// Waits up to five seconds for the leader to end the stream, so the acknowledgement is
    /// delivered. If the leader misses it, it is sent again when the leader offers the marker
    /// again.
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
/// follower, waiting at most `bound`.
pub async fn ask(endpoint: &Endpoint, log: Id<identity::Log>, bound: Duration) -> Asked {
    let client = dial(endpoint, log).client();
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

/// Returns why the log refuses `topic` as a name, if it does: a topic is 1 to [`MAX_TOPIC`]
/// bytes.
fn refusal(topic: &str) -> Option<String> {
    (topic.is_empty() || topic.len() > MAX_TOPIC)
        .then(|| format!("invalid topic `{topic}`: must be 1 to {MAX_TOPIC} bytes"))
}

impl ProtocolHandler for Server {
    /// Answers each request on `connection` on a task of its own, authored by the remote, until
    /// the connection ends, aborting the requests left unanswered.
    ///
    /// A connection its peer left without closing, as when its process is killed or its machine
    /// sleeps, ends as a closed one does. A request that fails to read on an open connection is
    /// logged and ends it.
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let author = connection.remote_id();
        debug!(%author, "accepted connection");
        let mut handlers = JoinSet::new();
        loop {
            while handlers.try_join_next().is_some() {}
            match irpc::rpc::read_request::<Protocol>(&connection).await {
                Ok(Some(message)) => drop(handlers.spawn(self.clone().handle(author, message))),
                Ok(None) => return Ok(()),
                Err(error) if connection.close_reason().is_some() => {
                    debug!(%author, error = %Report::new(&error), "connection ended");
                    return Ok(());
                }
                Err(error) => {
                    warn!(%author, error = %Report::new(&error), "failed to read request");
                    return Err(error.into());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use futures_util::future;
    use futures_util::stream::BoxStream;
    use iroh::address_lookup::memory::MemoryLookup;
    use iroh::address_lookup::{self, AddressLookup};
    use iroh::protocol::Router;
    use irpc::channel::mpsc;

    use super::*;
    use crate::{Batch, Record};

    /// A payload of the test's topic.
    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    struct Note(u32);

    impl identity::Format for Note {
        const NAME: &'static str = "a note";
    }

    impl crate::Payload for Note {
        const TOPIC: &'static str = "note";
    }

    // Batches committed together are each stored whole at consecutive offsets, and committed in
    // groups: the log's end moves fewer times than once for each four batches.
    #[tokio::test(flavor = "multi_thread")]
    async fn batches_committed_together_commit_in_groups() {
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
        let writer = server.client(&endpoint).writer();
        let committed = future::join_all((0..COUNT / 2).map(|note| {
            let writer = writer.clone();
            async move {
                writer
                    .commit(Batch::new().put(&Note(note)).put(&Note(note)))
                    .await
            }
        }));
        let mut offsets: Vec<u64> = Vec::new();
        for committed in committed.await {
            let committed = committed.expect("the offsets");
            assert_eq!(u64::from(committed.end) - u64::from(committed.start), 2);
            offsets.extend(u64::from(committed.start)..u64::from(committed.end));
        }
        offsets.sort_unstable();
        assert_eq!(offsets, (0..u64::from(COUNT)).collect::<Vec<_>>());
        let commits = commits.await.expect("the count");
        assert!(
            commits <= COUNT / 8,
            "{commits} commits of {} batches",
            COUNT / 2
        );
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
            let put = store::Put {
                keyspace: keyspace.clone(),
                payload: Vec::new(),
                end: None,
            };
            match server.store.submit(author, vec![put]).await?.await? {
                Committed::Stored(offsets) => Ok::<_, Error>(offsets.start),
                answer => unreachable!("an unconditional batch: {answer:?}"),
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

    /// Serves `server` on `endpoint` on each of `alpns`.
    fn serve(server: &Server, endpoint: Endpoint, alpns: &[&'static [u8]]) -> Router {
        let router = Router::builder(endpoint);
        let router = alpns
            .iter()
            .fold(router, |router, alpn| router.accept(*alpn, server.clone()));
        router.spawn()
    }

    /// Returns the id of the log whose key is the key of 1.
    fn log_id() -> Id<identity::Log> {
        identity::SecretKey::from_bytes(&[1; 32])
            .public()
            .to_string()
            .parse()
            .expect("an id")
    }

    // A log's host serving the previous release's ALPN alone takes a batch of one record, on its
    // stream of appends, conditional or not, and refuses a batch of two, storing nothing; a host
    // serving both takes the batch of two.
    #[tokio::test(flavor = "multi_thread")]
    async fn previous_release_takes_a_batch_of_one() {
        let lookup = MemoryLookup::new();
        let dir = tempfile::tempdir().expect("a directory");
        let server = Server::open(dir.path(), |_, _| true).expect("the store");
        let two = Batch::new().put(&Note(1)).put(&Note(2)).clone();

        let router = serve(&server, bound(1, &lookup).await, &ALPNS[1..]);
        let writer = Log::new(bound(3, &lookup).await, log_id()).writer();
        let first = Batch::new().put_after(&Note(0), None).clone();
        let one = writer.commit(&first).await.expect("a batch of one");
        assert_eq!(one, Offset::from(0)..Offset::from(1));
        let stale = writer.commit(Batch::new().put_after(&Note(1), None)).await;
        assert!(
            matches!(stale, Err(Error::Conflict { expected: None, found }) if found == one.start),
            "{stale:?}"
        );
        let refused = writer.commit(&two).await;
        assert!(matches!(refused, Err(Error::Refused { .. })), "{refused:?}");
        assert_eq!(*server.store.end().borrow(), Offset::from(1));
        router.shutdown().await.expect("the router stops");

        let router = serve(&server, bound(1, &lookup).await, &ALPNS);
        let writer = Log::new(bound(4, &lookup).await, log_id()).writer();
        let both = writer.commit(&two).await.expect("a batch of two");
        assert_eq!(both, Offset::from(1)..Offset::from(3));
        router.shutdown().await.expect("the router stops");
    }

    /// Binds an endpoint under `key` on loopback alone, found through `lookup`.
    async fn bound(key: u8, lookup: &MemoryLookup) -> Endpoint {
        bound_at(key, lookup, lookup.clone(), LOOPBACK).await
    }

    /// Any port of the loopback address.
    const LOOPBACK: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

    /// Binds an endpoint under `key` at `at`, on loopback, found through `lookup` and finding
    /// others through `resolver`.
    async fn bound_at(
        key: u8,
        lookup: &MemoryLookup,
        resolver: impl AddressLookup,
        at: SocketAddr,
    ) -> Endpoint {
        let endpoint = Endpoint::builder(iroh::endpoint::presets::Minimal)
            .secret_key(identity::SecretKey::from_bytes(&[key; 32]))
            .relay_mode(iroh::RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr(at)
            .expect("a loopback address")
            .address_lookup(resolver)
            .bind()
            .await
            .expect("an endpoint");
        lookup.add_endpoint_info(endpoint.addr());
        endpoint
    }

    /// Returns the address `endpoint` is bound at, where the log's endpoint binds again after a
    /// restart ([`rebound`]).
    fn address(endpoint: &Endpoint) -> SocketAddr {
        endpoint.bound_sockets()[0]
    }

    /// Binds the endpoint of `key` again at `at`, once the endpoint bound there before has
    /// released it.
    ///
    /// A log host's endpoint keeps its address, its relay's URL, across restarts, so a dial begun
    /// while the host is down reaches it once it is back; `at` stands for that address.
    async fn rebound(key: u8, lookup: &MemoryLookup, at: SocketAddr) -> Endpoint {
        while std::net::UdpSocket::bind(at).is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        bound_at(key, lookup, lookup.clone(), at).await
    }

    /// The address lookup of `lookup` that counts each resolve, which iroh asks at each dial
    /// that has no open connection to the endpoint.
    #[derive(Debug)]
    struct Counted {
        lookup: MemoryLookup,
        resolves: watch::Sender<usize>,
    }

    impl AddressLookup for Counted {
        fn resolve(
            &self,
            endpoint: EndpointId,
        ) -> Option<BoxStream<'static, Result<address_lookup::Item, address_lookup::Error>>>
        {
            self.resolves.send_modify(|count| *count += 1);
            self.lookup.resolve(endpoint)
        }
    }

    // A replica follows the log without its end marker: it holds every record its leader
    // stores, the leader hands over to its successor alone, and once the successor leads under
    // the log's key the replica follows it there, holding the records the successor stores.
    #[tokio::test(flavor = "multi_thread")]
    async fn replica_follows_the_log_across_a_hand_over() {
        let lookup = MemoryLookup::new();
        let dirs: Vec<_> = (0..3)
            .map(|_| tempfile::tempdir().expect("a directory"))
            .collect();
        let log = log_id();
        let (successor, replica) = (bound(3, &lookup).await, bound(4, &lookup).await);
        let (named, copying) = (successor.id(), replica.id());
        let follows = move |endpoint: &EndpointId| match *endpoint {
            endpoint if endpoint == named => Some(Follower::Successor),
            endpoint if endpoint == copying => Some(Follower::Replica),
            _ => None,
        };
        let holds = |server: &Server, count: u64| {
            let mut end = server.store.end();
            async move {
                let held = end.wait_for(|end| u64::from(*end) == count);
                tokio::time::timeout(Duration::from_secs(30), held)
                    .await
                    .expect("the replica holds the records")
                    .expect("the store's end");
            }
        };

        let leader = Server::open(dirs[0].path(), |_, _| true)
            .expect("the store")
            .follows(follows);
        let writer = leader.client(&successor).writer();
        let notes = Batch::new()
            .put(&Note(0))
            .put(&Note(1))
            .put(&Note(2))
            .clone();
        writer.commit(&notes).await.expect("the batch");
        let endpoint = bound(1, &lookup).await;
        let at = address(&endpoint);
        let router = serve(&leader, endpoint, &ALPNS);
        let stores: Vec<_> = dirs[1..]
            .iter()
            .map(|dir| {
                let path = dir.path().join("log");
                Server::create_replica(&path).expect("the replica");
                Server::open(&path, |_, _| true)
                    .expect("the replica's store")
                    .follows(follows)
            })
            .collect();
        let (next, copy) = (stores[0].clone(), stores[1].clone());
        let following = tokio::spawn({
            let copy = copy.clone();
            async move { copy.follow(&replica, log).await }
        });
        holds(&copy, 3).await;

        let handing = tokio::spawn({
            let leader = leader.clone();
            async move { leader.hand_over(crate::ANSWER).await }
        });
        let ended = next.follow(&successor, log).await.expect("the follow");
        assert_eq!(ended.end(), Offset::from(3));
        ended.acknowledge().await;
        assert!(handing.await.expect("the task").expect("the handover"));
        assert_eq!(leader.mode(), Mode::Replica);
        router.shutdown().await.expect("the router stops");
        drop(router);
        assert!(!following.is_finished(), "the replica read no end marker");
        assert_eq!(copy.mode(), Mode::Replica);

        let router = serve(&next, rebound(1, &lookup, at).await, &ALPNS);
        let writer = next.client(&successor).writer();
        writer
            .commit(Batch::new().put(&Note(3)))
            .await
            .expect("the batch");
        holds(&copy, 4).await;
        assert!(!following.is_finished(), "the replica follows the log");
        router.shutdown().await.expect("the router stops");
    }

    // A log's store restored from a snapshot onto another machine takes a new id: the replica
    // discards the records it copied and copies the restored log, and a process's fold folds it
    // again from the first offset; each holds the snapshot's records and those stored after.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_restored_log_is_followed_again_from_its_first_offset() {
        let lookup = MemoryLookup::new();
        let (store, snapshot, replica_dir) = (
            tempfile::tempdir().expect("a directory"),
            tempfile::tempdir().expect("a directory"),
            tempfile::tempdir().expect("a directory"),
        );
        let log = log_id();
        let (resolves, mut resolved) = watch::channel(0);
        let counted = Counted {
            lookup: lookup.clone(),
            resolves,
        };
        let process = bound(3, &lookup).await;
        let replica = bound_at(4, &lookup, counted, LOOPBACK).await;
        let copying = replica.id();
        let follows =
            move |endpoint: &EndpointId| (*endpoint == copying).then_some(Follower::Replica);
        let leader = |dir: &Path, machine| {
            Server::open(dir, |_, _| true)
                .expect("the store")
                .machine(Some(machine))
                .expect("the machine")
                .follows(follows)
        };
        let notes = |fold: &watch::Receiver<Vec<Record<Note>>>| {
            fold.borrow()
                .iter()
                .map(|note| note.payload.0)
                .collect::<Vec<_>>()
        };
        let reached = |mut fold: watch::Receiver<Vec<Record<Note>>>, expected: Vec<u32>| async move {
            let reached = fold.wait_for(|folded| {
                folded
                    .iter()
                    .map(|note| note.payload.0)
                    .eq(expected.iter().copied())
            });
            let reached = tokio::time::timeout(Duration::from_secs(30), reached)
                .await
                .map(|folded| folded.map(drop));
            let folded = notes(&fold);
            assert!(
                matches!(reached, Ok(Ok(()))),
                "the fold reaches {expected:?}: {folded:?}"
            );
        };

        let first = leader(store.path(), "first");
        let endpoint = bound(1, &lookup).await;
        let at = address(&endpoint);
        let router = serve(&first, endpoint, &ALPNS);
        let path = replica_dir.path().join("log");
        Server::create_replica(&path).expect("the replica");
        let copy = Server::open(&path, |_, _| true)
            .expect("the replica's store")
            .follows(follows);
        let following = tokio::spawn({
            let copy = copy.clone();
            async move { copy.follow(&replica, log).await }
        });
        let client = Log::new(process, log);
        let writer = client.writer();
        writer
            .commit(Batch::new().put(&Note(0)))
            .await
            .expect("a batch");
        resolved.borrow_and_update();
        router.shutdown().await.expect("the router stops");
        drop((router, first));
        copied(store.path(), snapshot.path()).await;
        // The replica dials the log while it is down.
        resolved.changed().await.expect("the replica's lookup");

        let first = leader(store.path(), "first");
        let router = serve(&first, rebound(1, &lookup, at).await, &ALPNS);
        writer
            .commit(Batch::new().put(&Note(1)))
            .await
            .expect("a batch");
        let fold = client
            .fold(Vec::<Record<Note>>::push)
            .await
            .expect("the fold");
        assert_eq!(notes(&fold), [0, 1]);
        let copied_fold = copy
            .client(&bound(5, &lookup).await)
            .fold(Vec::<Record<Note>>::push)
            .await
            .expect("the replica's fold");
        reached(copied_fold.clone(), vec![0, 1]).await;
        router.shutdown().await.expect("the router stops");
        drop((router, first));
        released(store.path()).await;

        let restored = leader(snapshot.path(), "second");
        let router = serve(&restored, rebound(1, &lookup, at).await, &ALPNS);
        writer
            .commit(Batch::new().put(&Note(2)))
            .await
            .expect("a batch");
        reached(fold, vec![0, 2]).await;
        reached(copied_fold, vec![0, 2]).await;
        assert!(
            !following.is_finished(),
            "the replica follows the restored log"
        );
        router.shutdown().await.expect("the router stops");
    }

    /// Waits until no store holds the lock of the store in `dir`: a dropped store's writer
    /// thread holds it until it exits.
    async fn released(dir: &Path) {
        let lock = dir.join("lock");
        let held = || {
            std::fs::File::options()
                .read(true)
                .write(true)
                .open(&lock)
                .is_ok_and(|file| file.try_lock().is_err())
        };
        while held() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Copies the store in `from`, once released, into `to`, as a snapshot of its disk holds it.
    async fn copied(from: &Path, to: &Path) {
        released(from).await;
        for entry in walk(from) {
            let target = to.join(entry.strip_prefix(from).expect("below the store"));
            if entry.is_dir() {
                std::fs::create_dir_all(&target).expect("a directory");
            } else {
                std::fs::copy(&entry, &target).expect("a copy");
            }
        }
    }

    /// Returns every path below `dir`, each directory before its entries.
    fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
        let mut paths = Vec::new();
        for entry in std::fs::read_dir(dir).expect("a directory") {
            let path = entry.expect("an entry").path();
            paths.push(path.clone());
            if path.is_dir() {
                paths.extend(walk(&path));
            }
        }
        paths
    }

    // The end marker is taken again: a follower that leads from the marker and stops before it
    // acknowledges it, and a leader whose log ended on its store and which starts again without
    // the acknowledgement: the leader sends the marker again, the follower, which already leads
    // at that end, acknowledges it, and the leader hands over.
    #[tokio::test(flavor = "multi_thread")]
    async fn end_marker_delivered_again_is_acknowledged_again() {
        let lookup = MemoryLookup::new();
        let (first, second) = (
            tempfile::tempdir().expect("a directory"),
            tempfile::tempdir().expect("a directory"),
        );
        let replica = second.path().join("log");
        let log = log_id();
        let follower = bound(3, &lookup).await;
        let followed = follower.id();

        let successor =
            move |endpoint: &EndpointId| (*endpoint == followed).then_some(Follower::Successor);
        let leader = Server::open(first.path(), |_, _| true)
            .expect("the store")
            .follows(successor);
        let writer = leader.client(&follower).writer();
        let notes = Batch::new()
            .put(&Note(0))
            .put(&Note(1))
            .put(&Note(2))
            .clone();
        writer.commit(&notes).await.expect("the batch");
        let end = leader.store.end_log().await.expect("the log ends");
        assert_eq!(end, Offset::from(3));
        let router = serve(&leader, bound(1, &lookup).await, &ALPNS);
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
        let leader = reopened.follows(successor);
        assert_eq!(leader.mode(), Mode::Ended(end));
        let router = serve(&leader, bound(1, &lookup).await, &ALPNS);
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
