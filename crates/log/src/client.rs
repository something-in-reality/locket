//! [`Log`]: a log service's client, reached over iroh. A [`Writer`] appends to one topic, a
//! subscription yields one topic's records, and a fold keeps a value of one topic current.
//!
//! The client reconnects on its own: a writer reopens and is authorized again, a subscription
//! resumes after the last record it yielded, and both wait between attempts, doubling the wait.

use std::iter;
use std::marker::PhantomData;
use std::pin::pin;
use std::time::Duration;

use futures_util::{Stream, StreamExt as _, future};
use identity::EndpointId;
use iroh::Endpoint;
use irpc::channel::mpsc;
use tokio::sync::{Mutex, oneshot, watch};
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
    client: irpc::Client<Protocol>,
}

impl Log {
    /// Returns the client of the log service at `log`, dialled with `endpoint`.
    #[must_use]
    pub fn new(endpoint: Endpoint, log: EndpointId) -> Log {
        Log {
            client: irpc_iroh::client(endpoint, log, ALPN),
        }
    }

    /// Opens a writer of `T`'s topic, which the log authorizes once, as it opens.
    ///
    /// The client reconnects until the log answers.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the log refuses the writer: this endpoint is outside the topic's
    /// writers or the log's members.
    pub async fn writer<T: Payload>(&self) -> Result<Writer<T>> {
        let opened = open(&self.client, T::TOPIC).await?;
        Ok(Writer {
            client: self.client.clone(),
            opened: Mutex::new(Some(opened)),
            payload: PhantomData,
        })
    }

    /// Returns `T`'s topic from `from`: every record already stored, then each live record as it
    /// is stored.
    ///
    /// The stream resumes after its last record across reconnects. It ends after an error: the log
    /// refusing the subscription, a payload failing to decode, or [`Error::Wiped`] when the log was
    /// wiped.
    pub fn subscribe<T: Payload>(
        &self,
        from: Offset,
    ) -> impl Stream<Item = Result<Record<T>>> + Send + 'static {
        follow(self.client.clone(), T::TOPIC, from)
            .filter_map(|event| {
                future::ready(match event {
                    Ok(Event::Record(record)) => Some(record.decode::<T>()),
                    Ok(Event::CaughtUp) => None,
                    Ok(Event::Wiped) => Some(Err(Error::Wiped)),
                    Err(error) => Some(Err(error)),
                })
            })
            .scan(false, |ended, item| {
                let yielded = (!*ended).then(|| {
                    *ended = item.is_err();
                    item
                });
                future::ready(yielded)
            })
    }

    /// Folds `T`'s topic into an `S`, from its first record, and returns the folded value, which
    /// live records then extend.
    ///
    /// The returned receiver holds only complete values: it exists once every record already
    /// stored is folded. When the log was wiped, the topic is folded again from `S::default()` and
    /// replaces the value once complete. The fold runs until every receiver is dropped.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the log refuses the subscription, and [`Error::Payload`] when a
    /// stored record fails to decode as `T`.
    ///
    /// # Panics
    ///
    /// Panics when the fold's task panics.
    pub async fn fold<T, S>(&self) -> Result<watch::Receiver<S>>
    where
        T: Payload,
        S: Default + Extend<Record<T>> + Send + Sync + 'static,
    {
        let (ready, folded) = oneshot::channel();
        let events = follow(self.client.clone(), T::TOPIC, Offset::ZERO);
        tokio::spawn(fold(events, ready));
        folded
            .await
            .expect("a fold reports whether its history folded")
    }
}

/// A writer of `T`'s topic: the capability to append, which the log authorized when it opened.
#[derive(Debug)]
pub struct Writer<T> {
    client: irpc::Client<Protocol>,
    opened: Mutex<Option<Opened>>,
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
    /// at least once.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the log refuses the writer as it reopens, or refuses to store the
    /// payload.
    pub async fn append(&self, payload: &T) -> Result<Offset> {
        let bytes = payload.encode();
        let mut opened = self.opened.lock().await;
        let mut backoff = Backoff::default();
        loop {
            let Opened { payloads, answers } = match opened.as_mut() {
                Some(open) => open,
                None => opened.insert(open(&self.client, T::TOPIC).await?),
            };
            let answer = match payloads.send(bytes.clone()).await {
                Ok(()) => answers.recv().await.ok().flatten(),
                Err(_) => None,
            };
            match answer {
                Some(Answer::Appended(offset)) => return Ok(offset),
                Some(Answer::Refused(reason)) => return Err(Error::Refused { reason }),
                Some(Answer::Opened) => {
                    return Err(Error::Protocol {
                        expected: "the offset of the payload appended",
                        found: "a second opening".to_owned(),
                    });
                }
                None => {
                    debug!(
                        topic = T::TOPIC,
                        "the writer's connection ended; reopening it"
                    );
                    *opened = None;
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

/// Follows `topic` from `from` on a task of its own, resubscribing after the last record across
/// reconnects. The task ends when the stream is dropped, or after the log refuses.
fn follow(
    client: irpc::Client<Protocol>,
    topic: &'static str,
    from: Offset,
) -> impl Stream<Item = Result<Event>> + Send + 'static {
    let (events, mut received) = tokio::sync::mpsc::channel(BUFFER);
    tokio::spawn(following(client, topic, from, events));
    futures_util::stream::poll_fn(move |context| received.poll_recv(context))
}

/// Sends `topic`'s events from `from` to `events`, across reconnects.
async fn following(
    client: irpc::Client<Protocol>,
    topic: &'static str,
    mut from: Offset,
    events: tokio::sync::mpsc::Sender<Result<Event>>,
) {
    let mut log = None;
    let mut backoff = Backoff::default();
    loop {
        let request = Subscribe {
            topic: topic.to_owned(),
            from,
            log,
        };
        match client.server_streaming(request, BUFFER).await {
            Ok(mut items) => loop {
                let item = tokio::select! {
                    () = events.closed() => return,
                    item = items.recv() => item,
                };
                let event = match item {
                    Ok(Some(Item::Opened(id))) => {
                        log = Some(id);
                        backoff = Backoff::default();
                        continue;
                    }
                    Ok(Some(Item::Wiped(id))) => {
                        log = Some(id);
                        from = Offset::ZERO;
                        Ok(Event::Wiped)
                    }
                    Ok(Some(Item::Record(record))) => {
                        from = record.offset.next();
                        Ok(Event::Record(record))
                    }
                    Ok(Some(Item::CaughtUp)) => Ok(Event::CaughtUp),
                    Ok(Some(Item::Refused(reason))) => {
                        events.send(Err(Error::Refused { reason })).await.ok();
                        return;
                    }
                    Ok(None) => break,
                    Err(error) => {
                        debug!(topic, %error, "the subscription's connection ended");
                        break;
                    }
                };
                if events.send(event).await.is_err() {
                    return;
                }
            },
            Err(error) => debug!(topic, %error, "subscribing"),
        }
        if events.is_closed() {
            return;
        }
        backoff.wait().await;
    }
}

/// Folds `events` into an `S`, and reports the receiver to `ready` once the history is folded.
async fn fold<T, S>(
    events: impl Stream<Item = Result<Event>>,
    ready: oneshot::Sender<Result<watch::Receiver<S>>>,
) where
    T: Payload,
    S: Default + Extend<Record<T>> + Send + Sync + 'static,
{
    let mut events = pin!(events);
    let mut ready = Some(ready);
    let mut sender: Option<watch::Sender<S>> = None;
    let mut history = Some(S::default());
    loop {
        let event = match &sender {
            Some(sender) => tokio::select! {
                () = sender.closed() => return,
                event = events.next() => event,
            },
            None => events.next().await,
        };
        let Some(event) = event else { return };
        let record = match event {
            Ok(Event::Record(record)) => record.decode::<T>(),
            Ok(Event::CaughtUp) => {
                if let Some(folded) = history.take() {
                    if let Some(sender) = &sender {
                        sender.send_replace(folded);
                    } else {
                        let (folding, receiver) = watch::channel(folded);
                        sender = Some(folding);
                        if let Some(ready) = ready.take() {
                            ready.send(Ok(receiver)).ok();
                        }
                    }
                }
                continue;
            }
            Ok(Event::Wiped) => {
                history = Some(S::default());
                continue;
            }
            Err(error) => Err(error),
        };
        match record {
            Ok(record) => {
                if let Some(history) = &mut history {
                    history.extend(iter::once(record));
                } else if let Some(sender) = &sender {
                    sender.send_modify(|folded| folded.extend(iter::once(record)));
                }
            }
            Err(error) => {
                if let Some(ready) = ready.take() {
                    ready.send(Err(error)).ok();
                } else {
                    warn!(topic = T::TOPIC, %error, "the fold ends");
                }
                return;
            }
        }
    }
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
