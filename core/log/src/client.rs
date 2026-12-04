//! [`Log`], a log server's client, and its [`Writer`].

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::future;
use identity::{EndpointId, Format, Host, Id, Report};
use irpc::channel::mpsc;
use net::Endpoint;
use net::{ANSWER, Backoff};
use tokio::sync::watch;
use tokio::time::Instant;
use tracing::{debug, error, info, warn};

use crate::ALPN;
use crate::error::{Error, Result};
use crate::offset::Offset;
use crate::protocol::{self, Commit, Committed, Item, Leader, Protocol, Subscribe};
use crate::record::{Payload, Record};
use crate::topic::Topic;

/// How many items a stream buffers between the log and its reader.
const BUFFER: usize = 64;

/// The longest a client waits for a store host's newest record naming a leader.
const ASK: Duration = Duration::from_secs(2);

/// The waits before each reconnect: from 100 ms, doubling up to 30 s, without end.
pub(crate) const BACKOFF: Backoff =
    Backoff::new(Duration::from_millis(100), Duration::from_secs(30));

/// The log's client, dialling the store hosts with this endpoint on [`ALPN`](crate::ALPN).
///
/// The client dials the store host it takes to lead the log, first the first it knows. A store
/// that takes no append names the leader it knows, and the client dials that one; on a store host
/// that does not answer, or that names none, the client asks every store host it knows for its
/// newest record naming a leader and dials the leader the newest names. It reconnects on its
/// own, on an exponential backoff: a writer sends its unanswered batch again, and a fold resumes
/// after the last record it folded. Each wait for the log is bounded by [`Log::timeout`],
/// [`ANSWER`] by default. The log having answered nothing for [`ANSWER`] is logged once at
/// `warn`, and its answering again once at `info`.
///
/// A client whose store hosts have all left `store` while it was away finds no log, until it is
/// given one that has not.
///
/// # Examples
///
/// A builder appends a record, and a host keeps the topic folded:
///
/// ```no_run
/// use identity::{Format, Id};
/// use net::Endpoint;
/// use log::{Batch, Log, Payload, Record};
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Debug, Serialize, Deserialize)]
/// struct Note(String);
///
/// impl Format for Note {
///     const NAME: &'static str = "a note";
/// }
///
/// impl Payload for Note {
///     const TOPIC: log::Topic = log::Topic::from_static("note");
/// }
///
/// # async fn run(endpoint: Endpoint, stores: Vec<Id<identity::Host>>) -> log::Result<()> {
/// let log = Log::new(endpoint, stores);
/// let offsets = log.writer().commit(Batch::new().put(&Note("hello".into()))).await?;
/// let mut notes = log.fold(Vec::<Record<Note>>::push).await?;
/// assert!(notes.borrow().iter().any(|note| note.offset == offsets.start));
/// notes.changed().await.ok();
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Log {
    stores: Arc<Stores>,
    from: Offset,
    timeout: Option<Duration>,
    outage: Arc<Outage>,
}

impl Log {
    /// Returns the client of the log of `stores`, the store hosts it knows, the first leading
    /// until a store names another, dialled with `endpoint`.
    #[must_use]
    pub fn new(endpoint: Endpoint, stores: impl IntoIterator<Item = Id<Host>>) -> Log {
        let stores = stores.into_iter().map(EndpointId::from).collect();
        Log::with(Stores::new(Some(endpoint), None, stores))
    }

    /// Returns the client of the log dialled with `endpoint`, reaching the store of `host`
    /// through `client` and every other store host by dialling.
    pub(crate) fn local(
        endpoint: Endpoint,
        host: EndpointId,
        client: irpc::Client<Protocol>,
    ) -> Log {
        Log::with(Stores::new(
            Some(endpoint),
            Some((host, client)),
            vec![host],
        ))
    }

    /// Returns the client of the log of `stores`, read from its first record, bounded by
    /// [`ANSWER`].
    fn with(stores: Stores) -> Log {
        Log {
            stores: Arc::new(stores),
            from: Offset::default(),
            timeout: Some(ANSWER),
            outage: Arc::new(Outage::new()),
        }
    }

    /// Returns the log as read after the record at `offset`: its folds start at the next record.
    #[must_use]
    pub fn after(&self, offset: Offset) -> Log {
        Log {
            from: offset.next(),
            ..self.clone()
        }
    }

    /// Returns the log with each wait for its answer bounded by `timeout`, or unbounded if `None`,
    /// as [`std::net::TcpStream::set_read_timeout`] takes it.
    ///
    /// A commit, and a fold until it holds the topic's history, ends with [`Error::TimedOut`]
    /// once the log has answered nothing for `timeout`.
    #[must_use]
    pub fn timeout(&self, timeout: Option<Duration>) -> Log {
        Log {
            timeout,
            ..self.clone()
        }
    }

    /// Returns whether the log is away, as this client finds it: `true` once it has answered
    /// none of the client's commits and subscriptions for [`ANSWER`], and `false` once it answers
    /// again. While it is away, folds hold what they read and commits fail.
    #[must_use]
    pub fn away(&self) -> watch::Receiver<bool> {
        self.outage.away.subscribe()
    }

    /// Returns a writer of batches to the log.
    #[must_use]
    pub fn writer(&self) -> Writer {
        Writer {
            stores: Arc::clone(&self.stores),
            timeout: self.timeout,
            outage: Arc::clone(&self.outage),
        }
    }

    /// Folds `T`'s topic into an `S` with `f`, as [`Log::fold_on`] folds it.
    ///
    /// # Errors
    ///
    /// The errors of [`Log::fold_on`].
    pub async fn fold<T, S, F>(&self, f: F) -> Result<watch::Receiver<S>>
    where
        T: Payload,
        S: Default + Send + Sync + 'static,
        F: FnMut(&mut S, Record<T>) + Send + 'static,
    {
        self.fold_on(T::TOPIC, f).await
    }

    /// Returns the bound on each wait for the log's answer ([`Log::timeout`]).
    pub(crate) fn bound(&self) -> Option<Duration> {
        self.timeout
    }

    /// Folds `topic`, whose payloads are `T`, into an `S` with `f`, from the topic's first record
    /// or the first after [`Log::after`], and keeps the value current with each live record.
    ///
    /// The receiver holds only complete values: it exists once the history stored when the fold
    /// subscribed is folded, and dropping the future before then stops the fold. If the log is
    /// found empty again, the topic is folded again from `S::default()` and replaces the value
    /// once complete. A task extends the value, subscribing again as needed, until every receiver
    /// is dropped. A record this build cannot read as `T` is skipped and logged: at `warn` for
    /// another version, at `error` if it fails to decode.
    ///
    /// # Errors
    ///
    /// - [`Error::Refused`] if the log refuses the subscription.
    /// - [`Error::Net`] if the log's endpoint refuses this one.
    /// - [`Error::TimedOut`] if it sends none of the history within the client's timeout.
    pub async fn fold_on<T, S, F>(&self, topic: Topic, mut f: F) -> Result<watch::Receiver<S>>
    where
        T: Format + Send + 'static,
        S: Default + Send + Sync + 'static,
        F: FnMut(&mut S, Record<T>) + Send + 'static,
    {
        let mut subscription = Subscription::new(self, topic);
        let folded = subscription.history(&mut f).await?;
        subscription.live = true;
        let (sender, receiver) = watch::channel(folded);
        tokio::spawn(async move {
            tokio::select! {
                () = sender.closed() => {}
                Err(error) = live(&mut subscription, &sender, f) => {
                    warn!(topic = %subscription.topic, error = %Report::new(&error), "fold ended");
                }
            }
        });
        Ok(receiver)
    }
}

/// The store hosts a client knows, the one it takes to lead the log, and a client of each it
/// has dialled: its own host's store in process where it has one.
#[derive(Debug)]
struct Stores {
    endpoint: Option<Endpoint>,
    local: Option<(EndpointId, irpc::Client<Protocol>)>,
    known: Mutex<Known>,
}

/// What a client knows of the store hosts.
#[derive(Debug)]
struct Known {
    stores: Vec<EndpointId>,
    leader: Option<EndpointId>,
    clients: HashMap<EndpointId, irpc::Client<Protocol>>,
}

impl Stores {
    /// Returns the error a request to `server` that failed with `error` ends with:
    /// [`net::Error::Refused`] if the server's endpoint refused this one finally
    /// ([`Endpoint::refused`]), and `None` for a failure the client outlasts, as a refusal by a
    /// new process of a server presented to earlier.
    async fn refusal(&self, server: EndpointId, error: &irpc::Error) -> Option<Error> {
        if !net::is_refused(error) {
            return None;
        }
        if let Some(endpoint) = &self.endpoint
            && !endpoint.refused(server).await
        {
            return None;
        }
        Some(Error::Net(net::Error::Refused {
            peer: server,
            alpn: ALPN,
        }))
    }

    /// Returns the store hosts `stores`, the first taken to lead, dialled with `endpoint`, and
    /// `local`'s reached through its client.
    fn new(
        endpoint: Option<Endpoint>,
        local: Option<(EndpointId, irpc::Client<Protocol>)>,
        stores: Vec<EndpointId>,
    ) -> Stores {
        Stores {
            endpoint,
            local,
            known: Mutex::new(Known {
                leader: stores.first().copied(),
                stores,
                clients: HashMap::new(),
            }),
        }
    }

    /// Returns what the client knows, locked.
    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns the client of `store`, or `None` for another store than the local one without an
    /// endpoint to dial it.
    fn client(&self, known: &mut Known, store: EndpointId) -> Option<irpc::Client<Protocol>> {
        if let Some((host, local)) = &self.local
            && *host == store
        {
            return Some(local.clone());
        }
        let endpoint = self.endpoint.as_ref()?;
        let client = known.clients.entry(store);
        Some(
            client
                .or_insert_with(|| endpoint.client(store, ALPN))
                .clone(),
        )
    }

    /// Returns the store host the client takes to lead, and its client, if it knows one.
    fn leader(&self) -> Option<(EndpointId, irpc::Client<Protocol>)> {
        let mut known = self.known();
        let leader = known.leader?;
        Some((leader, self.client(&mut known, leader)?))
    }

    /// Takes `leader`, which a store named, to lead, and knows it as a store host.
    fn named(&self, leader: EndpointId) {
        let mut known = self.known();
        if !known.stores.contains(&leader) {
            known.stores.push(leader);
        }
        known.leader = Some(leader);
    }

    /// Asks every store host the client knows for its newest record naming a leader, each within
    /// [`ASK`], and takes the leader the newest names.
    async fn find(&self) {
        let asked: Vec<_> = {
            let mut known = self.known();
            let stores = known.stores.clone();
            (stores.into_iter())
                .filter_map(|store| self.client(&mut known, store))
                .collect()
        };
        let answers = future::join_all(asked.into_iter().map(|client| async move {
            let answer = tokio::time::timeout(ASK, client.rpc(Leader)).await;
            answer.ok().and_then(Result::ok).flatten()
        }))
        .await;
        let newest = answers.into_iter().flatten().max_by_key(|named| named.at);
        if let Some(named) = newest {
            debug!(leader = %named.leader, at = %named.at, "found log's leader");
            self.named(named.leader);
        }
    }
}

/// The log's outage as one client sees it: since when the log has answered nothing, and whether
/// that has reached [`ANSWER`].
#[derive(Debug)]
struct Outage {
    since: Mutex<Option<Instant>>,
    away: watch::Sender<bool>,
}

impl Outage {
    /// Returns the outage of a log, answering until a writer or fold finds otherwise.
    fn new() -> Self {
        Outage {
            since: Mutex::default(),
            away: watch::Sender::new(false),
        }
    }

    /// Notes that the log failed to answer, which makes it away once it has answered nothing for
    /// [`ANSWER`].
    ///
    /// Returns the time left until then, which bounds the caller's next wait, so the outage is
    /// noted when it reaches [`ANSWER`].
    fn lost(&self) -> Option<Duration> {
        let mut since = self.since();
        let since = *since.get_or_insert_with(Instant::now);
        let remaining = ANSWER.saturating_sub(since.elapsed());
        if remaining.is_zero() {
            self.set(true);
            return None;
        }
        Some(remaining)
    }

    /// Notes that the log answered, which ends its outage.
    fn answered(&self) {
        let mut since = self.since();
        *since = None;
        self.set(false);
    }

    /// Returns since when the log has answered nothing, locked while the caller sets whether it
    /// is away.
    fn since(&self) -> MutexGuard<'_, Option<Instant>> {
        self.since.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets whether the log is `away`, logging each change.
    fn set(&self, away: bool) {
        if !self
            .away
            .send_if_modified(|held| std::mem::replace(held, away) != away)
        {
            return;
        }
        if away {
            warn!(
                "the log has not answered for {ANSWER:?}; folds hold what they read, and appends \
                 fail until it answers"
            );
        } else {
            info!("log answers again");
        }
    }
}

/// An atomic batch of records for [`Writer::commit`], as RocksDB's `WriteBatch`: records of any
/// topics, in order, each optionally conditional on its topic's newest record, which the log's
/// host commits whole or not at all.
///
/// # Examples
///
/// ```
/// use identity::Format;
/// use log::{Batch, Payload};
/// # #[derive(serde::Serialize, serde::Deserialize)]
/// # struct Note(String);
/// # impl Format for Note { const NAME: &'static str = "a note"; }
/// # impl Payload for Note { const TOPIC: log::Topic = log::Topic::from_static("note"); }
///
/// let mut batch = Batch::new();
/// batch.put(&Note("one".into())).put_after(&Note("two".into()), None);
/// assert_eq!(batch.len(), 2);
/// ```
#[derive(Debug, Clone, Default)]
pub struct Batch {
    puts: Vec<Put>,
}

/// One record of a [`Batch`]: its topic, its payload encoded, and, for a conditional record, the
/// offset its topic's records must end before.
#[derive(Debug, Clone)]
struct Put {
    topic: Topic,
    bytes: Vec<u8>,
    end: Option<Offset>,
}

impl Batch {
    /// Returns an empty batch.
    #[must_use]
    pub fn new() -> Batch {
        Batch::default()
    }

    /// Adds `payload` to the batch, on its topic, as [`Batch::put_on`] adds it.
    pub fn put<T: Payload>(&mut self, payload: &T) -> &mut Batch {
        self.put_on(T::TOPIC, payload)
    }

    /// Adds `payload` to the batch, on its topic, as [`Batch::put_after_on`] adds it.
    pub fn put_after<T: Payload>(&mut self, payload: &T, newest: Option<Offset>) -> &mut Batch {
        self.put_after_on(T::TOPIC, payload, newest)
    }

    /// Adds `payload` to the batch, on `topic`, as RocksDB's `WriteBatch::put_cf` adds to a
    /// column family.
    pub fn put_on(&mut self, topic: Topic, payload: &impl Format) -> &mut Batch {
        self.add(topic, payload, None)
    }

    /// Adds `payload` to the batch, on `topic`, conditional on the topic's newest record being
    /// `newest`, or the topic being empty for `None`, as Kubernetes stores an update only at the
    /// `resourceVersion` it names. The condition is held to the log as it stood before the batch.
    pub fn put_after_on(
        &mut self,
        topic: Topic,
        payload: &impl Format,
        newest: Option<Offset>,
    ) -> &mut Batch {
        let end = newest.map_or_else(Offset::default, Offset::next);
        self.add(topic, payload, Some(end))
    }

    /// Returns how many records the batch holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.puts.len()
    }

    /// Returns whether the batch holds no record.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.puts.is_empty()
    }

    /// Adds `payload` on `topic` with `end`, its condition if any.
    fn add(&mut self, topic: Topic, payload: &impl Format, end: Option<Offset>) -> &mut Batch {
        self.puts.push(Put {
            topic,
            bytes: payload.encode(),
            end,
        });
        self
    }
}

/// A writer of batches to the log, created by [`Log::writer`].
#[derive(Debug, Clone)]
pub struct Writer {
    stores: Arc<Stores>,
    timeout: Option<Duration>,
    outage: Arc<Outage>,
}

impl Writer {
    /// Commits `batch`, every record or none, and returns its records' offsets, consecutive and in
    /// the batch's order, as RocksDB's `DB::write` takes a `WriteBatch`.
    ///
    /// A batch whose answer is lost is sent again after the backoff, so it is stored at least
    /// once; a batch with a conditional record delivered again is answered with its offsets. A
    /// store that takes no append stores nothing, and the batch is sent to the leader it names
    /// after the backoff.
    ///
    /// # Errors
    ///
    /// - [`Error::Refused`] if the log refuses the batch: it is empty, or its author does not
    ///   append to a record's topic.
    /// - [`Error::Net`] if the log's endpoint refuses this one ([`net::Error::Refused`]).
    /// - [`Error::Conflict`] if a conditional record's topic's newest record is another.
    /// - [`Error::TimedOut`] if the log answers nothing within the client's timeout, naming the
    ///   batch's first topic; the batch may be stored all the same.
    pub async fn commit(&self, batch: &Batch) -> Result<Range<Offset>> {
        let Some(first) = batch.puts.first() else {
            return Err(Error::Refused {
                reason: String::from("an empty batch"),
            });
        };
        let topic = first.topic.clone();
        let mut backoff = BACKOFF;
        let committed = async {
            loop {
                let (sent, named) = match self.send(batch).await? {
                    Some((_, Committed::Stored(offsets))) => return Ok(offsets),
                    Some((_, Committed::Conflict { index, newest })) => {
                        return Err(Error::Conflict {
                            expected: batch.puts.get(index).and_then(|put| put.end?.previous()),
                            found: newest,
                        });
                    }
                    Some((_, Committed::Refused(reason))) => {
                        return Err(Error::Refused { reason });
                    }
                    Some((sent, Committed::NotLeader(named))) => (sent, named),
                    None => {
                        self.stores.find().await;
                        wait(&mut backoff, self.outage.lost()).await;
                        continue;
                    }
                };
                match named.filter(|named| *named != sent) {
                    Some(leader) => self.stores.named(leader),
                    None => self.stores.find().await,
                }
                tokio::time::sleep(backoff.next()).await;
            }
        };
        within(Instant::now(), self.timeout, committed)
            .await
            .map_err(|bound| Error::TimedOut { topic, bound })?
    }

    /// Sends `batch` once to the store host the client takes to lead, and returns that host and
    /// its answer, or `None` if no store host is reached or the request is left unanswered.
    ///
    /// # Errors
    ///
    /// [`Error::Net`] if the store host's endpoint refuses this one.
    async fn send(&self, batch: &Batch) -> Result<Option<(EndpointId, Committed)>> {
        let Some((leader, client)) = self.stores.leader() else {
            return Ok(None);
        };
        let puts = batch.puts.iter().map(Put::sent).collect();
        match client.rpc(Commit { puts }).await {
            Ok(committed) => {
                self.outage.answered();
                Ok(Some((leader, committed)))
            }
            Err(error) => {
                if let Some(refused) = self.stores.refusal(leader, &error).await {
                    return Err(refused);
                }
                debug!(%leader, error = %Report::new(&error), "failed to commit batch");
                Ok(None)
            }
        }
    }
}

impl Put {
    /// Returns the record as the wire carries it.
    fn sent(&self) -> protocol::Put {
        protocol::Put {
            topic: self.topic.clone(),
            bytes: self.bytes.clone(),
            end: self.end,
        }
    }
}

/// What following a topic yields.
#[derive(Debug)]
enum Event {
    /// A stored record.
    Record(Record<Vec<u8>>),
    /// Every record stored when the latest subscription opened has been yielded.
    Live,
    /// The log was found empty again: the records that follow are the new log's, from its first
    /// offset.
    Reset,
}

/// A subscription to one topic across reconnects.
#[derive(Debug)]
pub(crate) struct Subscription {
    stores: Arc<Stores>,
    /// The store host the subscription's stream is from.
    server: Option<EndpointId>,
    timeout: Option<Duration>,
    outage: Arc<Outage>,
    topic: Topic,
    from: Offset,
    log: Option<u128>,
    items: Option<mpsc::Receiver<Item>>,
    backoff: Backoff,
    live: bool,
}

impl Subscription {
    /// Returns the subscription to `topic` of `log` from the record its folds start at.
    ///
    /// It subscribes on its first receive.
    pub(crate) fn new(log: &Log, topic: Topic) -> Self {
        Subscription {
            stores: Arc::clone(&log.stores),
            server: None,
            timeout: log.timeout,
            outage: Arc::clone(&log.outage),
            topic,
            from: log.from,
            log: None,
            items: None,
            backoff: BACKOFF,
            live: false,
        }
    }

    /// Receives the next event, subscribing again after the last record when the stream ends.
    /// Until the fold is live, the event arrives within the client's timeout.
    ///
    /// # Errors
    ///
    /// - [`Error::Refused`] if the log refuses the subscription.
    /// - [`Error::Net`] if the log's endpoint refuses this one.
    /// - [`Error::TimedOut`] if a fold's history waits longer than the client's timeout for its
    ///   next event.
    async fn recv(&mut self) -> Result<Event> {
        let bound = if self.live { None } else { self.timeout };
        let topic = self.topic.clone();
        within(Instant::now(), bound, self.next())
            .await
            .map_err(|bound| Error::TimedOut { topic, bound })?
    }

    /// Notes that the log is away, asks the store hosts for the leader, then waits the backoff's
    /// next delay, or until the outage is due to be logged when that is sooner.
    async fn lost(&mut self) {
        self.stores.find().await;
        wait(&mut self.backoff, self.outage.lost()).await;
    }

    /// Notes that the log answered with a record or with the end of the topic's history. A
    /// subscription the log opens and then ends, as one whose store fails to read, is no answer:
    /// its waits keep doubling.
    fn answered(&mut self) {
        self.outage.answered();
        self.backoff = BACKOFF;
    }

    /// Receives the next event, subscribing again after the last record when the stream ends.
    async fn next(&mut self) -> Result<Event> {
        loop {
            let items = if let Some(items) = &mut self.items {
                items
            } else {
                let request = Subscribe {
                    topic: self.topic.clone(),
                    from: self.from,
                    log: self.log,
                };
                let Some((leader, client)) = self.stores.leader() else {
                    self.lost().await;
                    continue;
                };
                match client.server_streaming(request, BUFFER).await {
                    Ok(items) => {
                        self.server = Some(leader);
                        self.items.insert(items)
                    }
                    Err(error) => {
                        if let Some(refused) = self.stores.refusal(leader, &error).await {
                            return Err(refused);
                        }
                        debug!(%leader, "failed to subscribe");
                        debug!(topic = %self.topic, error = %Report::new(&error), "subscribing");
                        self.lost().await;
                        continue;
                    }
                }
            };
            match items.recv().await {
                Ok(Some(Item::Opened(id))) => self.log = Some(id),
                Ok(Some(Item::Reset(id))) => {
                    self.log = Some(id);
                    self.from = Offset::default();
                    return Ok(Event::Reset);
                }
                Ok(Some(Item::Record(record))) => {
                    self.from = record.offset.next();
                    self.answered();
                    return Ok(Event::Record(record));
                }
                Ok(Some(Item::Live)) => {
                    self.answered();
                    return Ok(Event::Live);
                }
                Ok(Some(Item::Refused(reason))) => return Err(Error::Refused { reason }),
                Err(error) => {
                    let refused = match self.server {
                        Some(server) => self.stores.refusal(server, &error.into()).await,
                        None => None,
                    };
                    if let Some(refused) = refused {
                        return Err(refused);
                    }
                    debug!(topic = %self.topic, "subscription stream failed");
                    self.items = None;
                    self.lost().await;
                }
                Ok(None) => {
                    debug!(topic = %self.topic, "subscription stream ended");
                    self.items = None;
                    self.lost().await;
                }
            }
        }
    }

    /// Returns the subscription's records as `T`, each as it arrives, without end; after a reset,
    /// the new log's from its first offset. A record this build cannot read as `T` is skipped and
    /// logged.
    pub(crate) fn records<T: Format + Send + 'static>(
        self,
    ) -> impl futures_util::Stream<Item = Result<(Offset, T)>> + Send + Unpin + 'static {
        Box::pin(futures_util::stream::unfold(
            Some(self),
            |subscription| async move {
                let mut subscription = subscription?;
                loop {
                    match subscription.recv().await {
                        Ok(Event::Record(record)) => {
                            if let Some(record) = decode::<T>(&subscription.topic, record) {
                                let item = (record.offset, record.payload);
                                return Some((Ok(item), Some(subscription)));
                            }
                        }
                        Ok(Event::Live | Event::Reset) => {}
                        Err(error) => return Some((Err(error), None)),
                    }
                }
            },
        ))
    }

    /// Folds the records up to the next catch-up marker into a fresh `S` with `f`.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] if the log refuses the subscription, and [`Error::TimedOut`] if the
    /// history waits longer than the client's timeout for its next event.
    async fn history<T, S>(&mut self, f: &mut impl FnMut(&mut S, Record<T>)) -> Result<S>
    where
        T: Format,
        S: Default,
    {
        let mut folded = S::default();
        loop {
            match self.recv().await? {
                Event::Record(record) => {
                    if let Some(record) = decode::<T>(&self.topic, record) {
                        f(&mut folded, record);
                    }
                }
                Event::Live => return Ok(folded),
                Event::Reset => folded = S::default(),
            }
        }
    }
}

/// Extends `sender`'s value with each live record folded by `f`, and replaces it with the new
/// log's history once the log is found empty again, until an error, which it returns.
async fn live<T, S>(
    subscription: &mut Subscription,
    sender: &watch::Sender<S>,
    mut f: impl FnMut(&mut S, Record<T>),
) -> Result<Infallible>
where
    T: Format,
    S: Default,
{
    loop {
        match subscription.recv().await? {
            Event::Record(record) => {
                if let Some(record) = decode::<T>(&subscription.topic, record) {
                    sender.send_modify(|folded| f(folded, record));
                }
            }
            Event::Live => {}
            Event::Reset => {
                sender.send_replace(subscription.history(&mut f).await?);
            }
        }
    }
}

/// Decodes `record`'s payload, of `topic`, as `T`, or logs the record and returns `None`: at
/// `warn` for another version of `T`'s format, at `error` if it fails to decode.
fn decode<T: Format>(topic: &Topic, record: Record<Vec<u8>>) -> Option<Record<T>> {
    let offset = record.offset;
    match record.decode::<T>() {
        Ok(record) => Some(record),
        Err(error @ identity::Error::Version { .. }) => {
            warn!(%topic, %offset, error = %Report::new(&error), "skipped record of another version");
            None
        }
        Err(error) => {
            error!(%topic, %offset, error = %Report::new(&error), "skipped undecodable record");
            None
        }
    }
}

/// Awaits `future` until `bound` has passed since `start`, without end if there is no bound.
///
/// Returns its output, or the bound if that passes first.
async fn within<F: Future>(
    start: Instant,
    bound: Option<Duration>,
    future: F,
) -> Result<F::Output, Duration> {
    let Some(bound) = bound else {
        return Ok(future.await);
    };
    tokio::time::timeout_at(start + bound, future)
        .await
        .map_err(|_| bound)
}

/// Waits the next delay of `backoff`, or `due` when it is sooner.
async fn wait(backoff: &mut Backoff, due: Option<Duration>) {
    let delay = backoff.next();
    tokio::time::sleep(due.map_or(delay, |due| delay.min(due))).await;
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use irpc::WithChannels;
    use tokio::sync::mpsc::{Receiver, channel};

    use super::*;
    use crate::protocol::Message;

    /// A payload of the tests' topic.
    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    struct Note(u32);

    impl Format for Note {
        const NAME: &'static str = "a note";
    }

    impl Payload for Note {
        const TOPIC: Topic = Topic::from_static("note");
    }

    /// Returns the client of a log of one store, reached in process, and the queue of its
    /// requests, which the test answers or leaves.
    fn log() -> (Log, Receiver<Message>) {
        let (requests, queued) = channel(64);
        let host = identity::SecretKey::from_bytes(&[2; 32]).public();
        let store = (host, irpc::Client::local(requests));
        (
            Log::with(Stores::new(None, Some(store), vec![host])),
            queued,
        )
    }

    /// Returns each change of whether `log` is away from now on, recorded as it happens.
    fn changes(log: &Log) -> Arc<Mutex<Vec<bool>>> {
        let changes = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&changes);
        let mut away = log.away();
        tokio::spawn(async move {
            while away.changed().await.is_ok() {
                let away = *away.borrow_and_update();
                recorded.lock().expect("the changes").push(away);
            }
        });
        changes
    }

    /// Returns the changes `changes` recorded so far.
    fn seen(changes: &Mutex<Vec<bool>>) -> Vec<bool> {
        changes.lock().expect("the changes").clone()
    }

    // A commit to a log that takes the request and answers nothing, as one whose store has
    // stopped writing, and to a log that is unreachable, ends at the bound with `TimedOut`
    // naming the batch's first topic, and the writer commits again afterwards.
    #[tokio::test(start_paused = true)]
    async fn commit_to_a_log_that_does_not_answer_times_out() {
        for reachable in [true, false] {
            let (log, queued) = log();
            let _held = reachable.then_some(queued);
            let writer = log.writer();
            let started = Instant::now();
            let committed = writer
                .commit(Batch::new().put(&Note(1)).put(&Note(2)))
                .await;
            assert_eq!(started.elapsed(), ANSWER, "reachable: {reachable}");
            assert!(
                matches!(&committed, Err(Error::TimedOut { topic, bound }) if *topic == Note::TOPIC && *bound == ANSWER),
                "{committed:?}"
            );
            let again = writer.commit(Batch::new().put(&Note(3))).await;
            assert!(matches!(again, Err(Error::TimedOut { .. })), "{again:?}");
        }
    }

    // A fold of a log that takes the subscription and sends nothing, and of a log that is
    // unreachable, ends at the bound with `TimedOut` and returns no receiver.
    #[tokio::test(start_paused = true)]
    async fn fold_of_a_log_that_does_not_answer_times_out() {
        for reachable in [true, false] {
            let (log, queued) = log();
            let _held = reachable.then_some(queued);
            let started = Instant::now();
            let folded = log.fold(Vec::<Record<Note>>::push).await;
            assert_eq!(started.elapsed(), ANSWER, "reachable: {reachable}");
            assert!(
                matches!(&folded, Err(Error::TimedOut { topic, bound }) if *topic == Note::TOPIC && *bound == ANSWER),
                "{folded:?}"
            );
        }
    }

    // A log that opens each subscription and ends it with no record, as one whose store fails
    // to read the topic, is subscribed to on the doubling backoff, and a live fold finds it away
    // once.
    #[tokio::test(start_paused = true)]
    async fn subscription_the_log_opens_and_ends_backs_off() {
        let (log, mut queued) = log();
        let changes = changes(&log);
        let subscriptions = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&subscriptions);
        tokio::spawn(async move {
            while let Some(Message::Subscribe(subscribe)) = queued.recv().await {
                let WithChannels { tx, .. } = subscribe;
                let first = counted.fetch_add(1, Ordering::SeqCst) == 0;
                tx.send(Item::Opened(1)).await.ok();
                if first {
                    tx.send(Item::Live).await.ok();
                }
            }
        });
        let folded = log.fold(Vec::<Record<Note>>::push).await.expect("a fold");
        tokio::time::sleep(Duration::from_mins(10)).await;
        let subscriptions = subscriptions.load(Ordering::SeqCst);
        assert!(
            subscriptions < 40,
            "{subscriptions} subscriptions in 10 min"
        );
        assert_eq!(seen(&changes), [true]);
        assert!(folded.borrow().is_empty());
    }

    /// Answers each subscription in `queued` with `items` and holds it open while `answering`
    /// holds, and drops each request while it does not, as a log that is away.
    fn answer(mut queued: Receiver<Message>, answering: Arc<AtomicBool>, items: Vec<Item>) {
        tokio::spawn(async move {
            while let Some(message) = queued.recv().await {
                let Message::Subscribe(subscribe) = message else {
                    continue;
                };
                if !answering.load(Ordering::SeqCst) {
                    continue;
                }
                let WithChannels { tx, .. } = subscribe;
                let answering = Arc::clone(&answering);
                let items = items.clone();
                tokio::spawn(async move {
                    for item in items {
                        tx.send(item).await.ok();
                    }
                    while answering.load(Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                });
            }
        });
    }

    // The live folds and the writer of one client whose log goes away keep the folds' values,
    // subscribe and append again, and find the log away once for the outage, as the outage
    // reaches the bound, and answering again when it does.
    #[tokio::test(start_paused = true)]
    async fn client_says_once_per_outage_that_its_log_is_away_and_answers_again() {
        let (log, queued) = log();
        let changes = changes(&log);
        let answering = Arc::new(AtomicBool::new(true));
        answer(
            queued,
            Arc::clone(&answering),
            vec![Item::Opened(1), Item::Live],
        );
        let folds = [
            log.fold(Vec::<Record<Note>>::push).await.expect("a fold"),
            log.fold(Vec::<Record<Note>>::push).await.expect("a fold"),
        ];

        answering.store(false, Ordering::SeqCst);
        tokio::time::sleep(ANSWER + Duration::from_secs(3)).await;
        let away = [true];
        assert_eq!(seen(&changes), away);
        let committed = log.writer().commit(Batch::new().put(&Note(1))).await;
        assert!(
            matches!(committed, Err(Error::TimedOut { .. })),
            "{committed:?}"
        );
        tokio::time::sleep(ANSWER * 10).await;
        assert_eq!(seen(&changes), away);

        answering.store(true, Ordering::SeqCst);
        tokio::time::sleep(ANSWER * 2).await;
        assert_eq!(seen(&changes), [true, false]);
        for fold in folds {
            assert!(fold.borrow().is_empty());
        }
    }

    // A fold without a timeout outlasts a log that answers nothing past the bound, finds it away
    // once, and holds the topic's history once the log answers.
    #[tokio::test(start_paused = true)]
    async fn fold_without_a_timeout_outlasts_a_log_that_does_not_answer_and_says_so_once() {
        let (log, queued) = log();
        let changes = changes(&log);
        let answering = Arc::new(AtomicBool::new(false));
        let record = Record {
            offset: Offset::default(),
            time: jiff::Timestamp::UNIX_EPOCH,
            author: identity::SecretKey::from_bytes(&[3; 32]).public(),
            payload: Format::encode(&Note(1)),
        };
        answer(
            queued,
            Arc::clone(&answering),
            vec![Item::Opened(1), Item::Record(record), Item::Live],
        );

        let unbounded = log.timeout(None);
        let mut folding = std::pin::pin!(unbounded.fold(Vec::<Record<Note>>::push));
        let waited = tokio::time::timeout(ANSWER * 10, &mut folding).await;
        assert!(waited.is_err(), "the fold waits for the log past its bound");
        let away = [true];
        assert_eq!(seen(&changes), away);

        answering.store(true, Ordering::SeqCst);
        let folded = tokio::time::timeout(ANSWER * 2, folding)
            .await
            .expect("the fold resolves once the log answers")
            .expect("the fold");
        assert_eq!(folded.borrow().len(), 1);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(seen(&changes), [true, false]);
    }
}
