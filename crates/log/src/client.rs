//! [`Log`]: a log service's client, reached over iroh. A [`Writer`] appends to one topic, its
//! payloads encoded or as given, a subscription yields one topic's records, decoded or as stored,
//! and a fold keeps a value of one topic current.
//!
//! The client reconnects on its own: a writer reopens and is authorized again, a subscription
//! resumes after the last record it yielded, and both wait between attempts, doubling the wait.
//! A subscription and a fold skip a record whose payload is a newer version of its format than
//! this build reads, logging it at `warn`.

use std::convert::Infallible;
use std::iter;
use std::marker::PhantomData;
use std::time::Duration;

use futures_util::{Stream, stream};
use identity::EndpointId;
use iroh::Endpoint;
use irpc::channel::mpsc;
use tokio::sync::watch;
use tracing::{debug, warn};

use crate::ALPN;
use crate::error::{Error, Result};
use crate::offset::Offset;
use crate::protocol::{Answer, Item, Open, Protocol, Subscribe};
use crate::record::{Payload, Record};

/// How many items a stream buffers between the log and its reader.
const BUFFER: usize = 64;

/// The first wait before a reconnect.
const BACKOFF: Duration = Duration::from_millis(100);

/// The longest wait before a reconnect.
const BACKOFF_MAX: Duration = Duration::from_secs(30);

/// A log service's client: its endpoint id, dialled with this endpoint on the log's ALPN.
///
/// # Examples
///
/// A builder appends a record, and a host keeps the topic folded:
///
/// ```no_run
/// use identity::{EndpointId, Format};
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
/// # async fn run(endpoint: Endpoint, id: EndpointId) -> log::Result<()> {
/// let log = Log::new(endpoint, id);
/// let offset = log.writer::<Note>().await?.append(&Note("hello".into())).await?;
/// let mut notes = log.fold::<Note, Vec<Record<Note>>>().await?;
/// assert!(notes.borrow().iter().any(|note| note.offset == offset));
/// notes.changed().await.ok();
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Log {
    pub(crate) client: irpc::Client<Protocol>,
}

impl Log {
    /// Returns the client of the log service at `log`, dialled with `endpoint`.
    #[must_use]
    pub fn new(endpoint: Endpoint, log: EndpointId) -> Log {
        Log {
            client: irpc::Client::iroh(endpoint, log, ALPN),
        }
    }

    /// Opens a writer of `T`'s topic, which the log authorizes once, as it opens.
    ///
    /// The client reconnects until the log answers. The log's host admits the cluster's
    /// endpoints, and closes the connection of any other.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the log refuses the writer: this endpoint is outside the topic's
    /// writers, or the topic's name is outside the log's bounds.
    pub async fn writer<T: Payload>(&self) -> Result<Writer<T>> {
        Writer::open(self.client.clone(), T::TOPIC).await
    }

    /// Opens a writer of `topic`, whose payloads the log stores as given, as [`Log::writer`]
    /// opens a payload's topic.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the log refuses the writer: this endpoint is outside the topic's
    /// writers, or the topic's name is outside the log's bounds.
    pub async fn open(&self, topic: &str) -> Result<Writer<Vec<u8>>> {
        Writer::open(self.client.clone(), topic).await
    }

    /// Returns `T`'s topic from `from`: every record already stored, then each live record as it
    /// is stored.
    ///
    /// The stream resumes after its last record across reconnects, and skips a record of a newer
    /// version than `T` reads. It ends with its first error: the log refusing the subscription, a
    /// payload failing to decode, or [`Error::Wiped`] when the log was wiped.
    pub fn subscribe<T: Payload>(
        &self,
        from: Offset,
    ) -> impl Stream<Item = Result<Record<T>>> + Send + 'static {
        Subscription::new(self.client.clone(), T::TOPIC, from).into_stream(decode::<T>)
    }

    /// Returns `topic` from `from` as [`Log::subscribe`] returns a payload's topic, each record's
    /// payload as the log stores it: a version, then the value.
    ///
    /// The stream ends with its first error: the log refusing the subscription, or
    /// [`Error::Wiped`] when the log was wiped.
    pub fn follow(
        &self,
        topic: &str,
        from: Offset,
    ) -> impl Stream<Item = Result<Record<Vec<u8>>>> + Send + 'static {
        Subscription::new(self.client.clone(), topic, from).into_stream(stored)
    }

    /// Returns every record of `topic` stored from `from` as the request reaches the log, each
    /// payload as the log stores it. When the log was wiped, the records are the new log's.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the log refuses the subscription.
    pub async fn history(&self, topic: &str, from: Offset) -> Result<Vec<Record<Vec<u8>>>> {
        Subscription::new(self.client.clone(), topic, from)
            .history(stored)
            .await
    }

    /// Folds `T`'s topic into an `S`, from its first record, and returns the folded value, which
    /// live records then extend.
    ///
    /// The returned receiver holds only complete values: it exists once every record stored as
    /// the fold subscribes is folded, and dropping the future before then stops the fold. When
    /// the log was wiped, the topic is folded again from `S::default()` and replaces the value
    /// once complete. A task extends the value until every receiver is dropped. A record of a
    /// newer version than `T` reads is skipped.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the log refuses the subscription, and [`Error::Payload`] when a
    /// stored record fails to decode as `T` for a reason other than its version.
    pub async fn fold<T, S>(&self) -> Result<watch::Receiver<S>>
    where
        T: Payload,
        S: Default + Extend<Record<T>> + Send + Sync + 'static,
    {
        let mut subscription = Subscription::new(self.client.clone(), T::TOPIC, Offset::default());
        let folded = subscription.history(decode::<T>).await?;
        let (sender, receiver) = watch::channel(folded);
        tokio::spawn(async move {
            tokio::select! {
                () = sender.closed() => {}
                Err(error) = extend::<T, S>(&mut subscription, &sender) => {
                    warn!(topic = T::TOPIC, %error, "the fold ends");
                }
            }
        });
        Ok(receiver)
    }
}

/// A writer of one topic: the capability to append, which the log authorized when it opened.
/// `Writer<T>` appends `T`s to `T`'s topic, and `Writer<Vec<u8>>` appends payloads as given.
#[derive(Debug)]
pub struct Writer<T> {
    client: irpc::Client<Protocol>,
    topic: String,
    opened: Option<Opened>,
    payload: PhantomData<fn(&T)>,
}

/// An open writer: the payloads it sends, and the log's answers.
#[derive(Debug)]
struct Opened {
    payloads: mpsc::Sender<Vec<u8>>,
    answers: mpsc::Receiver<Answer>,
}

impl<T: Payload> Writer<T> {
    /// Appends `payload` and returns its offset.
    ///
    /// An append whose answer is lost is sent again once the writer reopens, so a payload is stored
    /// at least once. The open writer leaves its slot while an append awaits its answer, so a
    /// dropped append leaves the next append to reopen it.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the log refuses the writer as it reopens, and [`Error::Protocol`]
    /// when the log answers outside its protocol.
    pub async fn append(&mut self, payload: &T) -> Result<Offset> {
        self.send(payload.encode()).await
    }
}

impl Writer<Vec<u8>> {
    /// Appends `payload` as given and returns its offset, as [`Writer::append`] appends a
    /// payload's encoding.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the log refuses the writer as it reopens, and [`Error::Protocol`]
    /// when the log answers outside its protocol.
    pub async fn append(&mut self, payload: &[u8]) -> Result<Offset> {
        self.send(payload.to_vec()).await
    }
}

impl<T> Writer<T> {
    /// Opens a writer of `topic`.
    async fn open(client: irpc::Client<Protocol>, topic: &str) -> Result<Self> {
        let opened = open(&client, topic).await?;
        Ok(Writer {
            client,
            topic: topic.to_owned(),
            opened: Some(opened),
            payload: PhantomData,
        })
    }

    /// Sends `bytes` until the log answers with their offset, reopening the writer when its
    /// stream ends.
    async fn send(&mut self, bytes: Vec<u8>) -> Result<Offset> {
        let mut backoff = Backoff::default();
        loop {
            let Opened {
                payloads,
                mut answers,
            } = match self.opened.take() {
                Some(opened) => opened,
                None => open(&self.client, &self.topic).await?,
            };
            let answer = match payloads.send(bytes.clone()).await {
                Ok(()) => answers.recv().await.ok().flatten(),
                Err(_) => None,
            };
            let expected = "the offset of the payload appended";
            match answer {
                Some(Answer::Appended(offset)) => {
                    self.opened = Some(Opened { payloads, answers });
                    return Ok(offset);
                }
                Some(Answer::Opened) => {
                    return Err(Error::Protocol {
                        expected,
                        found: "a second opening".to_owned(),
                    });
                }
                Some(Answer::Refused(reason)) => {
                    return Err(Error::Protocol {
                        expected,
                        found: format!("a refusal: {reason}"),
                    });
                }
                None => {
                    debug!(topic = %self.topic, "the writer's stream ended; reopening it");
                    backoff.wait().await;
                }
            }
        }
    }
}

/// Opens a writer of `topic`, reconnecting until the log answers whether it opened.
async fn open(client: &irpc::Client<Protocol>, topic: &str) -> Result<Opened> {
    let mut backoff = Backoff::default();
    loop {
        let request = Open {
            topic: topic.to_owned(),
        };
        match client.bidi_streaming(request, BUFFER, BUFFER).await {
            Ok((payloads, mut answers)) => match answers.recv().await {
                Ok(Some(Answer::Opened)) => return Ok(Opened { payloads, answers }),
                Ok(Some(Answer::Refused(reason))) => return Err(Error::Refused { reason }),
                Ok(Some(Answer::Appended(offset))) => {
                    return Err(Error::Protocol {
                        expected: "whether the writer opened",
                        found: format!("an offset, {offset}"),
                    });
                }
                Ok(None) | Err(_) => debug!(topic, "the log closed the writer before answering"),
            },
            Err(error) => debug!(topic, %error, "opening a writer"),
        }
        backoff.wait().await;
    }
}

/// What following a topic yields.
#[derive(Debug)]
enum Event {
    /// A stored record.
    Record(Record<Vec<u8>>),
    /// Every record stored when the latest subscription opened has been yielded.
    CaughtUp,
    /// The log was wiped: the records that follow are the new log's, from its first offset.
    Wiped,
}

/// A subscription to one topic across reconnects: the log it follows, the offset it resumes
/// from, and the stream of the log's items while one is open.
#[derive(Debug)]
struct Subscription {
    client: irpc::Client<Protocol>,
    topic: String,
    from: Offset,
    log: Option<u128>,
    items: Option<mpsc::Receiver<Item>>,
    backoff: Backoff,
}

impl Subscription {
    /// Returns the subscription to `topic` from `from`, which subscribes on its first receive.
    fn new(client: irpc::Client<Protocol>, topic: &str, from: Offset) -> Self {
        Subscription {
            client,
            topic: topic.to_owned(),
            from,
            log: None,
            items: None,
            backoff: Backoff::default(),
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
                    topic: self.topic.clone(),
                    from: self.from,
                    log: self.log,
                };
                match self.client.server_streaming(request, BUFFER).await {
                    Ok(items) => self.items.insert(items),
                    Err(error) => {
                        debug!(topic = %self.topic, %error, "subscribing");
                        self.backoff.wait().await;
                        continue;
                    }
                }
            };
            match items.recv().await {
                Ok(Some(Item::Opened(id))) => {
                    self.log = Some(id);
                    self.backoff = Backoff::default();
                }
                Ok(Some(Item::Wiped(id))) => {
                    self.log = Some(id);
                    self.from = Offset::default();
                    self.backoff = Backoff::default();
                    return Ok(Event::Wiped);
                }
                Ok(Some(Item::Record(record))) => {
                    self.from = record.offset.next();
                    return Ok(Event::Record(record));
                }
                Ok(Some(Item::CaughtUp)) => return Ok(Event::CaughtUp),
                Ok(Some(Item::Refused(reason))) => return Err(Error::Refused { reason }),
                Ok(None) | Err(_) => {
                    debug!(topic = %self.topic, "the subscription's stream ended");
                    self.items = None;
                    self.backoff.wait().await;
                }
            }
        }
    }

    /// Folds the records up to the next catch-up marker, each as `decode` reads it, into a fresh
    /// `S`, which a wipe starts again from `S::default()`.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the log refuses the subscription, and whatever `decode` refuses.
    async fn history<R, S>(&mut self, decode: Decode<R>) -> Result<S>
    where
        S: Default + Extend<R>,
    {
        let mut folded = S::default();
        loop {
            match self.recv().await? {
                Event::Record(record) => folded.extend(decode(record)?),
                Event::CaughtUp => return Ok(folded),
                Event::Wiped => folded = S::default(),
            }
        }
    }

    /// Returns the subscription's records, each as `decode` reads it, ending with the first error:
    /// a refusal, a record `decode` refuses, or [`Error::Wiped`].
    fn into_stream<R: Send + 'static>(
        self,
        decode: Decode<R>,
    ) -> impl Stream<Item = Result<R>> + Send + 'static {
        stream::unfold(Some(self), move |subscription| async move {
            let mut subscription = subscription?;
            let record = loop {
                match subscription.recv().await {
                    Ok(Event::Record(record)) => match decode(record) {
                        Ok(Some(record)) => break Ok(record),
                        Ok(None) => {}
                        Err(error) => break Err(error),
                    },
                    Ok(Event::CaughtUp) => {}
                    Ok(Event::Wiped) => break Err(Error::Wiped),
                    Err(error) => break Err(error),
                }
            };
            let subscription = record.is_ok().then_some(subscription);
            Some((record, subscription))
        })
    }
}

/// Reads a stored record as a reader takes it: `None` skips the record.
type Decode<R> = fn(Record<Vec<u8>>) -> Result<Option<R>>;

/// Extends `sender`'s value with each live record, and replaces it with the new log's history
/// once the log was wiped, until an error, which it returns.
async fn extend<T, S>(
    subscription: &mut Subscription,
    sender: &watch::Sender<S>,
) -> Result<Infallible>
where
    T: Payload,
    S: Default + Extend<Record<T>>,
{
    loop {
        match subscription.recv().await? {
            Event::Record(record) => {
                if let Some(record) = decode::<T>(record)? {
                    sender.send_modify(|folded| folded.extend(iter::once(record)));
                }
            }
            Event::CaughtUp => {}
            Event::Wiped => {
                sender.send_replace(subscription.history(decode::<T>).await?);
            }
        }
    }
}

/// Decodes `record`'s payload as `T`, or returns `None` and logs the record at `warn` when it is
/// a newer version of `T`'s format than this build reads.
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
            warn!(topic = T::TOPIC, %offset, error = %source, "skipping a record of a newer version");
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Returns `record` as the log stores it.
fn stored(record: Record<Vec<u8>>) -> Result<Option<Record<Vec<u8>>>> {
    Ok(Some(record))
}

/// The wait before a reconnect: from [`BACKOFF`], doubling up to [`BACKOFF_MAX`].
#[derive(Debug)]
struct Backoff(Duration);

impl Default for Backoff {
    fn default() -> Self {
        Backoff(BACKOFF)
    }
}

impl Backoff {
    /// Waits, and doubles the next wait.
    async fn wait(&mut self) {
        tokio::time::sleep(self.0).await;
        self.0 = self.0.saturating_mul(2).min(BACKOFF_MAX);
    }
}
