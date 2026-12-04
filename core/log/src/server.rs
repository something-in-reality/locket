//! The log's [`Server`] and its replication between the store hosts.

mod store;

use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::{self, Either};
use futures_util::{Stream, stream};
use identity::{EndpointId, Host, Id, Report};
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use irpc::WithChannels;
use net::{ANSWER, Endpoint};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

use crate::client::{BACKOFF, Log};
use crate::error::{Error, Result};
use crate::offset::Offset;
use crate::protocol::{
    Commit, Committed, Follow, Followed, Item, Leader, Message, Named, Protocol, Put, Subscribe,
};
use crate::record::Record;
use crate::topic::Topic;
use crate::{ALPN, Authorizer};
pub use store::Role;
use store::{READ, Store};

/// How many requests wait for the server from a client in process.
const QUEUE: usize = 64;

/// How many records a follower stores ahead of their acknowledgement by the store.
const PIPELINE: usize = 256;

/// How many items a follower's stream buffers.
const BUFFER: usize = 64;

/// The log's server on a store host: an iroh protocol handler over a fjall store, served at the
/// host's own endpoint.
///
/// Each request is put to the server's [`Authorizer`] as it arrives, for the endpoint of the
/// connection it arrived on, its principal: a batch is stored whole if its principal appends to
/// each record's topic and stored not at all otherwise; a subscription is opened if its principal
/// reads the topic; a follower's stream is opened if its principal follows the log. A topic
/// nobody has written reads as empty. A record's author is its principal, and its time the log's
/// clock, which never decreases. The server holds every record.
///
/// The log is replicated as Kafka replicates a partition: one store leads the log and takes
/// appends, and the others are replicas that follow it and serve reads ([`Role`]). The leader is
/// the store host the log's newest record naming one names ([`Authorizer::leader`]); a store that
/// takes no append answers a batch with the leader it knows. [`Server::run`] runs the store's
/// part.
///
/// # Examples
///
/// A store host serving the log at its own endpoint beside the other store hosts it knows:
///
/// ```no_run
/// use log::Authorizer;
/// use log::server::Server;
///
/// # async fn serve(
/// #     host: net::Endpoint,
/// #     stores: Vec<identity::Id<identity::Host>>,
/// #     authorizer: impl Authorizer,
/// # ) -> log::Result<()> {
/// let server = Server::open("/var/lib/locket/log", host.id(), authorizer)?;
/// let _router = host.router().accept(log::ALPN, server.clone()).spawn();
/// tokio::select! {
///     ran = server.run(&host, stores) => match ran? {},
///     () = server.closed() => {}
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct Server {
    authorizer: Arc<dyn Authorizer>,
    store: Store,
    bound: Duration,
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl Server {
    /// Opens or creates the store of `host`, the endpoint of the host it is on, in `dir`,
    /// serving each request `authorizer` admits. It takes no append until [`Server::run`] takes
    /// the lead.
    ///
    /// # Errors
    ///
    /// [`Error::Store`](crate::Error::Store) if the store cannot be opened, and
    /// [`Error::Layout`](crate::Error::Layout) or [`Error::Entry`](crate::Error::Entry) if it
    /// holds other than what it writes.
    pub fn open(
        dir: impl AsRef<Path>,
        host: EndpointId,
        authorizer: impl Authorizer,
    ) -> Result<Server> {
        Ok(Server {
            authorizer: Arc::new(authorizer),
            store: Store::open(dir.as_ref(), host)?,
            bound: ANSWER,
        })
    }

    /// Returns the server with its store on `machine`, an identity of the machine that holds no
    /// disk of it, before it serves: a store first records it; a store recorded on another
    /// machine, as one restored from a disk's snapshot onto a new machine, takes a new log id, so
    /// the log is as the snapshot holds it and every fold and replica of it starts again from the
    /// first offset once it leads. `None` changes nothing.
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

    /// Returns the store's role.
    #[must_use]
    pub fn role(&self) -> Role {
        self.store.state().borrow().role
    }

    /// Runs the store's part of the log, its host's endpoint `endpoint` dialling `stores`, the
    /// other store hosts it knows, the first leading while no record names a leader, until the
    /// store fails.
    ///
    /// - A store whose newest record naming a leader names another host, and that took it,
    ///   becomes a replica.
    /// - A replica follows the leader its newest record naming one names, or the first of
    ///   `stores` but its own host, into the store. Once it holds every record that store held
    ///   when it followed, it leads if its newest record naming a leader names its host, at once
    ///   and as each later one is stored, and follows the leader another names.
    /// - A leader, and a replica whose newest record naming a leader names its host, first asks
    ///   the other store hosts for their newest record naming a leader: it follows a store host
    ///   that answers with a later one, and else leads once one answers, or at once without
    ///   another store host or, holding no record naming a leader, as a new log's store, without
    ///   an answer; while none answers it asks again on the client's backoff. So a store
    ///   restored from an old snapshot leads on no stale record.
    /// - A replica that knows no leader, or whose followed store refuses it, as one whose process
    ///   has restarted and not yet read the record naming the replica's host, tries again on the
    ///   client's backoff.
    ///
    /// # Errors
    ///
    /// - [`Error::Layout`](crate::Error::Layout) if the store, not a replica, holds another log's
    ///   records.
    /// - [`Error::Unwritable`](crate::Error::Unwritable) or [`Error::Store`](crate::Error::Store)
    ///   if a record or a change of role cannot be stored.
    pub async fn run(
        &self,
        endpoint: &Endpoint,
        stores: impl IntoIterator<Item = Id<Host>>,
    ) -> Result<Infallible> {
        let host = self.store.host();
        let stores: Vec<EndpointId> = (stores.into_iter())
            .map(EndpointId::from)
            .filter(|store| *store != host)
            .collect();
        let mut state = self.store.state();
        let mut backoff = BACKOFF;
        loop {
            let current = *state.borrow_and_update();
            if current.hands_over(host) {
                self.store.follow().await?;
                info!(leader = ?current.leader(), "handed log over");
                continue;
            }
            if current.takes(host) {
                if state.changed().await.is_err() {
                    return Err(fjall::Error::Poisoned.into());
                }
                continue;
            }
            let named = current.leader();
            let followed = if current.role == Role::Leader || named == Some(host) {
                match self.asked(endpoint, &stores, named, current.named).await {
                    Asked::Lead => {
                        backoff = BACKOFF;
                        let from = self.store.lead().await?;
                        info!(%from, "leading log");
                        continue;
                    }
                    Asked::Follow(store) => Some(store),
                    Asked::Unanswered => {
                        debug!("no other store host answered");
                        tokio::time::sleep(backoff.next()).await;
                        continue;
                    }
                }
            } else {
                named.or_else(|| stores.first().copied())
            };
            let Some(followed) = followed.filter(|followed| *followed != host) else {
                debug!("store knows no leader to follow");
                tokio::time::sleep(backoff.next()).await;
                continue;
            };
            if current.role == Role::Leader {
                self.store.follow().await?;
            }
            match self.follow(endpoint, followed).await {
                Ok(()) => backoff = BACKOFF,
                Err(Error::Refused { reason }) => {
                    debug!(%followed, reason, "store refused follower");
                    tokio::time::sleep(backoff.next()).await;
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Asks `stores`, and the leader `named` names, for their newest record naming a leader, each
    /// within the server's bound, and returns what this store, whose newest is `own`, does.
    async fn asked(
        &self,
        endpoint: &Endpoint,
        stores: &[EndpointId],
        named: Option<EndpointId>,
        own: Option<Named>,
    ) -> Asked {
        let host = self.store.host();
        let mut asked: Vec<EndpointId> = stores.to_vec();
        asked.extend(named.filter(|named| *named != host && !stores.contains(named)));
        if asked.is_empty() {
            return Asked::Lead;
        }
        let answers = future::join_all(asked.iter().map(|store| async move {
            let client = endpoint.client::<Protocol>(*store, ALPN);
            let answer = tokio::time::timeout(self.bound, client.rpc(Leader)).await;
            (*store, answer.ok().and_then(Result::ok))
        }))
        .await;
        let later = answers.iter().filter_map(|(store, answer)| {
            let named = (*answer)??;
            own.is_none_or(|own| named.at > own.at)
                .then_some((named.at, *store))
        });
        if let Some((_, store)) = later.max() {
            return Asked::Follow(store);
        }
        if own.is_none() || answers.iter().any(|(_, answer)| answer.is_some()) {
            Asked::Lead
        } else {
            Asked::Unanswered
        }
    }

    /// Completes once the store stops writing, after a failed commit, as fjall refuses every
    /// later write. A server then exits, to restart from the store's journal.
    pub async fn closed(&self) {
        self.store.closed().await;
    }

    /// Returns every record the store holds from `from`, with its topic, in offset order, then
    /// each as it is stored, without end: the store's own copy, on a leader or a replica alike.
    ///
    /// The stream reads the store in process, with no request and no [`Authorizer`]: it is the
    /// store host's own reader of every topic, as a store host keeps the blobs the log names.
    ///
    /// # Errors
    ///
    /// An item is [`Error::Store`](crate::Error::Store), [`Error::Entry`](crate::Error::Entry)
    /// or [`Error::Layout`](crate::Error::Layout) if the store cannot be read, and the stream ends
    /// after it.
    pub fn records(
        &self,
        from: Offset,
    ) -> impl Stream<Item = Result<(Topic, Record<Vec<u8>>)>> + Send + Unpin + 'static {
        let reading = Reading {
            store: self.store.clone(),
            end: self.store.end(),
            next: from,
            read: VecDeque::new(),
            read_to: Offset::default(),
            failed: false,
        };
        Box::pin(stream::unfold(reading, Reading::next))
    }

    /// Returns a client of the log for `endpoint`, whose id authors its records: it reaches this
    /// store in process and dials the leader this store names.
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
        Log::local(
            endpoint.clone(),
            self.store.host(),
            irpc::Client::local(requests),
        )
    }

    /// Follows the store of `followed`, dialled with `endpoint`, into this store from its end,
    /// until this store leads or its newest record naming a leader names another store to follow.
    ///
    /// Each record is stored at its offset. An empty store adopts the followed store's log id,
    /// and a replica holding another id's records discards them and follows from the first
    /// offset once the followed store leads. Once the stream has sent every record its store held
    /// when it opened, the store decides from its newest record naming a leader, at once and as
    /// each later one is stored: it leads if the record names its host. While the followed store
    /// does not answer, the stream is reopened after the backoff; records stored before a stream
    /// ends stay stored.
    ///
    /// # Errors
    ///
    /// - [`Error::Refused`](crate::Error::Refused) if the followed store refuses this follower.
    /// - [`Error::Layout`](crate::Error::Layout) if the store, not a replica, holds another log's
    ///   records.
    /// - [`Error::Unwritable`](crate::Error::Unwritable) or [`Error::Store`](crate::Error::Store)
    ///   if a record or the lead cannot be stored.
    async fn follow(&self, endpoint: &Endpoint, followed: EndpointId) -> Result<()> {
        let host = self.store.host();
        let client = endpoint.client::<Protocol>(followed, ALPN);
        let mut backoff = BACKOFF;
        let mut keyspaces = HashMap::new();
        loop {
            let from = *self.store.end().borrow();
            let mut stream = match client.server_streaming(Follow { from }, BUFFER).await {
                Ok(stream) => stream,
                Err(error) => {
                    debug!(%followed, error = %Report::new(&error), "failed to follow store");
                    tokio::time::sleep(backoff.next()).await;
                    continue;
                }
            };
            let mut pending = VecDeque::new();
            let mut live = false;
            while let Ok(Some(item)) = stream.recv().await {
                let decides = match item {
                    Followed::Opened { log, leads } => {
                        let empty = from == Offset::default();
                        if log != self.store.id() && !(leads || empty) {
                            debug!(%followed, "followed store holds another log and leads none");
                            break;
                        }
                        if self.store.adopt(log).await? {
                            info!("discarded the records of the log's previous id");
                            break;
                        }
                        false
                    }
                    Followed::Refused(reason) => return Err(Error::Refused { reason }),
                    Followed::Record(topic, record) => {
                        backoff = BACKOFF;
                        let leader = self.authorizer.leader(&topic, &record.payload);
                        if !keyspaces.contains_key(&topic) {
                            let keyspace = self.store.keyspace(topic.as_str())?;
                            keyspaces.insert(topic.clone(), keyspace);
                        }
                        let keyspace = &keyspaces[&topic];
                        pending.push_back(self.store.ingest(keyspace, record, leader).await?);
                        if pending.len() > PIPELINE
                            && let Some(stored) = pending.pop_front()
                        {
                            stored.await?;
                        }
                        live && leader.is_some()
                    }
                    Followed::Live => {
                        live = true;
                        true
                    }
                };
                if decides {
                    for stored in pending.drain(..) {
                        stored.await?;
                    }
                    match self.store.state().borrow().leader() {
                        Some(leader) if leader == host => {}
                        Some(leader) if leader != followed => return Ok(()),
                        _ => continue,
                    }
                    let from = self.store.lead().await?;
                    info!(%from, "leading log");
                    return Ok(());
                }
            }
            for stored in pending {
                stored.await?;
            }
            debug!(%followed, "followed stream ended");
            tokio::time::sleep(backoff.next()).await;
        }
    }

    /// Answers one request of `author`'s.
    async fn handle(self, author: EndpointId, message: Message) {
        match message {
            Message::Commit(commit) => self.commit(author, commit).await,
            Message::Subscribe(subscribe) => self.subscribe(author, subscribe).await,
            Message::Follow(follow) => self.follow_stream(author, follow).await,
            Message::Leader(leader) => {
                let named = self.store.state().borrow().named;
                drop(leader.tx.send(named).await);
            }
        }
    }

    /// Sends `author`, a follower, every record from the offset asked for, the catch-up marker
    /// once it has sent each the store held when the stream opened, then each as it is stored.
    /// One asked from past the store's end reads the marker alone. A store failure ends the
    /// stream.
    async fn follow_stream(&self, author: EndpointId, follow: WithChannels<Follow, Protocol>) {
        let WithChannels {
            inner: Follow { from },
            tx,
            ..
        } = follow;
        if !self.authorizer.follows(&author) {
            let reason = format!("`{author}` not permitted to follow log");
            tx.send(Followed::Refused(reason)).await.ok();
            return;
        }
        let host = self.store.host();
        let leads = self.store.state().borrow().takes(host);
        let opened = Followed::Opened {
            log: self.store.id(),
            leads,
        };
        if tx.send(opened).await.is_err() {
            return;
        }
        let mut end = self.store.end();
        let history = *end.borrow_and_update();
        let (mut next, mut live) = (from, false);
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
            if !live && next >= history {
                live = true;
                if tx.send(Followed::Live).await.is_err() {
                    return;
                }
            }
            tokio::select! {
                () = tx.closed() => return,
                changed = end.changed() => if changed.is_err() {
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

    /// Queues `author`'s batch, `puts`, in the store, each record with the leader it names, and
    /// returns the future of its answer.
    ///
    /// The batch is refused, and nothing stored, if it is empty or `author` does not append to a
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
                let appends = self.authorizer.appends(&author, topic);
                (!appends).then(|| format!("`{author}` not permitted to append to `{topic}`"))
            })
        };
        if let Some(reason) = refusal {
            return Either::Left(future::ready(Ok(Committed::Refused(reason))));
        }
        let stored = puts.into_iter().map(|Put { topic, bytes, end }| {
            let keyspace = self.store.keyspace(topic.as_str())?;
            Ok(store::Put {
                keyspace,
                leader: self.authorizer.leader(&topic, &bytes),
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
    /// A subscription a principal that does not read the topic opens is refused. A subscription
    /// never creates storage. A store failure ends the stream unanswered, and the subscriber
    /// subscribes again.
    async fn subscribe(&self, author: EndpointId, subscribe: WithChannels<Subscribe, Protocol>) {
        let WithChannels {
            inner: Subscribe { topic, from, log },
            tx,
            ..
        } = subscribe;
        if !self.authorizer.reads(&author, &topic) {
            let reason = format!("`{author}` not permitted to read `{topic}`");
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
            let records = match self.store.read(topic.as_str(), next, history).await {
                Ok(records) => records,
                Err(error) => {
                    warn!(%author, %topic, error = %Report::new(&error), "failed to read store");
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

/// What a store that may lead does once it has asked the other store hosts
/// ([`Server::asked`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    /// Lead: no store host answered with a later record naming a leader, or there is none.
    Lead,
    /// Follow this store host, which answered with a later record naming a leader.
    Follow(EndpointId),
    /// Ask again: no store host answered.
    Unanswered,
}

/// The state of [`Server::records`]: the records read and not yet yielded, the offset the next
/// read starts at, and the store's end the last read reached.
struct Reading {
    store: Store,
    end: watch::Receiver<Offset>,
    next: Offset,
    read: VecDeque<(Topic, Record<Vec<u8>>)>,
    read_to: Offset,
    failed: bool,
}

impl Reading {
    /// Yields the next record, reading the store from the next offset when none is read, and
    /// waiting for the store's end to pass it.
    async fn next(mut self) -> Option<(Result<(Topic, Record<Vec<u8>>)>, Reading)> {
        loop {
            if self.failed {
                return None;
            }
            if let Some((topic, record)) = self.read.pop_front() {
                self.next = record.offset.next();
                return Some((Ok((topic, record)), self));
            }
            let end = *self.end.borrow_and_update();
            if self.next < end && self.read_to < end {
                match self.store.read_all(self.next, end).await {
                    Ok(records) => {
                        if records.len() < READ {
                            self.read_to = end;
                        }
                        self.read.extend(records);
                    }
                    Err(error) => {
                        self.failed = true;
                        return Some((Err(error), self));
                    }
                }
                continue;
            }
            self.end.changed().await.ok()?;
        }
    }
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
    use std::path::PathBuf;

    use futures_util::{FutureExt as _, future};
    use identity::Format as _;
    use iroh::protocol::Router;
    use irpc::channel::mpsc;
    use tokio::sync::watch;
    use tokio::task::JoinHandle;

    use super::*;
    use crate::{Batch, Payload as _, Record, Topic};

    /// A payload of the tests' topic.
    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    struct Note(u32);

    impl identity::Format for Note {
        const NAME: &'static str = "a note";
    }

    impl crate::Payload for Note {
        const TOPIC: Topic = Topic::from_static("note");
    }

    /// A record naming the store host of the key of its seed to lead the log.
    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    struct Leader(u8);

    impl identity::Format for Leader {
        const NAME: &'static str = "a leader";
    }

    impl crate::Payload for Leader {
        const TOPIC: Topic = Topic::from_static("leader");
    }

    /// The tests' authorizer: every principal appends and reads, every one but [`OUTSIDER`]
    /// follows, and a [`Leader`] names its store host.
    #[derive(Debug, Clone, Copy)]
    struct Locket;

    impl Authorizer for Locket {
        fn appends(&self, _: &EndpointId, _: &Topic) -> bool {
            true
        }

        fn reads(&self, _: &EndpointId, _: &Topic) -> bool {
            true
        }

        fn follows(&self, principal: &EndpointId) -> bool {
            *principal != endpoint(OUTSIDER)
        }

        fn leader(&self, topic: &Topic, payload: &[u8]) -> Option<EndpointId> {
            let leader = (*topic == Leader::TOPIC).then(|| Leader::decode(payload).ok());
            leader.flatten().map(|Leader(seed)| endpoint(seed))
        }
    }

    /// The seeds of the store hosts' keys, the first leading a new log.
    const STORES: [u8; 3] = [5, 6, 7];

    /// The seed of the key of an endpoint that does not follow the log.
    const OUTSIDER: u8 = 3;

    /// The bound of a test server's asks of the other store hosts.
    const BOUND: Duration = Duration::from_millis(500);

    /// The longest a test waits for a store to reach a state.
    const WAIT: Duration = Duration::from_secs(30);

    // Batches committed together are each stored whole at consecutive offsets, and committed in
    // groups: the log's end moves fewer times than once for each four batches.
    #[tokio::test(flavor = "multi_thread")]
    async fn batches_committed_together_commit_in_groups() {
        let network = net::Loopback::stable();
        const COUNT: u32 = 512;
        let dir = tempfile::tempdir().expect("a directory");
        let endpoint = bound(&network, 1).await;
        let server = Server::open(dir.path(), endpoint.id(), Locket).expect("the store");
        server.store.lead().await.expect("the lead");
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
        let server = Server::open(dir.path(), author, Locket).expect("the store");
        server.store.lead().await.expect("the lead");
        let keyspace = server.store.keyspace("note").expect("the topic's keyspace");
        let append = || async {
            let put = store::Put {
                keyspace: keyspace.clone(),
                payload: Vec::new(),
                end: None,
                leader: None,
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
            topic: Topic::from_static("note"),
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

    // The store's records stream every record from the offset asked for, across topics and reads
    // of the history, in offset order, then a record stored once they are read.
    #[tokio::test]
    async fn records_stream_the_store_then_each_record_stored() {
        use futures_util::StreamExt as _;

        let dir = tempfile::tempdir().expect("a directory");
        let author = identity::SecretKey::from_bytes(&[2; 32]).public();
        let server = Server::open(dir.path(), author, Locket).expect("the store");
        server.store.lead().await.expect("the lead");
        let append = |topic: &'static str| {
            let keyspace = server.store.keyspace(topic).expect("the topic's keyspace");
            async {
                let put = store::Put {
                    keyspace,
                    payload: Vec::new(),
                    end: None,
                    leader: None,
                };
                match server.store.submit(author, vec![put]).await?.await? {
                    Committed::Stored(offsets) => Ok::<_, Error>(offsets.start),
                    answer => unreachable!("an unconditional batch: {answer:?}"),
                }
            }
        };
        let mut history = Vec::new();
        for index in 0..=READ {
            let topic = if index % 2 == 0 {
                "note"
            } else {
                "site/blobs/pages"
            };
            history.push((append(topic).await.expect("a record"), topic));
        }

        let mut records = server.records(history[1].0);
        let mut read = Vec::new();
        for _ in 1..history.len() {
            let (topic, record) = records.next().await.expect("a record").expect("readable");
            read.push((record.offset, topic.as_str().to_owned()));
        }
        let expected = history[1..]
            .iter()
            .map(|(offset, topic)| (*offset, (*topic).to_owned()));
        assert_eq!(read, expected.collect::<Vec<_>>());
        assert!(
            records.next().now_or_never().is_none(),
            "a record past the store's end"
        );
        let live = append("note").await.expect("a live record");
        let next = records.next().await.expect("a record").expect("readable");
        assert_eq!(next.1.offset, live);
    }

    /// Serves `server` on `endpoint`.
    fn serve(server: &Server, endpoint: Endpoint) -> Router {
        endpoint.router().accept(ALPN, server.clone()).spawn()
    }

    /// Returns the endpoint of the key of `seed`.
    fn endpoint(seed: u8) -> EndpointId {
        identity::SecretKey::from_bytes(&[seed; 32]).public()
    }

    /// Returns the ids of the store hosts of [`STORES`].
    fn stores() -> Vec<Id<Host>> {
        let id = |seed| endpoint(seed).to_string().parse().expect("an id");
        STORES.map(id).to_vec()
    }

    /// Binds an endpoint under `key` on `network`.
    async fn bound(network: &net::Loopback, key: u8) -> Endpoint {
        let key = identity::SecretKey::from_bytes(&[key; 32]);
        let builder = net::Builder::new(key, None)
            .loopback(network)
            .admit(net::Open);
        builder.bind().await.expect("an endpoint")
    }

    /// A store host of a test: the seed of its key, its store's directory and machine, its
    /// network, and its server, router and run while it runs.
    struct Node {
        seed: u8,
        dir: PathBuf,
        machine: Option<&'static str>,
        network: net::Loopback,
        running: Option<(Server, Router, JoinHandle<Result<Infallible>>)>,
    }

    impl Node {
        /// Returns the stopped store host of `seed` on `network` with its store in `dir`, a
        /// replica unless `leads`, which makes it the leader of a new log.
        fn new(network: &net::Loopback, seed: u8, dir: &Path, leads: bool) -> Node {
            let dir = dir.join("log");
            if !leads {
                Server::create_replica(&dir).expect("the replica");
            }
            Node {
                seed,
                dir,
                machine: None,
                network: network.clone(),
                running: None,
            }
        }

        /// Opens the host's store as the store of the host of `seed`, bounded by [`BOUND`].
        fn open_as(&self, seed: u8) -> Server {
            let server = Server::open(&self.dir, endpoint(seed), Locket).expect("the store");
            let server = server.machine(self.machine).expect("the machine");
            Server {
                bound: BOUND,
                ..server
            }
        }

        /// Starts the host: serves its store at its endpoint and runs it.
        async fn start(&mut self) {
            self.start_as(self.seed).await;
        }

        /// Starts the host with its store opened as the store of the host of `seed`.
        async fn start_as(&mut self, seed: u8) {
            let server = self.open_as(seed);
            let endpoint = bound(&self.network, self.seed).await;
            let router = serve(&server, endpoint.clone());
            let run = tokio::spawn({
                let server = server.clone();
                async move { server.run(&endpoint, stores()).await }
            });
            self.running = Some((server, router, run));
        }

        /// Stops the host, as its process ending does, once its store is released.
        async fn stop(&mut self) {
            if let Some((server, router, run)) = self.running.take() {
                run.abort();
                assert!(run.await.is_err_and(|error| error.is_cancelled()));
                router.shutdown().await.expect("the router stops");
                drop(server);
            }
            released(&self.dir).await;
        }

        /// Returns the running store's server.
        fn server(&self) -> &Server {
            &self.running.as_ref().expect("a running host").0
        }

        /// Waits until the running store takes appends, or takes none, as `takes` states.
        async fn takes(&self, takes: bool) {
            let host = endpoint(self.seed);
            let mut state = self.server().store.state();
            let reached = state.wait_for(|state| state.takes(host) == takes);
            tokio::time::timeout(WAIT, reached)
                .await
                .unwrap_or_else(|_| panic!("host {} takes {takes} within {WAIT:?}", self.seed))
                .expect("the store's state");
        }

        /// Waits until the running store's end is `end`.
        async fn holds(&self, end: Offset) {
            let mut ends = self.server().store.end();
            let held = ends.wait_for(|held| *held == end);
            tokio::time::timeout(WAIT, held)
                .await
                .unwrap_or_else(|_| panic!("host {} holds {end} within {WAIT:?}", self.seed))
                .expect("the store's end");
        }

        /// Waits until the running store holds `leader`'s log, its id and its records to `end`.
        /// The store takes the id once it has discarded another log's records.
        async fn copies(&self, leader: &Node, end: Offset) {
            let (store, id) = (&self.server().store, leader.server().store.id());
            let mut ends = store.end();
            let held = ends.wait_for(|held| *held == end && store.id() == id);
            tokio::time::timeout(WAIT, held)
                .await
                .unwrap_or_else(|_| panic!("host {} copies {end} within {WAIT:?}", self.seed))
                .expect("the store's end");
        }

        /// Returns every record the running store holds, with its topic.
        async fn records(&self) -> Vec<(Topic, Record<Vec<u8>>)> {
            let store = &self.server().store;
            let end = *store.end().borrow();
            let mut records: Vec<(Topic, Record<Vec<u8>>)> = Vec::new();
            loop {
                let next = records
                    .last()
                    .map_or(Offset::default(), |(_, last)| last.offset.next());
                if next >= end {
                    return records;
                }
                records.extend(store.read_all(next, end).await.expect("the records"));
            }
        }
    }

    /// Returns a client of the log on `network`, as a writer elsewhere holds it.
    async fn writer(network: &net::Loopback) -> crate::Writer {
        Log::new(bound(network, 2).await, stores()).writer()
    }

    /// Commits `payload` alone through `writer`, and returns its offset.
    async fn commit(writer: &crate::Writer, payload: &impl crate::Payload) -> Offset {
        let committed = writer.commit(Batch::new().put(payload)).await;
        committed.expect("the batch").start
    }

    /// Requires `writer`'s commit to go unanswered: no store takes it.
    async fn unanswered(writer: &crate::Writer) {
        let committed = tokio::time::timeout(BOUND * 2, commit(writer, &Note(u32::MAX))).await;
        assert!(committed.is_err(), "a store took an append");
    }

    // The log moves to the replica a record names while writers append: the leader takes the
    // record naming it as its last and none after, and follows it; the named replica leads from
    // the record after it, and never while the leader takes appends. Each append either commits
    // and is in the new leader's log at its offset, or fails with a typed error and is in no
    // store; the former leader and another replica hold the new leader's records. An endpoint
    // that does not follow the log is refused its stream.
    #[tokio::test(flavor = "multi_thread")]
    async fn log_moves_to_the_replica_a_record_names() {
        let network = net::Loopback::stable();
        let dir = tempfile::tempdir().expect("a directory");
        let mut a = Node::new(&network, 5, &dir.path().join("a"), true);
        let mut b = Node::new(&network, 6, &dir.path().join("b"), false);
        let mut c = Node::new(&network, 7, &dir.path().join("c"), false);
        for node in [&mut a, &mut b, &mut c] {
            node.start().await;
        }
        let (mut leads, mut named) = (a.server().store.state(), b.server().store.state());
        let watched = tokio::spawn(async move {
            loop {
                let both = leads.borrow_and_update().takes(endpoint(5))
                    && named.borrow_and_update().takes(endpoint(6));
                assert!(!both, "two stores take appends");
                tokio::select! {
                    changed = leads.changed() => changed.expect("a's state"),
                    changed = named.changed() => changed.expect("b's state"),
                }
            }
        });
        let operator = writer(&network).await;
        commit(&operator, &Note(0)).await;
        let outsider = bound(&network, OUTSIDER).await;
        let refused = a.server().follow(&outsider, endpoint(5)).await;
        assert!(matches!(refused, Err(Error::Refused { .. })), "{refused:?}");
        let writers = (1..=4).map(|writer| {
            let network = network.clone();
            tokio::spawn(async move {
                let log = Log::new(bound(&network, 2).await, stores());
                let notes = log.timeout(Some(Duration::from_secs(1))).writer();
                let mut appended = Vec::new();
                for note in (writer * 1000)..(writer * 1000 + 40) {
                    let committed = notes.commit(Batch::new().put(&Note(note))).await;
                    appended.push((note, committed.map(|offsets| offsets.start)));
                }
                appended
            })
        });
        let writers: Vec<_> = writers.collect();
        // The log moves once the writers append.
        let mut end = a.server().store.end();
        tokio::time::timeout(WAIT, end.wait_for(|end| *end > Offset::from(1)))
            .await
            .expect("the writers append")
            .expect("the store's end");
        let moved = commit(&operator, &Leader(6)).await;
        b.takes(true).await;
        a.takes(false).await;
        let mut appended = Vec::new();
        for writer in writers {
            appended.extend(writer.await.expect("the writer"));
        }
        let after = commit(&operator, &Note(1)).await;
        assert!(moved < after);

        let records = b.records().await;
        for (note, committed) in appended {
            let encoded = Note(note).encode();
            match committed {
                Ok(offset) => {
                    let index = usize::try_from(u64::from(offset)).expect("an index");
                    assert_eq!(records[index].1.payload, encoded, "note {note} at {offset}");
                }
                Err(error) => {
                    assert!(matches!(error, Error::TimedOut { .. }), "{error:?}");
                    let held = records.iter().any(|(_, record)| record.payload == encoded);
                    assert!(!held, "note {note} failed and is stored");
                }
            }
        }
        for node in [&a, &c] {
            node.holds(after.next()).await;
            assert_eq!(node.records().await, records, "host {}", node.seed);
            assert_eq!(node.server().role(), Role::Replica);
        }
        watched.abort();
        let watched = watched.await.expect_err("the watch runs until aborted");
        assert!(watched.is_cancelled(), "{watched}");
        for node in [&mut a, &mut b, &mut c] {
            node.stop().await;
        }
    }

    // A replica named while it is down catches up before it leads: the former leader, restarted
    // meanwhile, takes no append; the replica leads once it holds every record to the one naming
    // it, and the log takes appends again after it, which the former leader follows.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_named_replica_that_is_behind_catches_up_before_leading() {
        let network = net::Loopback::stable();
        let dir = tempfile::tempdir().expect("a directory");
        let mut a = Node::new(&network, 5, &dir.path().join("a"), true);
        let mut b = Node::new(&network, 6, &dir.path().join("b"), false);
        a.start().await;
        let operator = writer(&network).await;
        for batch in 0..3 {
            let mut notes = Batch::new();
            for note in 0..200 {
                notes.put(&Note(batch * 200 + note));
            }
            operator.commit(&notes).await.expect("the batch");
        }
        let moved = commit(&operator, &Leader(6)).await;
        assert_eq!(moved, Offset::from(600));
        a.stop().await;
        a.start().await;
        unanswered(&operator).await;
        assert_eq!(a.server().role(), Role::Replica);

        b.start().await;
        b.takes(true).await;
        assert_eq!(commit(&operator, &Note(600)).await, Offset::from(601));
        a.holds(Offset::from(602)).await;
        assert_eq!(a.records().await, b.records().await);
        a.stop().await;
        b.stop().await;
    }

    // A replica that holds the record naming it and has not led, and the former leader, each
    // restarted at that step: the former leader takes no append, and the replica leads once it
    // runs as itself, the former leader answering it with no later record naming a leader.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_replica_holding_the_record_naming_it_leads_after_either_restarts() {
        let network = net::Loopback::stable();
        let dir = tempfile::tempdir().expect("a directory");
        let mut a = Node::new(&network, 5, &dir.path().join("a"), true);
        let mut b = Node::new(&network, 6, &dir.path().join("b"), false);
        a.start().await;
        // Opened as another host's, b's store follows the log and never leads it.
        b.start_as(9).await;
        let operator = writer(&network).await;
        commit(&operator, &Note(0)).await;
        let moved = commit(&operator, &Leader(6)).await;
        b.holds(moved.next()).await;
        assert_eq!(b.server().role(), Role::Replica);

        a.stop().await;
        a.start().await;
        unanswered(&operator).await;
        b.stop().await;
        b.start().await;
        b.takes(true).await;
        assert_eq!(commit(&operator, &Note(1)).await, moved.next());
        a.holds(moved.next().next()).await;
        a.stop().await;
        b.stop().await;
    }

    // The leader and its former leader, each restarted once the log has moved, keep their
    // roles: the leader leads again once the former answers it, and the former follows it.
    #[tokio::test(flavor = "multi_thread")]
    async fn either_side_restarted_after_the_move_keeps_its_role() {
        let network = net::Loopback::stable();
        let dir = tempfile::tempdir().expect("a directory");
        let mut a = Node::new(&network, 5, &dir.path().join("a"), true);
        let mut b = Node::new(&network, 6, &dir.path().join("b"), false);
        a.start().await;
        b.start().await;
        let operator = writer(&network).await;
        let moved = commit(&operator, &Leader(6)).await;
        b.takes(true).await;

        b.stop().await;
        b.start().await;
        assert_eq!(commit(&operator, &Note(0)).await, moved.next());
        a.stop().await;
        a.start().await;
        let end = commit(&operator, &Note(1)).await.next();
        a.holds(end).await;
        assert_eq!(a.server().role(), Role::Replica);
        b.takes(true).await;
        a.stop().await;
        b.stop().await;
    }

    // A former leader restarted from a snapshot taken before the record that moved the log
    // leads no stale log: another store host answers with that later record, and it follows
    // that host, holding the log's records as a replica.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_leader_restored_from_before_the_move_follows() {
        let network = net::Loopback::stable();
        let (dir, snapshot) = (
            tempfile::tempdir().expect("a directory"),
            tempfile::tempdir().expect("a directory"),
        );
        let mut a = Node::new(&network, 5, &dir.path().join("a"), true);
        let mut b = Node::new(&network, 6, &dir.path().join("b"), false);
        a.start().await;
        b.start().await;
        let operator = writer(&network).await;
        commit(&operator, &Note(0)).await;
        a.stop().await;
        copied(&a.dir, &snapshot.path().join("log")).await;
        a.start().await;
        commit(&operator, &Leader(6)).await;
        b.takes(true).await;
        let end = commit(&operator, &Note(1)).await.next();

        a.stop().await;
        a.dir = snapshot.path().join("log");
        a.start().await;
        a.holds(end).await;
        assert_eq!(a.server().role(), Role::Replica);
        assert_eq!(a.records().await, b.records().await);
        a.stop().await;
        b.stop().await;
    }

    // A replica that follows the log again from its first offset, past a record naming it that
    // a later record superseded, does not lead: the log moved to it and back, and it holds the
    // whole log as a replica while the leader takes appends.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_resyncing_replica_passing_a_record_naming_it_does_not_lead() {
        let network = net::Loopback::stable();
        let dir = tempfile::tempdir().expect("a directory");
        let mut a = Node::new(&network, 5, &dir.path().join("a"), true);
        let mut b = Node::new(&network, 6, &dir.path().join("b"), false);
        a.start().await;
        b.start().await;
        let operator = writer(&network).await;
        commit(&operator, &Note(0)).await;
        commit(&operator, &Leader(6)).await;
        b.takes(true).await;
        commit(&operator, &Note(1)).await;
        commit(&operator, &Leader(5)).await;
        a.takes(true).await;
        let end = commit(&operator, &Note(2)).await.next();

        b.stop().await;
        let mut b = Node::new(&network, 6, &dir.path().join("b again"), false);
        b.start().await;
        b.holds(end).await;
        tokio::time::sleep(BOUND).await;
        assert_eq!(b.server().role(), Role::Replica);
        a.takes(true).await;
        assert_eq!(commit(&operator, &Note(3)).await, end);
        b.holds(end.next()).await;
        assert_eq!(b.records().await, a.records().await);
        a.stop().await;
        b.stop().await;
    }

    // A leader's store restored from a snapshot onto another machine takes a new id: the replica
    // discards the records it copied and copies the restored log, and a process's fold folds it
    // again from the first offset; each holds the snapshot's records and those stored after.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_restored_log_is_followed_again_from_its_first_offset() {
        let network = net::Loopback::stable();
        let (dir, snapshot) = (
            tempfile::tempdir().expect("a directory"),
            tempfile::tempdir().expect("a directory"),
        );
        let mut a = Node::new(&network, 5, &dir.path().join("a"), true);
        let mut b = Node::new(&network, 6, &dir.path().join("b"), false);
        a.machine = Some("first");
        a.start().await;
        b.start().await;
        let client = Log::new(bound(&network, 3).await, stores());
        let writer = client.writer();
        commit(&writer, &Note(0)).await;
        a.stop().await;
        copied(&a.dir, &snapshot.path().join("log")).await;
        a.start().await;
        commit(&writer, &Note(1)).await;
        let fold = client
            .fold(Vec::<Record<Note>>::push)
            .await
            .expect("the fold");
        assert_eq!(notes(&fold), [0, 1]);
        b.holds(Offset::from(2)).await;

        a.stop().await;
        (a.dir, a.machine) = (snapshot.path().join("log"), Some("second"));
        a.start().await;
        commit(&writer, &Note(2)).await;
        reached(fold, &[0, 2]).await;
        b.copies(&a, Offset::from(2)).await;
        assert_eq!(b.records().await, a.records().await);
        a.stop().await;
        b.stop().await;
    }

    /// Returns the notes `fold` holds.
    fn notes(fold: &watch::Receiver<Vec<Record<Note>>>) -> Vec<u32> {
        fold.borrow().iter().map(|note| note.payload.0).collect()
    }

    /// Waits until `fold` holds `expected`.
    async fn reached(mut fold: watch::Receiver<Vec<Record<Note>>>, expected: &[u32]) {
        let reached = fold.wait_for(|folded| {
            folded
                .iter()
                .map(|note| note.payload.0)
                .eq(expected.iter().copied())
        });
        let reached = tokio::time::timeout(WAIT, reached)
            .await
            .map(|folded| folded.map(drop));
        let folded = notes(&fold);
        assert!(
            matches!(reached, Ok(Ok(()))),
            "the fold reaches {expected:?}: {folded:?}"
        );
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
        std::fs::create_dir_all(to).expect("a directory");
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
    fn walk(dir: &Path) -> Vec<PathBuf> {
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
}
