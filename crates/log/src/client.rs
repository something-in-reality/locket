//! [`Log`], a log server's client, and its [`Writer`].

use std::borrow::Cow;
use std::convert::Infallible;
use std::future::Future;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBackoff, ExponentialBuilder};
use identity::{EndpointId, Format, Id, Report};
use iroh::Endpoint;
use irpc::channel::mpsc;
use tokio::sync::watch;
use tokio::time::Instant;
use tracing::{debug, error, info, warn};

use crate::dial::{Dialled, dial};
use crate::error::{Error, Result};
use crate::offset::Offset;
use crate::protocol::{
    self, Answer, Append, Commit, Committed, Item, Payload as Appended, Protocol, Subscribe,
};
use crate::record::{Payload, Record};

/// How many items a stream buffers between the log and its reader.
const BUFFER: usize = 64;

/// The default bound on a wait for the log's answer ([`Log::timeout`]).
///
/// It is the 30 s after which iroh gives up a relay path that carries no traffic, so past it the
/// transport itself counts the log's host lost. `locket` and a host's tasks bound their own waits
/// on the log by it.
pub const ANSWER: Duration = Duration::from_secs(30);

/// The waits before each reconnect: from 100 ms, doubling up to 30 s, without end.
pub(crate) const BACKOFF: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(100))
    .with_max_delay(Duration::from_secs(30))
    .without_max_times();

/// A log server's client, dialled with this endpoint on the log's ALPNs.
///
/// The client reconnects on its own, on an exponential backoff: a writer sends its unanswered
/// batch again, and a fold resumes after the last record it folded. Each wait
/// for the log is bounded by [`Log::timeout`], [`ANSWER`] by default. Each change of the client's
/// [`Reachability`] is logged, at `warn` naming the log's host or at `info`.
///
/// # Examples
///
/// A builder appends a record, and a host keeps the topic folded:
///
/// ```no_run
/// use identity::{Format, Id};
/// use iroh::Endpoint;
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
///     const TOPIC: &'static str = "note";
/// }
///
/// # async fn run(endpoint: Endpoint, id: Id<identity::Log>) -> log::Result<()> {
/// let log = Log::new(endpoint, id);
/// let offsets = log.writer().commit(Batch::new().put(&Note("hello".into()))).await?;
/// let mut notes = log.fold(Vec::<Record<Note>>::push).await?;
/// assert!(notes.borrow().iter().any(|note| note.offset == offsets.start));
/// notes.changed().await.ok();
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Log {
    client: irpc::Client<Protocol>,
    dialled: Option<Dialled>,
    reads: irpc::Client<Protocol>,
    from: Offset,
    timeout: Option<Duration>,
    outage: Arc<Outage>,
}

/// Whether a client's log answers its writers and folds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reachability {
    /// The log answers, or has failed to answer for less than [`ANSWER`].
    Answering,
    /// The log has answered nothing for [`ANSWER`].
    Away,
}

impl Log {
    /// Returns the client of log `log`, dialled with `endpoint`.
    #[must_use]
    pub fn new(endpoint: Endpoint, log: Id<identity::Log>) -> Log {
        let dialled = dial(&endpoint, log);
        Log {
            dialled: Some(dialled.clone()),
            ..Log::from_client(dialled.client(), EndpointId::from(log))
        }
    }

    /// Returns the client of the log at endpoint `log` through `client`, of this release, read
    /// from its first record, bounded by [`ANSWER`].
    pub(crate) fn from_client(client: irpc::Client<Protocol>, log: EndpointId) -> Log {
        Log {
            reads: client.clone(),
            client,
            dialled: None,
            from: Offset::default(),
            timeout: Some(ANSWER),
            outage: Arc::new(Outage::new(log)),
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

    /// Returns the log that commits as this one does and folds through `replica`, a client of a
    /// store that follows this log.
    #[must_use]
    pub fn reading_from(&self, replica: &Log) -> Log {
        Log {
            reads: replica.reads.clone(),
            ..self.clone()
        }
    }

    /// Returns the client's [`Reachability`].
    #[must_use]
    pub fn reachability(&self) -> watch::Receiver<Reachability> {
        self.outage.reachability.subscribe()
    }

    /// Returns a writer of batches to the log.
    #[must_use]
    pub fn writer(&self) -> Writer {
        Writer {
            client: self.client.clone(),
            dialled: self.dialled.clone(),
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
    /// [`Error::Refused`] if the log refuses the subscription, and [`Error::TimedOut`] if it sends
    /// none of the history within the client's timeout.
    pub async fn fold_on<T, S, F>(
        &self,
        topic: impl Into<Cow<'static, str>>,
        mut f: F,
    ) -> Result<watch::Receiver<S>>
    where
        T: Format + Send + 'static,
        S: Default + Send + Sync + 'static,
        F: FnMut(&mut S, Record<T>) + Send + 'static,
    {
        let mut subscription = Subscription::new(self, topic.into());
        let folded = subscription.history(&mut f).await?;
        subscription.live = true;
        let (sender, receiver) = watch::channel(folded);
        tokio::spawn(async move {
            tokio::select! {
                () = sender.closed() => {}
                Err(error) = live(&mut subscription, &sender, f) => {
                    warn!(topic = %subscription.topic, error = %Report::new(&error), "the fold ends");
                }
            }
        });
        Ok(receiver)
    }
}

/// The log's outage as one client sees it.
#[derive(Debug)]
struct Outage {
    log: EndpointId,
    unanswered: Mutex<Option<Instant>>,
    reachability: watch::Sender<Reachability>,
}

impl Outage {
    /// Returns the outage of the log on `log`, answering until a writer or fold finds otherwise.
    fn new(log: EndpointId) -> Self {
        Outage {
            log,
            unanswered: Mutex::new(None),
            reachability: watch::Sender::new(Reachability::Answering),
        }
    }

    /// Notes that the log failed to answer, making it [`Reachability::Away`] once it has answered
    /// nothing for [`ANSWER`].
    ///
    /// Returns the time left until then, which bounds the caller's next wait, so the outage is
    /// noted when it reaches [`ANSWER`].
    fn lost(&self) -> Option<Duration> {
        let mut unanswered = self
            .unanswered
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let since = *unanswered.get_or_insert_with(Instant::now);
        let remaining = ANSWER.saturating_sub(since.elapsed());
        if remaining.is_zero() {
            self.set(Reachability::Away);
            return None;
        }
        Some(remaining)
    }

    /// Notes that the log answered, which makes it [`Reachability::Answering`].
    fn answered(&self) {
        let mut unanswered = self
            .unanswered
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *unanswered = None;
        self.set(Reachability::Answering);
    }

    /// Sets the client's reachability, logging each change.
    fn set(&self, reachability: Reachability) {
        let changed = self
            .reachability
            .send_if_modified(|current| std::mem::replace(current, reachability) != reachability);
        match reachability {
            _ if !changed => {}
            Reachability::Away => warn!(
                "the log at {} has not answered for {ANSWER:?}; folds hold what they read, and \
                 appends fail until it answers",
                self.log
            ),
            Reachability::Answering => info!("the log at {} answers again", self.log),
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
/// # impl Payload for Note { const TOPIC: &'static str = "note"; }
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
    topic: Cow<'static, str>,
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
    pub fn put_on(
        &mut self,
        topic: impl Into<Cow<'static, str>>,
        payload: &impl Format,
    ) -> &mut Batch {
        self.add(topic.into(), payload, None)
    }

    /// Adds `payload` to the batch, on `topic`, conditional on the topic's newest record being
    /// `newest`, or the topic being empty for `None`, as Kubernetes stores an update only at the
    /// `resourceVersion` it names. The condition is held to the log as it stood before the batch.
    pub fn put_after_on(
        &mut self,
        topic: impl Into<Cow<'static, str>>,
        payload: &impl Format,
        newest: Option<Offset>,
    ) -> &mut Batch {
        let end = newest.map_or_else(Offset::default, Offset::next);
        self.add(topic.into(), payload, Some(end))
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
    fn add(
        &mut self,
        topic: Cow<'static, str>,
        payload: &impl Format,
        end: Option<Offset>,
    ) -> &mut Batch {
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
    client: irpc::Client<Protocol>,
    dialled: Option<Dialled>,
    timeout: Option<Duration>,
    outage: Arc<Outage>,
}

impl Writer {
    /// Commits `batch`, every record or none, and returns its records' offsets, consecutive and in
    /// the batch's order, as RocksDB's `DB::write` takes a `WriteBatch`.
    ///
    /// A batch whose answer is lost is sent again after the backoff, so it is stored at least
    /// once; a batch with a conditional record delivered again is answered with its offsets. A
    /// log's host on the previous release ([`crate::ALPNS`]) takes a batch of one record alone.
    ///
    /// # Errors
    ///
    /// - [`Error::Refused`] if the log refuses the batch: it is empty, its author does not write a
    ///   record's topic, or it holds more than one record and the log's host runs the previous
    ///   release.
    /// - [`Error::Conflict`] if a conditional record's topic's newest record is another.
    /// - [`Error::TimedOut`] if the log answers nothing within the client's timeout, naming the
    ///   batch's first topic; the batch may be stored all the same.
    pub async fn commit(&self, batch: &Batch) -> Result<Range<Offset>> {
        let topic = batch
            .puts
            .first()
            .map_or(Cow::Borrowed(""), |put| put.topic.clone());
        let mut backoff = BACKOFF.build();
        let committed = async {
            loop {
                if let Some(committed) = self.send(batch).await {
                    return committed;
                }
                wait(&mut backoff, self.outage.lost()).await;
            }
        };
        let committed = within(Instant::now(), self.timeout, committed)
            .await
            .map_err(|bound| timed_out(topic, bound))?;
        match committed {
            Committed::Stored(offsets) => Ok(offsets),
            Committed::Conflict { index, newest } => Err(Error::Conflict {
                expected: batch.puts.get(index).and_then(|put| put.end?.previous()),
                found: newest,
            }),
            Committed::Refused(reason) => Err(Error::Refused { reason }),
        }
    }

    /// Sends `batch` once and returns the log's answer, or `None` if the log is not reached or
    /// leaves the request unanswered.
    async fn send(&self, batch: &Batch) -> Option<Committed> {
        let newest = match &self.dialled {
            None => true,
            Some(dialled) => dialled
                .newest()
                .await
                .inspect_err(|error| debug!(error = %Report::new(error), "dialling the log"))
                .ok()?,
        };
        let committed = match (newest, batch.puts.as_slice()) {
            (true, puts) => {
                let puts = puts.iter().map(Put::sent).collect();
                let committed = self.client.rpc(Commit { puts }).await;
                committed
                    .inspect_err(|error| debug!(error = %Report::new(error), "committing a batch"))
                    .ok()?
            }
            (false, [put]) => self.append(put).await?,
            (false, _) => Committed::Refused(String::from(
                "the log's host runs the previous release, which takes one record at a time",
            )),
        };
        self.outage.answered();
        Some(committed)
    }

    /// Appends `put` on the previous release's stream of appends and returns the answer as a
    /// batch of one's, or `None` if the stream ends unanswered.
    async fn append(&self, put: &Put) -> Option<Committed> {
        let request = Append {
            topic: put.topic.clone().into_owned(),
        };
        let (payloads, mut answers) = self.client.bidi_streaming(request, 1, 1).await.ok()?;
        let bytes = put.bytes.clone();
        payloads
            .send(Appended {
                bytes,
                end: put.end,
            })
            .await
            .ok()?;
        Some(match answers.recv().await.ok().flatten()? {
            Answer::Appended(offset) => Committed::Stored(offset..offset.next()),
            Answer::Conflict(newest) => Committed::Conflict { index: 0, newest },
            Answer::Refused(reason) => Committed::Refused(reason),
        })
    }
}

impl Put {
    /// Returns the record as the wire carries it.
    fn sent(&self) -> protocol::Put {
        protocol::Put {
            topic: self.topic.clone().into_owned(),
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
struct Subscription {
    client: irpc::Client<Protocol>,
    timeout: Option<Duration>,
    outage: Arc<Outage>,
    topic: Cow<'static, str>,
    from: Offset,
    log: Option<u128>,
    items: Option<mpsc::Receiver<Item>>,
    backoff: ExponentialBackoff,
    live: bool,
}

impl Subscription {
    /// Returns the subscription to `topic` of `log` from the record its folds start at.
    ///
    /// It subscribes on its first receive.
    fn new(log: &Log, topic: Cow<'static, str>) -> Self {
        Subscription {
            client: log.reads.clone(),
            timeout: log.timeout,
            outage: Arc::clone(&log.outage),
            topic,
            from: log.from,
            log: None,
            items: None,
            backoff: BACKOFF.build(),
            live: false,
        }
    }

    /// Receives the next event, subscribing again after the last record when the stream ends.
    /// Until the fold is live, the event arrives within the client's timeout.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] if the log refuses the subscription, and [`Error::TimedOut`] if a fold's
    /// history waits longer than the client's timeout for its next event.
    async fn recv(&mut self) -> Result<Event> {
        let bound = if self.live { None } else { self.timeout };
        let topic = self.topic.clone();
        within(Instant::now(), bound, self.next())
            .await
            .map_err(|bound| timed_out(topic, bound))?
    }

    /// Notes that the log is away, then waits the backoff's next delay, or until the outage is
    /// due to be logged when that is sooner.
    async fn lost(&mut self) {
        wait(&mut self.backoff, self.outage.lost()).await;
    }

    /// Notes that the log answered with a record or with the end of the topic's history. A
    /// subscription the log opens and then ends, as one whose store fails to read, is no answer:
    /// its waits keep doubling.
    fn answered(&mut self) {
        self.outage.answered();
        self.backoff = BACKOFF.build();
    }

    /// Receives the next event, subscribing again after the last record when the stream ends.
    async fn next(&mut self) -> Result<Event> {
        loop {
            let items = if let Some(items) = &mut self.items {
                items
            } else {
                let request = Subscribe {
                    topic: self.topic.clone().into_owned(),
                    from: self.from,
                    log: self.log,
                };
                match self.client.server_streaming(request, BUFFER).await {
                    Ok(items) => self.items.insert(items),
                    Err(error) => {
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
                Ok(None) | Err(_) => {
                    debug!(topic = %self.topic, "the subscription's stream ended");
                    self.items = None;
                    self.lost().await;
                }
            }
        }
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
fn decode<T: Format>(topic: &str, record: Record<Vec<u8>>) -> Option<Record<T>> {
    let offset = record.offset;
    match record.decode::<T>() {
        Ok(record) => Some(record),
        Err(error @ identity::Error::Version { .. }) => {
            warn!(topic, %offset, error = %Report::new(&error), "skipping a record of another version");
            None
        }
        Err(error) => {
            error!(topic, %offset, error = %Report::new(&error), "skipping a record that fails to decode");
            None
        }
    }
}

/// Returns the error of a wait for the log on `topic` that outlasted `bound`.
fn timed_out(topic: Cow<'static, str>, bound: Duration) -> Error {
    Error::TimedOut { topic, bound }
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
async fn wait(backoff: &mut ExponentialBackoff, due: Option<Duration>) {
    let delay = backoff.next().expect("the backoff has no limit");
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
        const TOPIC: &'static str = "note";
    }

    /// Returns a log's client and the queue of its requests, which the test answers or leaves.
    fn log() -> (Log, Receiver<Message>) {
        let (requests, queued) = channel(64);
        let host = identity::SecretKey::from_bytes(&[2; 32]).public();
        (
            Log::from_client(irpc::Client::local(requests), host),
            queued,
        )
    }

    /// Returns the values `log`'s reachability takes, from its current one, as a task records
    /// each change.
    fn recorded(log: &Log) -> Arc<Mutex<Vec<Reachability>>> {
        let mut reachability = log.reachability();
        let values = Arc::new(Mutex::new(vec![*reachability.borrow_and_update()]));
        let recording = Arc::clone(&values);
        tokio::spawn(async move {
            while reachability.changed().await.is_ok() {
                let value = *reachability.borrow_and_update();
                recording.lock().expect("the values").push(value);
            }
        });
        values
    }

    /// Returns the values recorded so far.
    fn values(recorded: &Mutex<Vec<Reachability>>) -> Vec<Reachability> {
        recorded.lock().expect("the values").clone()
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
                matches!(&committed, Err(Error::TimedOut { topic, bound }) if topic == "note" && *bound == ANSWER),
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
                matches!(&folded, Err(Error::TimedOut { topic, bound }) if topic == "note" && *bound == ANSWER),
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
        let reachability = recorded(&log);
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
        assert_eq!(
            values(&reachability),
            [Reachability::Answering, Reachability::Away]
        );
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
        let reachability = recorded(&log);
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
        let away = [Reachability::Answering, Reachability::Away];
        assert_eq!(values(&reachability), away);
        let committed = log.writer().commit(Batch::new().put(&Note(1))).await;
        assert!(
            matches!(committed, Err(Error::TimedOut { .. })),
            "{committed:?}"
        );
        tokio::time::sleep(ANSWER * 10).await;
        assert_eq!(values(&reachability), away);

        answering.store(true, Ordering::SeqCst);
        tokio::time::sleep(ANSWER * 2).await;
        assert_eq!(
            values(&reachability),
            [
                Reachability::Answering,
                Reachability::Away,
                Reachability::Answering
            ]
        );
        for fold in folds {
            assert!(fold.borrow().is_empty());
        }
    }

    // A fold without a timeout outlasts a log that answers nothing past the bound, finds it away
    // once, and holds the topic's history once the log answers.
    #[tokio::test(start_paused = true)]
    async fn fold_without_a_timeout_outlasts_a_log_that_does_not_answer_and_says_so_once() {
        let (log, queued) = log();
        let reachability = recorded(&log);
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
        let away = [Reachability::Answering, Reachability::Away];
        assert_eq!(values(&reachability), away);

        answering.store(true, Ordering::SeqCst);
        let folded = tokio::time::timeout(ANSWER * 2, folding)
            .await
            .expect("the fold resolves once the log answers")
            .expect("the fold");
        assert_eq!(folded.borrow().len(), 1);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(
            values(&reachability),
            [
                Reachability::Answering,
                Reachability::Away,
                Reachability::Answering
            ]
        );
    }
}
