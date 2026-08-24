//! The client: one connection to the broker, loopback on a log host and the
//! same wire over the mesh anywhere else. It carries the write path, which
//! answers with the position the broker assigned, and the two reads a
//! [`Fold`](crate::Fold) is built from: the bounded drain and the tail that
//! continues it.

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Add;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use crate::error::{Error, Result};
use async_stream::stream;
use futures_util::Stream;
use iggy::prelude::*;
use prost::{Message as _, Name as _};
use protocol::{Payload, Topic, content_type, message_name};
use zeroize::Zeroizing;

use crate::mesh;

/// The broker's loopback address, from the one copy the broker's own unit
/// renders as `IGGY_TCP_ADDRESS` (`protocol/machine.json`).
pub const LOCAL: &str = protocol::Machine::declared().log;

/// The log's mesh protocol: the broker's wire, one bidi stream per client
/// connection.
pub const ALPN: &[u8] = b"belmont/log/0";

/// One stream namespaces the cluster.
pub const STREAM: &str = "log";

/// The partition every write names and every read polls.
const PARTITION_ID: u32 = 0;

/// The configuration a topic is created with and held to.
///
/// One partition, so a topic is one totally ordered sequence and an offset
/// means the same to every reader. Nothing expires and nothing is bounded:
/// the object sweep marks from a full replay of `event` and `path-info`, so a
/// topic the broker trims deletes blobs the cluster is still using.
const CONFIGURATION: Configuration = Configuration {
    partitions: 1,
    expiry: IggyExpiry::NeverExpire,
    max_size: MaxTopicSize::Unlimited,
    compression: CompressionAlgorithm::None,
};

/// A topic's shape and retention: the values [`Log::ensure`] creates a topic
/// with, and the values it reads back off one that already exists.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Configuration {
    /// How many partitions the topic is split across.
    partitions: u32,
    /// When the broker drops a record.
    expiry: IggyExpiry,
    /// How large the topic may grow before the broker drops records.
    max_size: MaxTopicSize,
    /// What the broker compresses a segment with.
    compression: CompressionAlgorithm,
}

impl From<&TopicDetails> for Configuration {
    fn from(details: &TopicDetails) -> Self {
        Configuration {
            partitions: details.partitions_count,
            expiry: details.message_expiry,
            max_size: details.max_topic_size,
            compression: details.compression_algorithm,
        }
    }
}

impl fmt::Display for Configuration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Configuration {
            partitions,
            expiry,
            max_size,
            compression,
        } = self;
        write!(
            f,
            "{partitions} partitions, expiry {expiry}, max size {max_size}, \
             compression {compression}"
        )
    }
}

/// How many records a poll draws, and how long a drained consumer waits
/// before polling again.
const BATCH: u32 = 1000;
const POLL_INTERVAL: Duration = Duration::from_millis(200);

const CONTENT_TYPE: &str = "content-type";

/// A dead loopback broker costs this much at open, not a hang.
///
/// The socket beside this process carries no deadline of its own, so the open
/// is bounded here.
///
/// The mesh open carries the transport's own dial deadline and composes that
/// instead.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// What the outer bound leaves above the mesh transport's whole reconnect.
///
/// Room for a reconnect that runs to its own last deadline to answer here,
/// rather than be cut into a timeout of this bound's.
const RECONNECT_MARGIN: Duration = Duration::from_secs(30);

/// Every exchange past the open is bounded end to end.
///
/// The value is the mesh transport's whole reconnect budget
/// ([`mesh::RECONNECT`]: the failed exchange at 30s, the re-dial at 10s and the
/// retry at 30s, 70s in all) plus [`RECONNECT_MARGIN`], so on the mesh the
/// inner deadlines fire and reconnect first and this one catches the transport
/// with no deadline of its own: the loopback broker, whose hang would otherwise
/// hold a publish or a replay indefinitely.
const EXCHANGE: Duration =
    Duration::from_secs(mesh::RECONNECT.as_secs() + RECONNECT_MARGIN.as_secs());

/// How long a poll may go unanswered before the tail says so.
///
/// Far enough below [`EXCHANGE`] that a reader hears about an outage while it
/// is happening rather than when the whole bound is spent.
const SLOW: Duration = Duration::from_secs(5);

/// What is left of [`EXCHANGE`] once [`SLOW`] has been spent: reporting an
/// outage costs the poll waiting it out nothing.
const REMAINING: Duration = Duration::from_secs(EXCHANGE.as_secs() - SLOW.as_secs());

/// Bounds one exchange by [`EXCHANGE`], keeping the broker's error type so a
/// caller can still read the benign statuses.
///
/// A deadline reads as the transport failing, which for the caller it has.
async fn deadline<T>(exchange: impl Future<Output = Result<T, IggyError>>) -> Result<T, IggyError> {
    let Ok(answer) = tokio::time::timeout(EXCHANGE, exchange).await else {
        tracing::warn!("the log did not answer an exchange within {EXCHANGE:?}");
        return Err(IggyError::Disconnected);
    };
    answer
}

/// Awaits one of a tail's polls, reporting a log that has stopped answering at
/// [`SLOW`] and giving up at [`EXCHANGE`].
///
/// The transport reconnects underneath a poll rather than answering it, so a
/// poll still outstanding is the whole of what belmont observes of an outage:
/// without a report here a log that went away is a hundred silent seconds.
async fn answered<T>(topic: Topic, poll: impl Future<Output = T>) -> Option<T> {
    tokio::pin!(poll);
    if let Ok(answer) = tokio::time::timeout(SLOW, &mut poll).await {
        return Some(answer);
    }
    tracing::warn!(topic = %topic, "the log has not answered a poll within {SLOW:?}");
    if let Ok(answer) = tokio::time::timeout(REMAINING, poll).await {
        return Some(answer);
    }
    tracing::warn!(topic = %topic, "the log stopped answering within {EXCHANGE:?}, ending the tail");
    None
}

/// Publication time: when the broker took a record, μs since the epoch.
///
/// The quantity `iggy_common::IggyTimestamp` names on the wire, kept in
/// belmont's own type so a fold compares publication time against publication
/// time and a duration can never stand where an instant belongs.
///
/// Every value of it comes from the broker. A host's own clock cannot produce
/// one, so no comparison here crosses two clocks: a wait is measured on the
/// reader's monotonic clock instead ([`Latest::elapsed`](crate::Latest::elapsed)).
///
/// The default is the epoch, which is the identity a fold accumulates the
/// newest publication time it has observed from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Published(u64);

impl Published {
    /// Returns the reading `micros` is: μs since the epoch, the unit the
    /// broker stamps a record with.
    #[must_use]
    pub const fn micros(micros: u64) -> Self {
        Published(micros)
    }
}

/// Returns the instant `wait` past this one.
///
/// Saturating: the microsecond epoch runs past the year half-a-million, so a
/// wait that overflows it is one no caller can outlast either way.
impl Add<Duration> for Published {
    type Output = Published;

    fn add(self, wait: Duration) -> Published {
        Published(
            self.0
                .saturating_add(u64::try_from(wait.as_micros()).unwrap_or(u64::MAX)),
        )
    }
}

/// An appended record: the broker's envelope, generic over its payload.
///
/// The broker assigns `offset` and `published`; a consumer is a position in
/// this sequence. A fold keeps the envelope whole, so a state that compares
/// publication time reads it here rather than copying it into a payload.
///
/// `Record<()>` is the envelope alone, the parts as `http::Response` means
/// them, which [`into_parts`](Record::into_parts) hands a handler before it
/// destructures the payload, and [`from_parts`](Record::from_parts) puts back
/// around a value derived from that payload. The envelope comes from a record
/// the log handed over and from nowhere else, so every position a fold reads
/// is one the broker assigned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record<P> {
    /// The record's position in its topic, assigned by the broker.
    pub offset: u64,
    /// The record's publication time, which a fold may compare against
    /// another record's.
    pub published: Published,
    /// The record's body.
    pub payload: P,
}

impl<P> Record<P> {
    /// Splits the record into its envelope and its payload.
    pub fn into_parts(self) -> (Record<()>, P) {
        let Record {
            offset,
            published,
            payload,
        } = self;
        (
            Record {
                offset,
                published,
                payload: (),
            },
            payload,
        )
    }

    /// Returns `payload` at `envelope`'s position and time: a value derived
    /// from a record folds where the record does.
    pub fn from_parts(envelope: Record<()>, payload: P) -> Self {
        Record {
            offset: envelope.offset,
            published: envelope.published,
            payload,
        }
    }
}

/// A record's body as the broker returns it: the encoded message, and the
/// media type naming what it carries.
///
/// [`Record::parse`] consumes both, so a parsed record carries neither the
/// media type its type parameter already names nor the topic that message
/// binds.
#[derive(Clone, Debug)]
pub(crate) struct Encoded {
    /// The media type naming the message the bytes carry.
    pub(crate) content_type: Option<String>,
    /// The encoded message.
    pub(crate) bytes: Vec<u8>,
}

impl Record<Encoded> {
    /// Returns this record with its payload decoded and parsed as an `M`.
    ///
    /// The content type must name `M`'s wire form. With one message type per
    /// topic a foreign content type is an anomaly rather than a routing miss,
    /// so it refuses rather than skipping.
    ///
    /// The decode answers the generated view of the bytes and
    /// [`Payload::parse`] answers the message, so a caller holds a value whose
    /// every field has been read.
    pub(crate) fn parse<M: Payload>(self) -> Result<Record<M>> {
        let (envelope, encoded) = self.into_parts();
        if !encoded
            .content_type
            .as_deref()
            .and_then(message_name)
            .is_some_and(names::<M::Wire>)
        {
            let found = match encoded.content_type.as_deref() {
                Some(content_type) => format!("`{content_type}`"),
                None => "none".into(),
            };
            return Err(Error::record(format!(
                "expected `{}` on `{}`, found {found} at offset {}",
                M::Wire::full_name(),
                M::TOPIC,
                envelope.offset
            )));
        }
        let wire = M::Wire::decode(encoded.bytes.as_slice())?;
        Ok(Record::from_parts(envelope, M::parse(wire)?))
    }
}

/// Returns whether `name` is `M`'s message name: [`protocol::content_type`]
/// read backwards without allocating.
///
/// prost's `Name` carries the package and the name as consts, and only
/// `full_name` builds a `String`.
pub(crate) fn names<M: prost::Name>(name: &str) -> bool {
    name.strip_suffix(M::NAME)
        .and_then(|rest| rest.strip_suffix('.'))
        .is_some_and(|package| package == M::PACKAGE)
}

/// A handle to the log: one connection, loopback or mesh, behind one API.
///
/// One handle is one connection, and the connection serialises every exchange
/// on it: concurrent users, such as a fold's tail beside a publish, each open
/// one of their own. The handle is not `Clone`, so a second user is a second
/// [`open`](Log::open) and a tail that queues behind a publish has no spelling.
///
/// The drop shuts the client down. Connections are dialed at the moment of
/// use, a sweep's mark or a follow loop's round, and the loopback client parks
/// a heartbeat task that only a shutdown ends, so a handle that merely fell out
/// of scope must still release its socket and task.
pub struct Log {
    client: Arc<dyn Client>,
    /// Held for its drop alone.
    _shutdown: Shutdown,
}

/// Prints the type alone: the connection is interior.
impl fmt::Debug for Log {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Log").finish_non_exhaustive()
    }
}

/// The shutdown a dropped connection must perform, spawned because drop sites
/// sit inside the runtime whose task just ended.
///
/// Outside any runtime, in a process already exiting, the operating system
/// collects the socket.
struct Shutdown {
    client: Arc<dyn Client>,
}

impl Drop for Shutdown {
    fn drop(&mut self) {
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let client = self.client.clone();
            runtime.spawn(async move {
                client.shutdown().await.ok();
            });
        }
    }
}

/// The broker's account.
///
/// The log host's credential unit generates it at start, writes it to a
/// root-owned tmpfs environment file, and the broker, the daemon beside it and
/// [`crate::Bridge`] read it from there. It is unit-local: nothing off that
/// host ever holds it.
#[derive(Clone)]
pub struct Account {
    /// The broker user every login presents.
    pub(crate) user: String,
    /// That user's password, as the environment file carries it.
    pub(crate) credential: Zeroizing<String>,
}

/// The user and a redacted credential.
///
/// `Zeroizing` forwards `Debug` to the string it holds, so a derived one would
/// print the broker's root password into every `tracing::debug!(?account)`.
impl fmt::Debug for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Account {
            user,
            credential: _,
        } = self;
        f.debug_struct("Account")
            .field("user", user)
            .field("credential", &format_args!(".."))
            .finish()
    }
}

impl Account {
    /// Returns the account `user` logs in with under `credential`.
    pub fn new(user: impl Into<String>, credential: impl Into<String>) -> Self {
        Account {
            user: user.into(),
            credential: Zeroizing::new(credential.into()),
        }
    }

    /// Returns the account the log host's units share, from the environment
    /// file the credential unit wrote.
    ///
    /// The variable names are the broker's own, from the one copy the unit
    /// that writes the file renders (`protocol/machine.json`).
    ///
    /// # Errors
    ///
    /// [`Error::Env`] when one of the variables is unset.
    pub fn from_env() -> Result<Self> {
        let read = |name: &'static str| -> Result<String> {
            std::env::var(name).map_err(|_| Error::Env { name })
        };
        let machine = protocol::Machine::declared();
        Ok(Account::new(
            read(machine.broker_user)?,
            read(machine.broker_credential)?,
        ))
    }
}

/// Which transport reaches the broker.
///
/// On a log host that is the socket it binds ([`LOCAL`]), under the account
/// that host's units share; anywhere else it is the same wire on [`ALPN`], one
/// bidi stream from this host's endpoint to the log host's address.
#[derive(Debug)]
pub enum At {
    /// The broker's own socket on this host, under the account its units
    /// share.
    Local(String, Account),
    /// The log host's mesh address, dialed from this host's endpoint.
    Mesh(iroh::Endpoint, iroh::EndpointAddr),
}

impl Log {
    /// Opens the connection `at` names: the way in.
    ///
    /// On loopback the broker's unit-local account is presented; across the
    /// mesh nothing is, because the connection is the credential: possession
    /// of an endpoint key the lock lists is what the log host's endpoint
    /// admits, and the front behind it logs the carried stream in.
    ///
    /// # Errors
    ///
    /// [`Error::Broker`](crate::Error::Broker) when the broker does not
    /// answer, or the log host does not.
    pub async fn open(at: At) -> Result<Self> {
        let client: Arc<dyn Client> = match at {
            At::Local(addr, account) => {
                let client: Arc<dyn Client> =
                    Arc::new(IggyClient::from_connection_string(&format!(
                        "iggy://{}:{}@{addr}",
                        account.user,
                        account.credential.as_str()
                    ))?);
                tokio::time::timeout(CONNECT_TIMEOUT, client.connect())
                    .await
                    .map_err(|_| IggyError::Disconnected)??;
                client
            }
            At::Mesh(endpoint, addr) => {
                let client: Arc<dyn Client> = Arc::new(mesh::MeshClient::new(endpoint, addr));
                // The dial and the login behind it are deadlined inside the
                // transport, and a first-contact relay dial spends the whole
                // of them; a bound here would only collapse the two to its
                // own and cut a dial that was still going to arrive.
                client.connect().await?;
                client
            }
        };
        Ok(Self::with(client))
    }

    /// Returns the handle `client` is reached through.
    fn with(client: Arc<dyn Client>) -> Self {
        Self {
            client: client.clone(),
            _shutdown: Shutdown { client },
        }
    }

    /// Appends a message to the topic its type binds: the write path.
    ///
    /// The topic is created on first use, and the append is one exchange that
    /// answers with nothing.
    ///
    /// A publisher's guard against acting twice on its own write is its own
    /// fold reading the record back: a record published and not yet folded is
    /// published again, and the fold reduces the duplicates to the one state
    /// they carry. Read-your-writes is the log pass's to design.
    ///
    /// # Errors
    ///
    /// [`Error::Broker`](crate::Error::Broker) when the append does not
    /// answer.
    pub async fn publish<M: Payload>(&self, message: &M) -> Result<()> {
        self.publish_all([message]).await
    }

    /// Appends every message to the topic their type binds, as one exchange.
    ///
    /// This is what a closure's thousands of records are published through, and
    /// what every writer with nothing to wait for uses. A batch occupies a
    /// range of the topic rather than a position, so no watermark is answered
    /// here and the append is one exchange.
    ///
    /// An empty batch appends nothing and creates no topic.
    ///
    /// # Errors
    ///
    /// [`Error::Broker`](crate::Error::Broker) when the append does not
    /// answer.
    pub async fn publish_all<'a, M: Payload + 'a>(
        &self,
        messages: impl IntoIterator<Item = &'a M>,
    ) -> Result<()> {
        let content_type = content_type::<M>();
        let mut batch = messages
            .into_iter()
            .map(|message| envelope(M::Wire::from(message).encode_to_vec(), &content_type))
            .collect::<Result<Vec<_>>>()?;
        if batch.is_empty() {
            return Ok(());
        }
        self.ensure(M::TOPIC).await?;
        deadline(self.client.send_messages(
            &Identifier::named(STREAM)?,
            &Identifier::named(M::TOPIC.as_str())?,
            &Partitioning::partition_id(PARTITION_ID),
            &mut batch,
        ))
        .await?;
        Ok(())
    }

    /// Creates the cluster's one stream on first use.
    ///
    /// Losing the creation race to another writer is success: the stream
    /// exists.
    async fn stream(&self) -> Result<()> {
        let named = Identifier::named(STREAM)?;
        if deadline(self.client.get_stream(&named)).await?.is_some() {
            return Ok(());
        }
        match deadline(self.client.create_stream(STREAM)).await {
            Ok(_) | Err(IggyError::StreamNameAlreadyExists(_)) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Creates the stream and `topic` on first use, and holds a topic that
    /// already exists to [`CONFIGURATION`].
    ///
    /// Losing the creation race to another writer is success: the topic
    /// exists.
    ///
    /// Existence is the broker's, asked at every publish: a handle that
    /// remembered it would answer for a topic the broker no longer holds.
    ///
    /// # Errors
    ///
    /// [`Error::Topic`] when the broker holds `topic` under another
    /// configuration.
    async fn ensure(&self, topic: Topic) -> Result<()> {
        self.stream().await?;
        let stream_id = Identifier::named(STREAM)?;
        match deadline(
            self.client
                .get_topic(&stream_id, &Identifier::named(topic.as_str())?),
        )
        .await?
        {
            Some(held) => {
                let held = Configuration::from(&held);
                if held != CONFIGURATION {
                    return Err(Error::Topic {
                        topic,
                        expected: CONFIGURATION.to_string(),
                        found: held.to_string(),
                    });
                }
            }
            None => match deadline(self.client.create_topic(
                &stream_id,
                topic.as_str(),
                CONFIGURATION.partitions,
                CONFIGURATION.compression,
                None,
                CONFIGURATION.expiry,
                CONFIGURATION.max_size,
            ))
            .await
            {
                Ok(_) | Err(IggyError::TopicNameAlreadyExists(_, _)) => {}
                Err(e) => return Err(e.into()),
            },
        }
        Ok(())
    }

    /// Reads `topic` from offset `from`, then tails it.
    ///
    /// The untyped seam a [`Fold`](crate::Fold) reads its registered topics
    /// through, since its registrations are erased over their message types.
    ///
    /// `consumer` names this reader at the broker.
    ///
    /// Resilient by design, which the item type states: a topic with no
    /// producer yet, or a transient poll error, reads as "nothing yet". A
    /// reader may start before its producer.
    ///
    /// The stream ends on the two states a poll cannot continue through: a log
    /// that stopped answering, and a log whose head is below this reader.
    /// Either is a follower's cue to tear its round down and replay.
    pub(crate) fn tail(
        &self,
        consumer: &str,
        topic: Topic,
        from: u64,
    ) -> Result<impl Stream<Item = Record<Encoded>>> {
        let stream_id: Identifier = Identifier::named(STREAM)?;
        let topic_id: Identifier = Identifier::named(topic.as_str())?;
        let consumer = Consumer::new(Identifier::named(consumer)?);
        let client = self.client.clone();

        // Hand-rolled because `IggyConsumer` is built over an
        // `IggyRwLock<ClientWrapper>`, and `ClientWrapper` is a closed enum
        // over iggy's own five transports with no custom variant. This client
        // is an `Arc<dyn Client>`, which off a log host is the mesh, so the
        // enum has no spelling for it and the crate's consumer layer is
        // unreachable from here.
        Ok(stream! {
            let mut next = from;
            // Whether the log is answering this tail. One line per transition,
            // so an outage is a line an operator greps for and a poll that
            // keeps failing is not a flood.
            let mut answering = true;
            loop {
                let Some(polled) = answered(topic, client
                    .poll_messages(
                        &stream_id,
                        &topic_id,
                        Some(PARTITION_ID),
                        &consumer,
                        &PollingStrategy::offset(next),
                        BATCH,
                        false,
                    ))
                    .await
                else {
                    return;
                };
                match polled {
                    Ok(polled) => {
                        if !answering {
                            answering = true;
                            tracing::info!(topic = %topic, "the log is answering this reader again");
                        }
                        if polled.messages.is_empty() {
                            // Every poll carries the topic's head whether or
                            // not it carries records, so a head below this
                            // reader is a log that rewound: a broker restarted
                            // on records it never wrote down, or a topic
                            // wiped and produced to afresh. The offsets this
                            // reader holds name records the log does not, so
                            // the tail ends and the round replays from zero
                            // against what the log now holds. An empty topic
                            // reports head zero, which is why a reader that
                            // has read nothing waits rather than ending.
                            if next > 0 && polled.current_offset + 1 < next {
                                tracing::warn!(topic = %topic, head = polled.current_offset, at = next,
                                    "the log rewound below this reader; ending the tail");
                                return;
                            }
                            tokio::time::sleep(POLL_INTERVAL).await;
                        } else {
                            for m in polled.messages {
                                next = m.header.offset + 1;
                                yield record(&m);
                            }
                        }
                    }
                    Err(e) => {
                        if answering {
                            answering = false;
                            tracing::warn!(topic = %topic, error = &e as &dyn std::error::Error,
                                "the log did not answer a poll; the tail keeps polling");
                        } else {
                            tracing::debug!(topic = %topic, error = &e as &dyn std::error::Error, "log not ready");
                        }
                        tokio::time::sleep(POLL_INTERVAL).await;
                    }
                }
            }
        })
    }

    /// Returns every record `topic` holds right now, oldest first, and the
    /// offset that continues it.
    ///
    /// The bounded read a [`Fold`](crate::Fold) replays.
    ///
    /// Fail-safe: only a topic nobody has produced to reads as empty. A read
    /// that failed mid-flight is an error, because handing a caller a
    /// truncated prefix as a complete history is unrecoverable.
    pub(crate) async fn drain(&self, topic: Topic) -> Result<(Vec<Record<Encoded>>, u64)> {
        let stream_id: Identifier = Identifier::named(STREAM)?;
        let topic_id: Identifier = Identifier::named(topic.as_str())?;
        let consumer = Consumer::new(Identifier::named("replay")?);
        let mut out = Vec::new();
        let mut next = 0;
        let mut head = None;
        loop {
            let polled = match deadline(self.client.poll_messages(
                &stream_id,
                &topic_id,
                Some(PARTITION_ID),
                &consumer,
                &PollingStrategy::offset(next),
                BATCH,
                false,
            ))
            .await
            {
                Ok(p) => p,
                Err(e) => {
                    // A topic nobody has produced to reads as empty, and only
                    // while nothing has been read: past the first batch the
                    // topic did exist, so its absence now is a read that
                    // failed mid-flight. Anything else must surface too: a
                    // broker down, or a stream gone mid-read.
                    match deadline(self.client.get_topic(&stream_id, &topic_id)).await {
                        Ok(None) if out.is_empty() => return Ok((out, 0)),
                        _ => {
                            return Err(Error::record(format!("replaying `{topic}`: {e}")));
                        }
                    }
                }
            };
            // The partition's head is returned by every poll; the first one taken is
            // the read's bound. Without it the drain ends at the first empty
            // poll instead, so a producer still appending stretches the read
            // and what it returns is no prefix of the log in particular.
            let head = *head.get_or_insert(polled.current_offset);
            if polled.messages.is_empty() {
                return Ok((out, next));
            }
            for m in polled.messages {
                next = m.header.offset + 1;
                out.push(record(&m));
            }
            if next > head {
                return Ok((out, next));
            }
        }
    }

    /// Returns every record `M`'s topic holds right now, oldest first, parsed
    /// as the message the topic carries.
    ///
    /// The bounded read a test asserts a producer's output with.
    ///
    /// Production readers are folds; [`Fold`](crate::Fold) is the read they
    /// use.
    #[cfg(feature = "fixture")]
    ///
    /// # Errors
    ///
    /// [`Error::Broker`](crate::Error::Broker) when the read does not finish,
    /// and [`Error::Record`](crate::Error::Record) when the topic carries a
    /// record that is not an `M`.
    pub async fn replay<M: Payload>(&self) -> Result<Vec<Record<M>>> {
        self.drain(M::TOPIC)
            .await?
            .0
            .into_iter()
            .map(Record::parse::<M>)
            .collect()
    }
}

/// Returns one message on the broker's wire: the encoded payload, and the
/// header naming the message it carries.
fn envelope(payload: Vec<u8>, content_type: &str) -> Result<IggyMessage> {
    let mut headers = BTreeMap::new();
    headers.insert(
        HeaderKey::from_str(CONTENT_TYPE)?,
        HeaderValue::from_str(content_type)?,
    );
    Ok(IggyMessage::builder()
        .payload(payload.into())
        .user_headers(headers)
        .build()?)
}

/// Returns the broker's message `m` as the record a fold reads.
fn record(m: &IggyMessage) -> Record<Encoded> {
    let mut content_type = None;
    if let Some(map) = m.user_headers_map().ok().flatten() {
        for (key, value) in map {
            // `as_str`, not `to_string`: Display prepends the header kind.
            // The name is matched as a header name is: without regard to case.
            if key
                .as_str()
                .unwrap_or_default()
                .eq_ignore_ascii_case(CONTENT_TYPE)
            {
                content_type = Some(value.as_str().unwrap_or_default().to_owned());
            }
        }
    }
    Record {
        offset: m.header.offset,
        published: Published::micros(m.header.timestamp),
        payload: Encoded {
            content_type,
            bytes: m.payload.to_vec(),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex as SyncMutex;

    use bytes::{BufMut, Bytes, BytesMut};
    use futures_util::StreamExt as _;
    use iggy_common::{
        BinaryClient, BinaryTransport, Client, ClientState, DiagnosticEvent, IggyDuration,
        IggyError, IggyMessage, IggyMessageHeader,
    };
    use prost::Message;
    use protocol::{Event, PathInfo, Status, status::Outcome};

    use super::*;
    use crate::fixture;

    fn switched(endpoint: u8) -> Event {
        Status {
            endpoint: iroh::SecretKey::from_bytes(&[endpoint; 32]).public(),
            digest: protocol::Hash::from([endpoint; 32]),
            outcome: Outcome::Switched,
            detail: String::new(),
        }
        .into()
    }

    // Returns the bytes an `M` is published as.
    fn encoded<M: Payload>(message: &M) -> Vec<u8> {
        M::Wire::from(message).encode_to_vec()
    }

    // Returns a record carrying `bytes` under `content_type`.
    fn record(content_type: Option<String>, bytes: Vec<u8>) -> Record<Encoded> {
        Record {
            offset: 3,
            published: Published::micros(0),
            payload: Encoded {
                content_type,
                bytes,
            },
        }
    }

    #[test]
    fn parsed_record_carries_its_message() {
        let want = switched(1);
        let record = record(Some(content_type::<Event>()), encoded(&want));
        assert_eq!(record.parse::<Event>().unwrap().payload, want);
    }

    #[test]
    fn parameterised_content_type_still_names_its_message() {
        let want = switched(1);
        let record = record(
            Some(format!("{}; charset=utf-8", content_type::<Event>())),
            encoded(&want),
        );
        assert_eq!(record.parse::<Event>().unwrap().payload, want);
    }

    // One type per topic, so a content type naming anything else is an anomaly.
    // The record refuses rather than being skipped, and the refusal names what
    // was expected, where, and at which offset.
    #[test]
    fn foreign_content_type_is_refused_by_name() {
        let err = record(Some("application/json".into()), vec![])
            .parse::<Event>()
            .unwrap_err()
            .to_string();
        assert_eq!(
            err,
            "expected `belmont.v1.Event` on `event`, found `application/json` at offset 3"
        );
        // A content type naming another belmont message is refused too. The
        // reading is lenient about parameters, never about the name.
        assert!(
            record(Some(content_type::<PathInfo>()), vec![])
                .parse::<Event>()
                .is_err()
        );
        // And a record carrying no content type at all, which reads as the
        // absence it is rather than as an empty name.
        let err = record(None, vec![])
            .parse::<Event>()
            .unwrap_err()
            .to_string();
        assert_eq!(
            err,
            "expected `belmont.v1.Event` on `event`, found none at offset 3"
        );
    }

    // `Zeroizing` forwards `Debug` to the string it holds, so a derived `Debug`
    // would carry the broker's root password into every log line that names an
    // account.
    #[test]
    fn accounts_debug_withholds_its_credential() {
        let printed = format!("{:?}", Account::new("iggy", "the-root-password"));
        assert!(printed.contains("iggy"), "{printed}");
        assert!(!printed.contains("the-root-password"), "{printed}");
    }

    // The check costs no allocation: prost carries the package and the name as
    // consts, and only the refusal spells the full name.
    #[test]
    fn message_name_is_read_against_its_package_and_name() {
        assert!(names::<<Event as Payload>::Wire>("belmont.v1.Event"));
        assert!(!names::<<Event as Payload>::Wire>("belmont.v1.PathInfo"));
        assert!(!names::<<Event as Payload>::Wire>("other.v1.Event"));
        assert!(!names::<<Event as Payload>::Wire>("Event"));
    }

    // The bound above the transport clears the transport's own, so no exchange
    // deadline here can cut a reconnect running below it.
    #[test]
    fn outer_bound_clears_the_transports_reconnect_budget() {
        assert!(EXCHANGE > mesh::RECONNECT);
    }

    // The broker reads an all-digit topic name as a numeric id, which would
    // address a different topic than its name. `Topic` is closed and none of
    // its names is all digits, so the collision is unspellable rather than
    // refused.
    #[test]
    fn no_topic_name_reads_as_a_numeric_id() {
        for topic in [Event::TOPIC, PathInfo::TOPIC] {
            assert!(topic.as_str().parse::<u64>().is_err(), "{topic}");
        }
    }

    // A log answering a scripted sequence of raw exchanges.
    //
    // The blanket impls over [`BinaryClient`] supply the command surface, so
    // a script is the whole double, and the only way to stage a poll that
    // fails after a batch was already read.
    #[derive(Debug)]
    struct Scripted {
        answers: SyncMutex<VecDeque<Result<Bytes, IggyError>>>,
        events: (
            async_broadcast::Sender<DiagnosticEvent>,
            async_broadcast::Receiver<DiagnosticEvent>,
        ),
    }

    impl Scripted {
        fn log(answers: impl IntoIterator<Item = Result<Bytes, IggyError>>) -> Log {
            Log::with(Arc::new(Self {
                answers: SyncMutex::new(answers.into_iter().collect()),
                events: async_broadcast::broadcast(1),
            }))
        }
    }

    #[async_trait::async_trait]
    impl BinaryTransport for Scripted {
        async fn get_state(&self) -> ClientState {
            ClientState::Authenticated
        }

        async fn set_state(&self, _state: ClientState) {}

        async fn publish_event(&self, _event: DiagnosticEvent) {}

        async fn send_raw_with_response(
            &self,
            _code: u32,
            _payload: Bytes,
        ) -> Result<Bytes, IggyError> {
            // Past the script, an empty response: the broker reads it as "no
            // such topic", which is what a drain asks after a failed poll.
            self.answers
                .lock()
                .expect("the script")
                .pop_front()
                .unwrap_or_else(|| Ok(Bytes::new()))
        }

        fn get_heartbeat_interval(&self) -> IggyDuration {
            IggyDuration::new_from_secs(5)
        }
    }

    #[async_trait::async_trait]
    impl Client for Scripted {
        async fn connect(&self) -> Result<(), IggyError> {
            Ok(())
        }

        async fn disconnect(&self) -> Result<(), IggyError> {
            Ok(())
        }

        async fn shutdown(&self) -> Result<(), IggyError> {
            Ok(())
        }

        async fn subscribe_events(&self) -> async_broadcast::Receiver<DiagnosticEvent> {
            self.events.1.clone()
        }
    }

    impl BinaryClient for Scripted {}

    // Returns one poll answer on the broker's wire: partition, the
    // partition's head, the count, then the messages, offsets running from
    // `from`.
    fn polled(payloads: &[&[u8]], from: u64, head: u64) -> Bytes {
        let mut out = BytesMut::new();
        out.put_u32_le(PARTITION_ID);
        out.put_u64_le(head);
        out.put_u32_le(u32::try_from(payloads.len()).expect("a scripted batch"));
        for (n, payload) in payloads.iter().enumerate() {
            let payload = Bytes::copy_from_slice(payload);
            let message = IggyMessage {
                header: IggyMessageHeader {
                    offset: from + n as u64,
                    payload_length: u32::try_from(payload.len()).expect("a scripted payload"),
                    ..Default::default()
                },
                payload,
                user_headers: None,
            };
            out.put_slice(&message.to_bytes());
        }
        out.freeze()
    }

    // The unrecoverable move is a read that failed mid-flight handed on as a
    // complete, shorter log.
    #[tokio::test]
    async fn partial_replay_is_an_error_not_an_empty_topic() {
        let log = Scripted::log([
            Ok(polled(&[b"one"], 0, 9)),
            Err(IggyError::Disconnected),
            // The topic lookup that follows: absent.
            Ok(Bytes::new()),
        ]);
        let err = log.drain(PathInfo::TOPIC).await.unwrap_err();
        assert!(err.to_string().contains("replaying `path-info`"), "{err}");
    }

    // A producer still appending cannot stretch a replay past the prefix it
    // began on, and the offset returned continues exactly where it stopped.
    #[tokio::test]
    async fn replay_stops_at_the_head_the_first_poll_reported() {
        let log = Scripted::log([
            Ok(polled(&[b"one", b"two"], 0, 1)),
            // Appended mid-drain, and never asked for.
            Ok(polled(&[b"three"], 2, 2)),
            Ok(polled(&[], 3, 2)),
        ]);
        let (records, next) = log.drain(PathInfo::TOPIC).await.unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records.last().unwrap().offset, 1);
        assert_eq!(next, 2);
    }

    // The case the guard must not break: nothing read at all, and the topic
    // genuinely absent, is still an empty replay continuing at zero.
    #[tokio::test]
    async fn replay_of_an_unproduced_topic_is_empty() {
        let log = Scripted::log([Err(IggyError::Disconnected), Ok(Bytes::new())]);
        let (records, next) = log.drain(PathInfo::TOPIC).await.unwrap();
        assert!(records.is_empty());
        assert_eq!(next, 0);
    }

    async fn scratch(broker: &fixture::Broker) -> Log {
        Log::open(broker.at()).await.unwrap()
    }

    #[tokio::test]
    async fn fold_replays_every_record_in_log_order() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        log.publish_all(&[switched(1), switched(2)]).await.unwrap();

        let seen = crate::Fold::new(Vec::new())
            .on::<Event>(|seen: &mut Vec<Event>, record| seen.push(record.payload))
            .replay(&log)
            .await
            .unwrap();
        assert_eq!(seen, [switched(1), switched(2)]);
    }

    // A batch is one exchange and one record per message, each on its own
    // offset. That is the closure's thousands of records, published as the
    // broker's own API takes them. An empty batch appends nothing and creates
    // no topic.
    #[tokio::test]
    async fn batch_publishes_one_record_per_message() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;

        let none: [&Event; 0] = [];
        log.publish_all(none).await.unwrap();
        let (records, next) = log.drain(Event::TOPIC).await.unwrap();
        assert!(records.is_empty());
        assert_eq!(next, 0);

        let batch = [switched(1), switched(2), switched(3)];
        log.publish_all(&batch).await.unwrap();
        let (records, next) = log.drain(Event::TOPIC).await.unwrap();
        assert_eq!(next, 3);
        assert_eq!(
            records
                .into_iter()
                .map(|record| record.parse::<Event>().unwrap().payload)
                .collect::<Vec<_>>(),
            batch
        );
    }

    // One publish is one record at one offset, in the order the appends were
    // made: the position is the broker's to assign and nothing reads one back.
    #[tokio::test]
    async fn each_publish_appends_one_record_at_the_next_offset() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        for endpoint in [1, 2, 3] {
            log.publish(&switched(endpoint)).await.unwrap();
        }

        let records = log.drain(Event::TOPIC).await.unwrap().0;
        assert_eq!(
            records
                .iter()
                .map(|record| record.offset)
                .collect::<Vec<_>>(),
            [0, 1, 2]
        );
        assert_eq!(
            records
                .into_iter()
                .map(|record| record.parse::<Event>().unwrap().payload)
                .collect::<Vec<_>>(),
            [switched(1), switched(2), switched(3)]
        );
    }

    // A poll carries the topic's head whether or not it carries records, so a
    // reader above that head is one whose offsets name records the log does
    // not hold: a broker restarted on what it never wrote down, or a topic
    // wiped and produced to afresh. The tail ends there, which is what makes
    // the round replay against what the log now holds; a tail that kept
    // polling would wait on an offset that never arrives, forever and
    // silently.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_tail_above_the_logs_head_ends_rather_than_polling_forever() {
        let mut broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        log.publish_all(&[switched(1), switched(2), switched(3)])
            .await
            .unwrap();
        let (records, next) = log.drain(Event::TOPIC).await.unwrap();
        assert_eq!((records.len(), next), (3, 3));

        // The operator's wipe: the same address, and the offsets from zero.
        broker.wipe();
        scratch(&broker)
            .await
            .publish_all([&switched(4)])
            .await
            .unwrap();

        // The handle from before the wipe, as a live fold holds one.
        let tail = log.tail("rewound", Event::TOPIC, next).unwrap();
        tokio::pin!(tail);
        let ended = tokio::time::timeout(Duration::from_secs(30), tail.next())
            .await
            .expect("the tail never ended");
        assert!(
            ended.is_none(),
            "the tail yielded a record from a log that rewound below it"
        );
    }

    // A reader that has read nothing is not above any head: an empty topic
    // reports head zero, which is the same reading a topic holding one record
    // gives, so the tail waits rather than ending.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_tail_on_a_topic_with_no_records_waits() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        let tail = log.tail("waiting", Event::TOPIC, 0).unwrap();
        tokio::pin!(tail);
        assert!(
            tokio::time::timeout(Duration::from_secs(2), tail.next())
                .await
                .is_err(),
            "the tail ended on a topic nobody has produced to"
        );
    }

    // What an acknowledged append means is the broker's durability
    // configuration, which the fixture takes from the cluster's own module
    // (`services/log/nix/default.nix`). Under the shipped defaults a
    // partition is held in memory to a 1024-record, 1.05 MB or 30-second
    // bound, so this kill would lose every record and every reader that had
    // folded them would come back to a log below them.
    #[tokio::test(flavor = "multi_thread")]
    async fn acknowledged_records_survive_an_ungraceful_stop() {
        let mut broker = fixture::Broker::start();
        let published = [switched(1), switched(2), switched(3)];
        scratch(&broker)
            .await
            .publish_all(&published)
            .await
            .unwrap();

        broker.restart();

        let read = scratch(&broker)
            .await
            .replay::<Event>()
            .await
            .unwrap()
            .into_iter()
            .map(|record| record.payload)
            .collect::<Vec<_>>();
        assert_eq!(read, published);
    }

    // A header name is matched as a header name is: without regard to case.
    #[test]
    fn content_type_header_is_read_whatever_its_case() {
        let want = switched(1);
        let mut headers = BTreeMap::new();
        headers.insert(
            HeaderKey::from_str("Content-Type").unwrap(),
            HeaderValue::from_str(&content_type::<Event>()).unwrap(),
        );
        let message = IggyMessage::builder()
            .payload(encoded(&want).into())
            .user_headers(headers)
            .build()
            .unwrap();
        assert_eq!(
            super::record(&message).parse::<Event>().unwrap().payload,
            want
        );
    }

    #[tokio::test]
    async fn published_message_drains_from_the_topic_its_type_binds() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        let published = switched(1);
        log.publish_all([&published]).await.unwrap();

        let (mut records, next) = log.drain(Event::TOPIC).await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(
            records.remove(0).parse::<Event>().unwrap().payload,
            published
        );
        assert_eq!(next, 1);
    }
}
