//! [`Log`], a log server's client, and its [`Writer`].

use std::convert::Infallible;
use std::future::Future;
use std::marker::PhantomData;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBackoff, ExponentialBuilder};
use identity::{EndpointId, Id, Report};
use iroh::Endpoint;
use irpc::channel::mpsc;
use tokio::sync::watch;
use tokio::time::Instant;
use tracing::{debug, error, info, warn};

use crate::ALPN;
use crate::error::{Error, Result};
use crate::offset::Offset;
use crate::protocol::{Answer, Append, Item, Payload as Appended, Protocol, Subscribe};
use crate::record::{Payload, Record};

/// How many items a stream buffers between the log and its reader.
const BUFFER: usize = 64;

/// The default bound on a wait for the log's answer ([`Log::timeout`]).
///
/// It is the 30 s after which iroh gives up a relay path that carries no traffic, so past it the
/// transport itself counts the log's host lost. `belmont` and a host's tasks bound their own waits
/// on the log by it.
pub const ANSWER: Duration = Duration::from_secs(30);

/// The waits before each reconnect: from 100 ms, doubling up to 30 s, without end.
pub(crate) const BACKOFF: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(100))
    .with_max_delay(Duration::from_secs(30))
    .without_max_times();

/// A log server's client, dialled with this endpoint on the log's ALPN.
///
/// The client reconnects on its own, on an exponential backoff: a writer sends its unanswered
/// payloads again on a new stream, and a fold resumes after the last record it folded. Each wait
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
/// use log::{Log, Payload, Record};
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
/// let offset = log.writer::<Note>().append(&Note("hello".into())).await?;
/// let mut notes = log.fold(Vec::<Record<Note>>::push).await?;
/// assert!(notes.borrow().iter().any(|note| note.offset == offset));
/// notes.changed().await.ok();
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Log {
    client: irpc::Client<Protocol>,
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
        let log = EndpointId::from(log);
        Log::from_client(irpc::Client::iroh(endpoint, log, ALPN), log)
    }

    /// Returns the client of the log at endpoint `log` through `client`, read from its first
    /// record, bounded by [`ANSWER`].
    pub(crate) fn from_client(client: irpc::Client<Protocol>, log: EndpointId) -> Log {
        Log {
            reads: client.clone(),
            client,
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
    /// An append, and a fold until it holds the topic's history, ends with [`Error::TimedOut`]
    /// once the log has answered nothing for `timeout`.
    #[must_use]
    pub fn timeout(&self, timeout: Option<Duration>) -> Log {
        Log {
            timeout,
            ..self.clone()
        }
    }

    /// Returns the log that appends as this one does and folds through `replica`, a client of a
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

    /// Returns a writer of `T`'s topic.
    #[must_use]
    pub fn writer<T: Payload>(&self) -> Writer<T> {
        Writer {
            client: self.client.clone(),
            timeout: self.timeout,
            outage: Arc::clone(&self.outage),
            opened: None,
            end: None,
            payload: PhantomData,
        }
    }

    /// Folds `T`'s topic into an `S` with `f`, from the topic's first record or the first after
    /// [`Log::after`], and keeps the value current with each live record.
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
    pub async fn fold<T, S, F>(&self, mut f: F) -> Result<watch::Receiver<S>>
    where
        T: Payload,
        S: Default + Send + Sync + 'static,
        F: FnMut(&mut S, Record<T>) + Send + 'static,
    {
        let mut subscription = Subscription::new(self, T::TOPIC);
        let folded = subscription.history(&mut f).await?;
        subscription.live = true;
        let (sender, receiver) = watch::channel(folded);
        tokio::spawn(async move {
            tokio::select! {
                () = sender.closed() => {}
                Err(error) = live(&mut subscription, &sender, f) => {
                    warn!(topic = T::TOPIC, error = %Report::new(&error), "the fold ends");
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

/// A writer of `T`'s topic, created by [`Log::writer`].
#[derive(Debug)]
pub struct Writer<T> {
    client: irpc::Client<Protocol>,
    timeout: Option<Duration>,
    outage: Arc<Outage>,
    opened: Option<Opened>,
    end: Option<Offset>,
    payload: PhantomData<fn(&T)>,
}

/// An open stream of appends and the log's answers.
#[derive(Debug)]
struct Opened {
    payloads: mpsc::Sender<Appended>,
    answers: mpsc::Receiver<Answer>,
}

impl<T: Payload> Writer<T> {
    /// Makes the writer conditional: the log stores its next append only if the topic's newest
    /// record is `newest`, or the topic is empty for `None`, as Kubernetes stores an update only
    /// at the `resourceVersion` it names. Each stored append becomes the newest the next expects.
    #[must_use]
    pub fn after(self, newest: Option<Offset>) -> Writer<T> {
        Writer {
            end: Some(newest.map_or_else(Offset::default, Offset::next)),
            ..self
        }
    }

    /// Appends `payload` and returns its offset, as [`Writer::append_all`] does.
    ///
    /// # Errors
    ///
    /// - [`Error::Refused`] if the log refuses the append.
    /// - [`Error::Conflict`] if the writer is conditional and the topic's newest record is
    ///   another.
    /// - [`Error::TimedOut`] if the log answers nothing within the client's timeout; the payload
    ///   may be stored all the same.
    ///
    /// The writer stays usable after each.
    pub async fn append(&mut self, payload: &T) -> Result<Offset> {
        let mut appended = self.append_all([payload]).await;
        appended.pop().expect("one result for each payload")
    }

    /// Appends each of `payloads` in order and returns each result, as [`Writer::append`] does.
    ///
    /// The payloads go together on the writer's stream and the log commits those that arrive
    /// together as one group, so a burst costs one round trip; a conditional writer sends each
    /// once the one before is answered. The log authorizes each append as it arrives.
    ///
    /// Payloads whose answers are lost are sent again on a new stream, so each is stored at least
    /// once; a conditional append delivered again is answered with its offset. Once the log has
    /// answered none for the client's timeout, each payload still unanswered ends as
    /// [`Error::TimedOut`]. A dropped call leaves the writer to open a new stream.
    pub async fn append_all<'a>(
        &mut self,
        payloads: impl IntoIterator<Item = &'a T>,
    ) -> Vec<Result<Offset>>
    where
        T: 'a,
    {
        let encoded: Vec<Vec<u8>> = payloads.into_iter().map(T::encode).collect();
        let mut appended = Vec::with_capacity(encoded.len());
        let mut backoff = BACKOFF.build();
        let mut answered = Instant::now();
        while appended.len() < encoded.len() {
            let rest = &encoded[appended.len()..];
            let window = if self.end.is_some() { 1 } else { BUFFER };
            let burst = &rest[..rest.len().min(window)];
            let timeout = self.timeout;
            let sent = self.send(burst, &mut backoff);
            let answers = match within(answered, timeout, sent).await {
                Ok(answers) => answers,
                Err(bound) => {
                    appended.extend(rest.iter().map(|_| Err(timed_out(T::TOPIC, bound))));
                    break;
                }
            };
            if !answers.is_empty() {
                answered = Instant::now();
            }
            for answer in answers {
                appended.push(match answer {
                    Answer::Appended(offset) => {
                        self.end = self.end.map(|_| offset.next());
                        Ok(offset)
                    }
                    Answer::Conflict(newest) => Err(Error::Conflict {
                        expected: self.end.and_then(Offset::previous),
                        found: newest,
                    }),
                    Answer::Refused(reason) => Err(Error::Refused { reason }),
                });
            }
        }
        appended
    }

    /// Sends `burst` on the writer's stream and returns the log's answers in order.
    ///
    /// If the stream fails to open or ends first, returns fewer, after `backoff`'s next wait. A
    /// stream that answered every payload stays the writer's.
    async fn send(&mut self, burst: &[Vec<u8>], backoff: &mut ExponentialBackoff) -> Vec<Answer> {
        let Some(Opened {
            payloads,
            mut answers,
        }) = self.open().await
        else {
            wait(backoff, self.outage.lost()).await;
            return Vec::new();
        };
        let end = self.end;
        let send = async {
            for bytes in burst {
                let bytes = bytes.clone();
                payloads.send(Appended { bytes, end }).await.ok()?;
            }
            Some(())
        };
        let receive = async {
            let mut received = Vec::with_capacity(burst.len());
            while received.len() < burst.len()
                && let Ok(Some(answer)) = answers.recv().await
            {
                received.push(answer);
            }
            received
        };
        let (sent, received) = tokio::join!(send, receive);
        if !received.is_empty() {
            self.outage.answered();
        }
        if sent.is_some() && received.len() == burst.len() {
            self.opened = Some(Opened { payloads, answers });
        } else {
            debug!(topic = T::TOPIC, "the stream of appends ended unanswered");
            wait(backoff, self.outage.lost()).await;
        }
        received
    }

    /// Takes the writer's open stream, or opens one.
    async fn open(&mut self) -> Option<Opened> {
        if let Some(opened) = self.opened.take() {
            return Some(opened);
        }
        let request = Append {
            topic: T::TOPIC.to_owned(),
        };
        match self.client.bidi_streaming(request, BUFFER, BUFFER).await {
            Ok((payloads, answers)) => Some(Opened { payloads, answers }),
            Err(error) => {
                debug!(topic = T::TOPIC, error = %Report::new(&error), "opening a stream of appends");
                None
            }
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
    topic: &'static str,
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
    fn new(log: &Log, topic: &'static str) -> Self {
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
        let topic = self.topic;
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
                    topic: self.topic.to_owned(),
                    from: self.from,
                    log: self.log,
                };
                match self.client.server_streaming(request, BUFFER).await {
                    Ok(items) => self.items.insert(items),
                    Err(error) => {
                        debug!(topic = self.topic, error = %Report::new(&error), "subscribing");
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
                    debug!(topic = self.topic, "the subscription's stream ended");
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
        T: Payload,
        S: Default,
    {
        let mut folded = S::default();
        loop {
            match self.recv().await? {
                Event::Record(record) => {
                    if let Some(record) = decode::<T>(record) {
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
    T: Payload,
    S: Default,
{
    loop {
        match subscription.recv().await? {
            Event::Record(record) => {
                if let Some(record) = decode::<T>(record) {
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

/// Decodes `record`'s payload as `T`, or logs the record and returns `None`: at `warn` for
/// another version of `T`'s format, at `error` if it fails to decode.
fn decode<T: Payload>(record: Record<Vec<u8>>) -> Option<Record<T>> {
    let offset = record.offset;
    match record.decode::<T>() {
        Ok(record) => Some(record),
        Err(error @ identity::Error::Version { .. }) => {
            warn!(topic = T::TOPIC, %offset, error = %Report::new(&error), "skipping a record of another version");
            None
        }
        Err(error) => {
            error!(topic = T::TOPIC, %offset, error = %Report::new(&error), "skipping a record that fails to decode");
            None
        }
    }
}

/// Returns the error of a wait for the log on `topic` that outlasted `bound`.
fn timed_out(topic: &'static str, bound: Duration) -> Error {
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

    impl identity::Format for Note {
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

    // An append to a log that takes the request and answers nothing, as one whose store has
    // stopped writing, and to a log that is unreachable, ends at the bound with `TimedOut` for
    // each payload, and the writer appends again afterwards.
    #[tokio::test(start_paused = true)]
    async fn append_to_a_log_that_does_not_answer_times_out() {
        for reachable in [true, false] {
            let (log, queued) = log();
            let _held = reachable.then_some(queued);
            let mut writer = log.writer::<Note>();
            let started = Instant::now();
            let appended = writer.append_all(&[Note(1), Note(2)]).await;
            assert_eq!(started.elapsed(), ANSWER, "reachable: {reachable}");
            assert_eq!(appended.len(), 2);
            for appended in appended {
                assert!(
                    matches!(appended, Err(Error::TimedOut { topic: "note", bound }) if bound == ANSWER),
                    "{appended:?}"
                );
            }
            let again = writer.append(&Note(3)).await;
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
                matches!(folded, Err(Error::TimedOut { topic: "note", bound }) if bound == ANSWER),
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
        let appended = log.writer::<Note>().append(&Note(1)).await;
        assert!(
            matches!(appended, Err(Error::TimedOut { .. })),
            "{appended:?}"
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
            payload: identity::Format::encode(&Note(1)),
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
