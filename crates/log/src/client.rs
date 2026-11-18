//! [`Log`]: a log service's client, reached over iroh. A [`Writer`] appends to one topic, each
//! append conditional on the topic's newest record once [`Writer::after`] names it, and a fold
//! keeps a value of one topic current.
//!
//! The client reconnects on its own: a writer reopens its stream and sends its payloads again, a
//! fold's subscription resumes after the last record it folded, and both wait between attempts on
//! an exponential backoff. A fold reads a record whose payload is its format's version or the one
//! before, and skips a record of any other version, logging it at `warn`.

use std::convert::Infallible;
use std::marker::PhantomData;
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBackoff, ExponentialBuilder};
use identity::{EndpointId, Host, Id, Level};
use iroh::Endpoint;
use irpc::channel::mpsc;
use tokio::sync::watch;
use tracing::{debug, warn};

use crate::ALPN;
use crate::error::{Error, Result};
use crate::offset::Offset;
use crate::protocol::{Answer, Append, Item, Payload as Appended, Protocol, Subscribe};
use crate::record::{Payload, Record};

/// How many items a stream buffers between the log and its reader.
const BUFFER: usize = 64;

/// The waits before each reconnect: from 100 ms, doubling up to 30 s, without end.
const BACKOFF: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_millis(100))
    .with_max_delay(Duration::from_secs(30))
    .without_max_times();

/// A log service's client: its endpoint id, dialled with this endpoint on the log's ALPN, for an
/// endpoint at level `A`. It writes the topics whose [`Payload::Author`] is `A`, so a host's
/// `Log<Host>` makes no writer of a topic a `belmont` process writes, and reads every topic.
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
///     type Author = Host;
/// }
///
/// # async fn run(endpoint: Endpoint, id: Id<Host>) -> log::Result<()> {
/// let log = Log::<Host>::new(endpoint, id);
/// let offset = log.writer::<Note>().append(&Note("hello".into())).await?;
/// let mut notes = log.fold(Vec::<Record<Note>>::push).await?;
/// assert!(notes.borrow().iter().any(|note| note.offset == offset));
/// notes.changed().await.ok();
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Log<A> {
    pub(crate) client: irpc::Client<Protocol>,
    pub(crate) from: Offset,
    pub(crate) author: PhantomData<fn() -> A>,
}

impl<A: Level> Log<A> {
    /// Returns the client of the log service on the host `log`, dialled with `endpoint`.
    #[must_use]
    pub fn new(endpoint: Endpoint, log: Id<Host>) -> Log<A> {
        Log {
            client: irpc::Client::iroh(endpoint, EndpointId::from(log), ALPN),
            from: Offset::default(),
            author: PhantomData,
        }
    }

    /// Returns the log as read after the record at `offset`: its folds fold each topic from the
    /// first record after that one, as [`Writer::after`] names the record an append follows.
    #[must_use]
    pub fn after(&self, offset: Offset) -> Log<A> {
        Log {
            client: self.client.clone(),
            from: offset.next(),
            author: PhantomData,
        }
    }

    /// Returns a writer of `T`'s topic, a topic this level writes. The log authorizes each append
    /// as it arrives.
    #[must_use]
    pub fn writer<T: Payload<Author = A>>(&self) -> Writer<T> {
        Writer {
            client: self.client.clone(),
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
    /// record of a version other than those `T` reads is skipped.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the log refuses the subscription, and [`Error::Payload`] when a
    /// stored record fails to decode as `T` for a reason other than its version.
    pub async fn fold<T, S, F>(&self, mut f: F) -> Result<watch::Receiver<S>>
    where
        T: Payload,
        S: Default + Send + Sync + 'static,
        F: FnMut(&mut S, Record<T>) + Send + 'static,
    {
        let mut subscription = Subscription::new(self.client.clone(), T::TOPIC, self.from);
        let folded = subscription.history(&mut f).await?;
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

/// A writer of `T`'s topic, the stream it appends on while one is open, for a conditional
/// writer the offset the topic's records must end before, and whether it writes the version
/// before `T`'s own.
#[derive(Debug)]
pub struct Writer<T> {
    client: irpc::Client<Protocol>,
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
    /// writer is conditional and the topic's newest record is another. The writer stays usable.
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
    /// delivered again is answered with the offset it was stored at. The open stream leaves the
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
        while appended.len() < encoded.len() {
            let rest = &encoded[appended.len()..];
            let window = if self.end.is_some() { 1 } else { BUFFER };
            let burst = &rest[..rest.len().min(window)];
            let Some(Opened {
                payloads,
                mut answers,
            }) = self.open().await
            else {
                wait(&mut backoff).await;
                continue;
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
            let answered = sent.is_some() && received.len() == burst.len();
            for answer in received {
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
            if answered {
                self.opened = Some(Opened { payloads, answers });
            } else {
                debug!(topic = T::TOPIC, "the stream of appends ended unanswered");
                wait(&mut backoff).await;
            }
        }
        appended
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

/// A subscription to one topic across reconnects: the log it follows, the offset it resumes
/// from, the stream of the log's items while one is open, and the waits before resubscribing.
#[derive(Debug)]
struct Subscription {
    client: irpc::Client<Protocol>,
    topic: &'static str,
    from: Offset,
    log: Option<u128>,
    items: Option<mpsc::Receiver<Item>>,
    backoff: ExponentialBackoff,
}

impl Subscription {
    /// Returns the subscription to `topic` from the record at `from`, which subscribes on its
    /// first receive.
    fn new(client: irpc::Client<Protocol>, topic: &'static str, from: Offset) -> Self {
        Subscription {
            client,
            topic,
            from,
            log: None,
            items: None,
            backoff: BACKOFF.build(),
        }
    }

    /// Receives the next event, subscribing again after the last record when the stream ends.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the log refuses the subscription.
    async fn recv(&mut self) -> Result<Event> {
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
                        wait(&mut self.backoff).await;
                        continue;
                    }
                }
            };
            match items.recv().await {
                Ok(Some(Item::Opened(id))) => {
                    self.log = Some(id);
                    self.backoff = BACKOFF.build();
                }
                Ok(Some(Item::Reset(id))) => {
                    self.log = Some(id);
                    self.from = Offset::default();
                    self.backoff = BACKOFF.build();
                    return Ok(Event::Reset);
                }
                Ok(Some(Item::Record(record))) => {
                    self.from = record.offset.next();
                    return Ok(Event::Record(record));
                }
                Ok(Some(Item::Live)) => return Ok(Event::Live),
                Ok(Some(Item::Refused(reason))) => return Err(Error::Refused { reason }),
                Ok(None) | Err(_) => {
                    debug!(topic = self.topic, "the subscription's stream ended");
                    self.items = None;
                    wait(&mut self.backoff).await;
                }
            }
        }
    }

    /// Folds the records up to the next catch-up marker with `f` into a fresh `S`, which the log
    /// found empty again starts from `S::default()`.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the log refuses the subscription, and [`Error::Payload`] when a
    /// record fails to decode for a reason other than its version.
    async fn history<T, S>(&mut self, f: &mut impl FnMut(&mut S, Record<T>)) -> Result<S>
    where
        T: Payload,
        S: Default,
    {
        let mut folded = S::default();
        loop {
            match self.recv().await? {
                Event::Record(record) => {
                    if let Some(record) = decode::<T>(record)? {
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
                if let Some(record) = decode::<T>(record)? {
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

/// Decodes `record`'s payload as `T`, or returns `None` and logs the record at `warn` when it is
/// a version of `T`'s format other than those this build reads.
///
/// # Errors
///
/// [`Error::Payload`] when the payload fails to decode for another reason.
fn decode<T: Payload>(record: Record<Vec<u8>>) -> Result<Option<Record<T>>> {
    match record.decode::<T>() {
        Ok(record) => Ok(Some(record)),
        Err(Error::Payload {
            offset,
            source: source @ identity::Error::Version { .. },
        }) => {
            warn!(topic = T::TOPIC, %offset, error = %source, "skipping a record of another version");
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Waits the next delay of `backoff`.
async fn wait(backoff: &mut ExponentialBackoff) {
    let delay = backoff.next().expect("the backoff has no limit");
    tokio::time::sleep(delay).await;
}
