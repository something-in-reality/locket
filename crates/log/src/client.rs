//! [`Log`]: a log service's client, reached over iroh. A [`Writer`] appends to one topic, each
//! append conditional on the topic's newest record once [`Writer::after`] names it, and a fold
//! keeps a value of one topic current.
//!
//! The client reconnects on its own: a writer reopens its stream and sends its payloads again, a
//! fold's subscription resumes after the last record it folded, and both wait between attempts on
//! an exponential backoff. Every wait for the log has one bound, [`ANSWER`]: an append and a
//! fold's history end with [`Error::TimedOut`] once the log has gone that long without answering,
//! and a live fold holds what it read and subscribes again without end. A client logs at `warn`
//! once the log has answered none of its writers and folds for [`ANSWER`], once for each outage
//! and naming the log's host, and at `info` when the log answers again. A fold reads a record whose
//! payload is its format's version or the one before, and skips every other record: one of
//! another version, logged at `warn`, and one that fails to decode, logged at `error`.

use std::convert::Infallible;
use std::marker::PhantomData;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBackoff, ExponentialBuilder};
use identity::{EndpointId, Host, Id};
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

/// The longest any wait for the log's answer lasts: an append and a fold's history end with
/// [`Error::TimedOut`] once the log has answered nothing for it, a client logs once that its log
/// has answered none of its writers and folds for it, and `belmont` and a host's tasks bound
/// their own waits on the log by it. It is the 30 s after which iroh gives up a path through a
/// relay that carries no traffic: past it the transport itself counts the log's host lost.
pub const ANSWER: Duration = Duration::from_secs(30);

/// The waits before each reconnect: from 100 ms, doubling up to 30 s, without end.
const BACKOFF: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(100))
    .with_max_delay(Duration::from_secs(30))
    .without_max_times();

/// A log service's client: its endpoint id, dialled with this endpoint on the log's ALPN.
///
/// # Examples
///
/// A builder appends a record, and a host keeps the topic folded:
///
/// ```no_run
/// use identity::{Format, Host, Id};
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
/// # async fn run(endpoint: Endpoint, id: Id<Host>) -> log::Result<()> {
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
    pub(crate) client: irpc::Client<Protocol>,
    pub(crate) from: Offset,
    pub(crate) outage: Arc<Outage>,
}

impl Log {
    /// Returns the client of the log service on the host `log`, dialled with `endpoint`.
    #[must_use]
    pub fn new(endpoint: Endpoint, log: Id<Host>) -> Log {
        let log = EndpointId::from(log);
        Log {
            client: irpc::Client::iroh(endpoint, log, ALPN),
            from: Offset::default(),
            outage: Arc::new(Outage::new(log)),
        }
    }

    /// Returns the log as read after the record at `offset`: its folds fold each topic from the
    /// first record after that one, as [`Writer::after`] names the record an append follows.
    #[must_use]
    pub fn after(&self, offset: Offset) -> Log {
        Log {
            from: offset.next(),
            ..self.clone()
        }
    }

    /// Returns a writer of `T`'s topic. The log authorizes each append as it arrives.
    #[must_use]
    pub fn writer<T: Payload>(&self) -> Writer<T> {
        Writer {
            client: self.client.clone(),
            outage: Arc::clone(&self.outage),
            opened: None,
            end: None,
            previous: false,
            payload: PhantomData,
        }
    }

    /// Folds `T`'s topic into an `S` with `f`, from the topic's first record, or the first after
    /// the record [`Log::after`] names, and returns the folded value, which `f` then extends
    /// with each live record.
    ///
    /// The returned receiver holds only complete values: it exists once every record stored as
    /// the fold subscribes is folded, and dropping the future before then stops the fold. When
    /// the log is found empty again, the topic is folded again from `S::default()` and replaces
    /// the value once complete. A task extends the value until every receiver is dropped. A
    /// record that fails to read as `T`, of another version than those `T` reads or failing to
    /// decode, is skipped and logged, so one record ends no fold.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the log refuses the subscription, and [`Error::TimedOut`] when the
    /// log sends none of the topic's history for [`ANSWER`]. The live fold subscribes again for
    /// as long as a receiver is held.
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
                    warn!(topic = T::TOPIC, %error, "the fold ends");
                }
            }
        });
        Ok(receiver)
    }
}

/// The log's outage as one client sees it: the log's host, and while the log is away, since when
/// and whether that is logged.
#[derive(Debug)]
pub(crate) struct Outage {
    log: EndpointId,
    away: Mutex<Option<(Instant, bool)>>,
}

impl Outage {
    /// Returns the outage of the log on `log`, which answers until a writer or a fold finds
    /// otherwise.
    pub(crate) fn new(log: EndpointId) -> Self {
        Outage {
            log,
            away: Mutex::new(None),
        }
    }

    /// Notes that the log failed to answer, and logs it once the log has answered nothing for
    /// [`ANSWER`]. Returns how long remains until then while it is unlogged, which bounds the
    /// caller's wait before its next attempt, so an outage of [`ANSWER`] is logged as it ends.
    fn lost(&self) -> Option<Duration> {
        let mut away = self
            .away
            .lock()
            .expect("the outage's lock is never poisoned");
        let (since, logged) = away.get_or_insert((Instant::now(), false));
        if *logged {
            return None;
        }
        let remaining = ANSWER.saturating_sub(since.elapsed());
        if remaining.is_zero() {
            warn!(
                "the log at {} has not answered for {ANSWER:?}; folds hold what they read, and \
                 appends fail until it answers",
                self.log
            );
            *logged = true;
            return None;
        }
        Some(remaining)
    }

    /// Notes that the log answered, and logs it when its absence was logged.
    fn answered(&self) {
        let away = self
            .away
            .lock()
            .expect("the outage's lock is never poisoned")
            .take();
        if let Some((_, true)) = away {
            info!("the log at {} answers again", self.log);
        }
    }
}

/// A writer of `T`'s topic, the stream it appends on while one is open, for a conditional
/// writer the offset the topic's records must end before, and whether it writes the version
/// before `T`'s own.
#[derive(Debug)]
pub struct Writer<T> {
    client: irpc::Client<Protocol>,
    outage: Arc<Outage>,
    opened: Option<Opened>,
    end: Option<Offset>,
    previous: bool,
    payload: PhantomData<fn(&T)>,
}

/// An open stream of appends: the payloads it sends, and the log's answers.
#[derive(Debug)]
struct Opened {
    payloads: mpsc::Sender<Appended>,
    answers: mpsc::Receiver<Answer>,
}

impl<T: Payload> Writer<T> {
    /// Makes the writer conditional: the log stores its next append only while the topic's
    /// newest record is `newest`, or while the topic is empty when `newest` is `None`, as
    /// Kubernetes stores an update only at the `resourceVersion` it names. Each stored append
    /// becomes the newest record the writer's next append expects.
    #[must_use]
    pub fn after(self, newest: Option<Offset>) -> Writer<T> {
        Writer {
            end: Some(newest.map_or_else(Offset::default, Offset::next)),
            ..self
        }
    }

    /// Makes the writer append each payload at the version before `T`'s own
    /// (`Format::encode_previous`), which a reader one belmont older folds, and a reader of this
    /// belmont folds as well.
    #[must_use]
    pub fn previous(self) -> Writer<T> {
        Writer {
            previous: true,
            ..self
        }
    }

    /// Appends `payload` and returns its offset, as [`Writer::append_all`] appends one payload.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the log refuses the append: this endpoint is outside the topic's
    /// writers, or the topic's name is outside the log's bounds. [`Error::Conflict`] when the
    /// writer is conditional and the topic's newest record is another. [`Error::TimedOut`] when
    /// the log answers nothing for 30 s; the log may hold the payload all the same. The writer
    /// stays usable.
    pub async fn append(&mut self, payload: &T) -> Result<Offset> {
        let mut appended = self.append_all([payload]).await;
        appended.pop().expect("one result for each payload")
    }

    /// Appends each of `payloads` in order, and returns each one's offset or its refusal, as
    /// [`Writer::append`] returns it, in that order.
    ///
    /// The payloads go to the log together on the writer's stream, and the log commits those
    /// that arrive together as one group, so a burst costs one round trip. A conditional writer
    /// sends each payload once the one before is answered, since each stored append is the
    /// record the next expects.
    ///
    /// The log authorizes each append as it arrives. Appends whose answers are lost are sent
    /// again on a new stream, so a payload is stored at least once; a conditional append
    /// delivered again is answered with its offset. Once the log has answered none of them for
    /// 30 s, each payload still unanswered ends as [`Error::TimedOut`]. The open stream leaves the
    /// writer while appends await their answers, so a dropped call leaves the next to open
    /// another.
    pub async fn append_all<'a>(
        &mut self,
        payloads: impl IntoIterator<Item = &'a T>,
    ) -> Vec<Result<Offset>>
    where
        T: 'a,
    {
        let encode = if self.previous {
            T::encode_previous
        } else {
            T::encode
        };
        let encoded: Vec<Vec<u8>> = payloads.into_iter().map(encode).collect();
        let mut appended = Vec::with_capacity(encoded.len());
        let mut backoff = BACKOFF.build();
        let mut deadline = Instant::now() + ANSWER;
        while appended.len() < encoded.len() {
            let rest = &encoded[appended.len()..];
            let window = if self.end.is_some() { 1 } else { BUFFER };
            let burst = &rest[..rest.len().min(window)];
            let sent = self.send(burst, &mut backoff);
            let Ok(answers) = tokio::time::timeout_at(deadline, sent).await else {
                appended.extend(rest.iter().map(|_| Err(timed_out(T::TOPIC))));
                break;
            };
            if !answers.is_empty() {
                deadline = Instant::now() + ANSWER;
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

    /// Sends `burst` on the writer's stream and returns the log's answers, in order: one for each
    /// payload, or fewer when the stream fails to open or ends first, after `backoff`'s next
    /// wait. A stream that answered every payload stays the writer's.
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

    /// Returns the writer's open stream, which leaves the writer, or opens one.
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
                debug!(topic = T::TOPIC, %error, "opening a stream of appends");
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

/// A subscription to one topic across reconnects: the log it follows and its client's outage,
/// the offset it resumes from, the stream of the log's items while one is open, the waits before
/// resubscribing, and whether its fold is live.
#[derive(Debug)]
struct Subscription {
    client: irpc::Client<Protocol>,
    outage: Arc<Outage>,
    topic: &'static str,
    from: Offset,
    log: Option<u128>,
    items: Option<mpsc::Receiver<Item>>,
    backoff: ExponentialBackoff,
    live: bool,
}

impl Subscription {
    /// Returns the subscription to `topic` of `log`, from the record its folds start at, which
    /// subscribes on its first receive.
    fn new(log: &Log, topic: &'static str) -> Self {
        Subscription {
            client: log.client.clone(),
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
    /// Until the fold is live, the event arrives within [`ANSWER`].
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the log refuses the subscription, and [`Error::TimedOut`] when a
    /// fold's history waits [`ANSWER`] for its next event.
    async fn recv(&mut self) -> Result<Event> {
        if self.live {
            return self.next().await;
        }
        let topic = self.topic;
        tokio::time::timeout(ANSWER, self.next())
            .await
            .map_err(|_| timed_out(topic))?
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
                        debug!(topic = self.topic, %error, "subscribing");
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

    /// Folds the records up to the next catch-up marker with `f` into a fresh `S`, which the log
    /// found empty again starts from `S::default()`.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the log refuses the subscription, and [`Error::TimedOut`] when the
    /// fold's history waits [`ANSWER`] for its next event.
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

/// Decodes `record`'s payload as `T`, or logs the record and returns `None`: at `warn` when it is
/// a version of `T`'s format other than those this build reads, and at `error` when it fails to
/// decode, as a record appended by a faulty writer does.
fn decode<T: Payload>(record: Record<Vec<u8>>) -> Option<Record<T>> {
    let offset = record.offset;
    match record.decode::<T>() {
        Ok(record) => Some(record),
        Err(error @ identity::Error::Version { .. }) => {
            warn!(topic = T::TOPIC, %offset, %error, "skipping a record of another version");
            None
        }
        Err(error) => {
            error!(topic = T::TOPIC, %offset, %error, "skipping a record that fails to decode");
            None
        }
    }
}

/// Returns the error of a wait for the log on `topic` that outlasted [`ANSWER`].
fn timed_out(topic: &'static str) -> Error {
    Error::TimedOut {
        topic,
        bound: ANSWER,
    }
}

/// Waits the next delay of `backoff`, or `due` when it is sooner.
async fn wait(backoff: &mut ExponentialBackoff, due: Option<Duration>) {
    let delay = backoff.next().expect("the backoff has no limit");
    tokio::time::sleep(due.map_or(delay, |due| delay.min(due))).await;
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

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
        let log = Log {
            client: irpc::Client::local(requests),
            from: Offset::default(),
            outage: Arc::new(Outage::new(host)),
        };
        (log, queued)
    }

    /// Counts the events at `warn`, and at `info`.
    #[derive(Clone, Default)]
    struct Events(Arc<AtomicUsize>, Arc<AtomicUsize>);

    impl Events {
        /// Counts the events of this thread's tracing while the guard is held.
        fn counted(&self) -> tracing::subscriber::DefaultGuard {
            use tracing_subscriber::layer::SubscriberExt as _;
            tracing::subscriber::set_default(tracing_subscriber::registry().with(self.clone()))
        }

        fn warnings(&self) -> usize {
            self.0.load(Ordering::SeqCst)
        }

        fn infos(&self) -> usize {
            self.1.load(Ordering::SeqCst)
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Events {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            match *event.metadata().level() {
                tracing::Level::WARN => self.0.fetch_add(1, Ordering::SeqCst),
                tracing::Level::INFO => self.1.fetch_add(1, Ordering::SeqCst),
                _ => 0,
            };
        }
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
    // to read the topic, is subscribed to on the doubling backoff, and a live fold logs once
    // that it has not answered.
    #[tokio::test(start_paused = true)]
    async fn subscription_the_log_opens_and_ends_backs_off() {
        let events = Events::default();
        let _counted = events.counted();

        let (log, mut queued) = log();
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
        assert_eq!(events.warnings(), 1);
        assert!(folded.borrow().is_empty());
    }

    // The live folds and the writer of one client whose log goes away keep the folds' values,
    // subscribe and append again, and log once for the outage that the log is away, as the
    // outage reaches the bound, and once that it answers again when it does.
    #[tokio::test(start_paused = true)]
    async fn client_says_once_per_outage_that_its_log_is_away_and_answers_again() {
        use std::sync::atomic::AtomicBool;

        let events = Events::default();
        let _counted = events.counted();

        let (log, mut queued) = log();
        let answering = Arc::new(AtomicBool::new(true));
        let serving = Arc::clone(&answering);
        tokio::spawn(async move {
            while let Some(message) = queued.recv().await {
                let Message::Subscribe(subscribe) = message else {
                    continue;
                };
                if !serving.load(Ordering::SeqCst) {
                    continue;
                }
                let WithChannels { tx, .. } = subscribe;
                let serving = Arc::clone(&serving);
                tokio::spawn(async move {
                    for item in [Item::Opened(1), Item::Live] {
                        tx.send(item).await.ok();
                    }
                    while serving.load(Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                });
            }
        });
        let folds = [
            log.fold(Vec::<Record<Note>>::push).await.expect("a fold"),
            log.fold(Vec::<Record<Note>>::push).await.expect("a fold"),
        ];

        answering.store(false, Ordering::SeqCst);
        tokio::time::sleep(ANSWER + Duration::from_secs(3)).await;
        assert_eq!((events.warnings(), events.infos()), (1, 0));
        let appended = log.writer::<Note>().append(&Note(1)).await;
        assert!(
            matches!(appended, Err(Error::TimedOut { .. })),
            "{appended:?}"
        );
        tokio::time::sleep(ANSWER * 10).await;
        assert_eq!((events.warnings(), events.infos()), (1, 0));

        answering.store(true, Ordering::SeqCst);
        tokio::time::sleep(ANSWER * 2).await;
        assert_eq!((events.warnings(), events.infos()), (1, 1));
        for fold in folds {
            assert!(fold.borrow().is_empty());
        }
    }
}
