//! The client: one connection to the broker — loopback on a log host, the
//! same wire over the mesh anywhere else — carrying the write path and the
//! two reads a [`Fold`](crate::Fold) is built from: the bounded drain and
//! the tail that continues it.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_stream::stream;
use futures_util::Stream;
use iggy::prelude::*;
use protocol::{Payload, content_type, message_name};
use tokio::sync::Mutex;
use zeroize::Zeroizing;

use crate::mesh;

/// The broker's loopback address, from the one copy the broker's own unit
/// renders as `IGGY_TCP_ADDRESS` (`protocol/machine.json`).
pub const LOCAL: &str = protocol::sockets::LOG;

/// The log's mesh protocol: the broker's wire, one bidi stream per client
/// connection.
pub const ALPN: &[u8] = b"belmont/log/0";

/// One stream namespaces the cluster; a topic is one ordered sequence on a
/// single partition.
pub const STREAM: &str = "log";
const PARTITION_COUNT: u32 = 1;
const PARTITION_ID: u32 = 0;

/// How many records a poll draws, and how long a drained consumer waits
/// before polling again.
const BATCH: u32 = 1000;
const POLL_INTERVAL: Duration = Duration::from_millis(200);

const CONTENT_TYPE: &str = "content-type";

/// A dead loopback broker costs this much at open, not a hang: the socket
/// beside this process carries no deadline of its own, so the open is
/// bounded here. The mesh open carries the transport's own dial deadline and
/// composes that instead.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// What the outer bound leaves above the mesh transport's whole reconnect —
/// room for a reconnect that runs to its own last deadline to answer here,
/// rather than be cut into a timeout of this bound's.
const RECONNECT_MARGIN: Duration = Duration::from_secs(30);

/// Every exchange past the open is bounded end to end. The value is the mesh
/// transport's whole reconnect budget ([`mesh::RECONNECT`] — the failed
/// exchange at 30s, the re-dial at 10s and the retry at 30s, 70s in all) plus
/// [`RECONNECT_MARGIN`], so on the mesh the inner deadlines fire and reconnect
/// first and this one catches the transport with no deadline of its own: the
/// loopback broker, whose hang would otherwise hold a publish or a replay
/// indefinitely.
const EXCHANGE: Duration =
    Duration::from_secs(mesh::RECONNECT.as_secs() + RECONNECT_MARGIN.as_secs());

/// Bounds one exchange by [`EXCHANGE`], keeping the broker's error type so a
/// caller can still read the benign statuses.
///
/// A deadline reads as the transport failing — which for the caller it has.
async fn deadline<T>(exchange: impl Future<Output = Result<T, IggyError>>) -> Result<T, IggyError> {
    let Ok(answer) = tokio::time::timeout(EXCHANGE, exchange).await else {
        tracing::warn!("the log did not answer an exchange within {EXCHANGE:?}");
        return Err(IggyError::Disconnected);
    };
    answer
}

/// An appended record: the broker's envelope, generic over its payload. The
/// broker assigns `offset` and `timestamp`; a consumer is a position in this
/// sequence.
#[derive(Clone, Debug)]
pub struct Record<P = Vec<u8>> {
    /// The topic the record was appended to.
    pub topic: String,
    /// The record's position in its topic, assigned by the broker.
    pub offset: u64,
    /// Publication time, μs — fact time, which a fold may compare against
    /// fact time.
    pub timestamp: u64,
    /// The media type naming the message the payload carries.
    pub content_type: Option<String>,
    /// The record's body.
    pub payload: P,
}

impl Record {
    /// Returns this record with its payload parsed as an `M`.
    ///
    /// The content type must name `M`. With one message type per topic a
    /// foreign content type is an anomaly rather than a routing miss, so it
    /// refuses rather than skipping.
    pub fn parse<M: Payload>(self) -> Result<Record<M>> {
        if !self
            .content_type
            .as_deref()
            .and_then(message_name)
            .is_some_and(names::<M>)
        {
            let found = match self.content_type.as_deref() {
                Some(content_type) => format!("`{content_type}`"),
                None => "none".into(),
            };
            bail!(
                "expected `{}` on `{}`, found {found} at offset {}",
                M::full_name(),
                self.topic,
                self.offset
            );
        }
        let payload = M::decode(self.payload.as_slice())
            .with_context(|| format!("decoding {} at offset {}", M::full_name(), self.offset))?;
        Ok(Record {
            topic: self.topic,
            offset: self.offset,
            timestamp: self.timestamp,
            content_type: self.content_type,
            payload,
        })
    }
}

/// Returns whether `name` is `M`'s message name — [`protocol::content_type`]
/// read backwards without allocating.
///
/// prost's `Name` carries the package and the name as consts, and only
/// `full_name` builds a `String`.
pub(crate) fn names<M: prost::Name>(name: &str) -> bool {
    name.strip_suffix(M::NAME)
        .and_then(|rest| rest.strip_suffix('.'))
        .is_some_and(|package| package == M::PACKAGE)
}

/// A handle to the log — one connection, loopback or mesh, behind one API.
/// Cloning shares the connection and the topic cache; the connection
/// serialises every exchange on it, so concurrent users — a tailing poll
/// beside a publish — each need a handle opened of their own, never a clone.
/// [`shares`](Log::shares) is how a caller taking two holds them to that.
///
/// The last handle's drop shuts the client down. Connections are dialed at
/// the moment of use — a sweep's mark, a follow loop's round — and the
/// loopback client parks a heartbeat task that only a shutdown ends, so a
/// handle that merely fell out of scope must still release its socket and
/// task.
#[derive(Clone)]
pub struct Log {
    client: Arc<dyn Client>,
    /// Topics known to exist — existence is checked once per topic per handle.
    topics: Arc<Mutex<HashSet<String>>>,
    /// Held for its drop alone.
    _shutdown: Arc<Shutdown>,
}

/// Prints the type alone: the connection and the topic cache are interior.
impl fmt::Debug for Log {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Log").finish_non_exhaustive()
    }
}

/// The shutdown a dropped connection must perform, spawned because drop sites sit
/// inside the runtime whose task just ended. Outside any runtime — a process
/// already exiting — the operating system collects the socket.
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

/// The environment the log host's units share the broker's account through —
/// the broker's own variable names, so the unit that generates the file, the
/// broker that starts under it and the programs beside it hold one spelling.
const USER: &str = "IGGY_ROOT_USERNAME";
const CREDENTIAL: &str = "IGGY_ROOT_PASSWORD";

/// The broker's account. The log host's credential unit generates it at
/// start, writes it to a root-owned tmpfs environment file, and the broker,
/// the daemon beside it and [`crate::Bridge`] read it from there. It is
/// unit-local: nothing off that host ever holds it.
#[derive(Clone)]
pub struct Account {
    /// The broker user every login presents.
    pub(crate) user: String,
    /// That user's password, as the environment file carries it.
    pub(crate) credential: Zeroizing<String>,
}

/// The user and a redacted credential. `Zeroizing` forwards `Debug` to the
/// string it holds, so a derived one would print the broker's root password
/// into every `tracing::debug!(?account)`.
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
    pub fn from_env() -> Result<Self> {
        let read = |name: &str| -> Result<String> {
            std::env::var(name).with_context(|| format!("${name} is unset"))
        };
        Ok(Account::new(read(USER)?, read(CREDENTIAL)?))
    }
}

/// Which transport reaches the broker. On a log host that is the socket it
/// binds ([`LOCAL`]), under the account that host's units share; anywhere
/// else it is the same wire on [`ALPN`], one bidi stream from this host's
/// endpoint to the log host's address.
#[derive(Debug)]
pub enum At {
    /// The broker's own socket on this host, under the account its units
    /// share.
    Local(String, Account),
    /// The log host's mesh address, dialed from this host's endpoint.
    Mesh(iroh::Endpoint, iroh::EndpointAddr),
}

impl Log {
    /// Opens the connection `at` names — the way in.
    ///
    /// On loopback the broker's unit-local account is presented; across the
    /// mesh nothing is, because the connection is the credential: possession
    /// of an endpoint key the lock lists is what the log host's front admits,
    /// and the front logs in behind it.
    pub async fn open(at: At) -> Result<Self> {
        let client: Arc<dyn Client> = match at {
            At::Local(addr, account) => {
                let client: Arc<dyn Client> = Arc::new(
                    IggyClient::from_connection_string(&format!(
                        "iggy://{}:{}@{addr}",
                        account.user,
                        account.credential.as_str()
                    ))
                    .context("broker connection string")?,
                );
                tokio::time::timeout(CONNECT_TIMEOUT, client.connect())
                    .await
                    .with_context(|| format!("the log at {addr} did not answer"))?
                    .with_context(|| format!("connect to the log at {addr}"))?;
                client
            }
            At::Mesh(endpoint, addr) => {
                let id = addr.id.to_string();
                let client: Arc<dyn Client> = Arc::new(mesh::MeshClient::new(endpoint, addr));
                // The dial and the login behind it are deadlined inside the
                // transport, and a first-contact relay dial spends the whole
                // of them; a bound here would only collapse the two to its
                // own and cut a dial that was still going to arrive.
                client
                    .connect()
                    .await
                    .with_context(|| format!("connect to the log on {id}"))?;
                client
            }
        };
        Ok(Self::with(client))
    }

    /// Returns whether `other` reaches the broker through this handle's
    /// connection — true of a clone, false of a second [`open`](Log::open).
    ///
    /// A caller that needs two concurrent readers of the log refuses on it,
    /// because one connection serialises every exchange on it.
    pub fn shares(&self, other: &Log) -> bool {
        Arc::ptr_eq(&self.client, &other.client)
    }

    /// Returns the handle `client` is reached through.
    fn with(client: Arc<dyn Client>) -> Self {
        Self {
            client: client.clone(),
            topics: Arc::new(Mutex::new(HashSet::new())),
            _shutdown: Arc::new(Shutdown { client }),
        }
    }

    /// Appends a message to the topic its type binds — the write path.
    ///
    /// The topic is created on first use.
    pub async fn publish<M: Payload>(&self, message: &M) -> Result<()> {
        self.publish_all([message]).await
    }

    /// Appends every message to the topic their type binds, as one exchange —
    /// what a closure's thousands of facts are published through.
    ///
    /// An empty batch appends nothing and creates no topic.
    pub async fn publish_all<'a, M: Payload + 'a>(
        &self,
        messages: impl IntoIterator<Item = &'a M>,
    ) -> Result<()> {
        let content_type = content_type::<M>();
        let mut batch = messages
            .into_iter()
            .map(|message| envelope(message.encode_to_vec(), &content_type))
            .collect::<Result<Vec<_>>>()?;
        if batch.is_empty() {
            return Ok(());
        }
        self.ensure(M::TOPIC).await?;
        deadline(self.client.send_messages(
            &Identifier::named(STREAM)?,
            &Identifier::named(M::TOPIC)?,
            &Partitioning::balanced(),
            &mut batch,
        ))
        .await
        .context("publish")?;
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
            Err(e) => Err(e).context("create the log stream"),
        }
    }

    /// Creates the stream and `topic` on first use.
    ///
    /// Losing the creation race to another writer is success: the topic
    /// exists.
    async fn ensure(&self, topic: &str) -> Result<()> {
        named(topic)?;
        let mut topics = self.topics.lock().await;
        if topics.contains(topic) {
            return Ok(());
        }
        self.stream().await?;
        let stream_id = Identifier::named(STREAM)?;
        if deadline(
            self.client
                .get_topic(&stream_id, &Identifier::named(topic)?),
        )
        .await?
        .is_none()
        {
            match deadline(self.client.create_topic(
                &stream_id,
                topic,
                PARTITION_COUNT,
                CompressionAlgorithm::None,
                None,
                IggyExpiry::NeverExpire,
                MaxTopicSize::Unlimited,
            ))
            .await
            {
                Ok(_) | Err(IggyError::TopicNameAlreadyExists(_, _)) => {}
                Err(e) => return Err(e).with_context(|| format!("create topic `{topic}`")),
            }
        }
        topics.insert(topic.to_owned());
        Ok(())
    }

    /// Reads `topic` from offset `from`, then tails it — the untyped seam a
    /// [`Fold`](crate::Fold) reads its registered topics through, since its
    /// registrations are erased over their message types.
    ///
    /// `consumer` names this reader at the broker.
    ///
    /// Resilient by design, which the item type states: a topic with no
    /// producer yet, or a transient poll error, reads as "nothing yet" — a
    /// reader may start before its producer, and nothing but a drop ends the
    /// stream.
    pub(crate) fn tail(
        &self,
        consumer: &str,
        topic: &str,
        from: u64,
    ) -> Result<impl Stream<Item = Record>> {
        named(topic)?;
        let stream_id: Identifier = Identifier::named(STREAM)?;
        let topic_id: Identifier = Identifier::named(topic)?;
        let consumer = Consumer::new(Identifier::named(consumer)?);
        let client = self.client.clone();
        let topic_name = topic.to_owned();

        // Hand-rolled over IggyConsumer, whose contract differs: it wants the
        // topic to exist up front, it surfaces poll errors to the caller, and
        // it commits a position on receipt. Here a topic may be younger than
        // its reader, retries are handled inside the stream, and the offset is
        // the caller's — nothing on the log commits a position.
        Ok(stream! {
            let mut next = from;
            loop {
                // The poll itself uses the transport's deadlines; the outer
                // bound catches an unresponsive broker, and ends the tail rather
                // than retrying it — a stream that ends is a follower's cue
                // to tear its round down and dial afresh.
                match tokio::time::timeout(EXCHANGE, client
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
                {
                    Ok(Ok(polled)) if !polled.messages.is_empty() => {
                        for m in polled.messages {
                            next = m.header.offset + 1;
                            yield record(&topic_name, &m);
                        }
                    }
                    Ok(Ok(_)) => tokio::time::sleep(POLL_INTERVAL).await,
                    Ok(Err(e)) => {
                        tracing::debug!(topic = %topic_name, error = %e, "log not ready");
                        tokio::time::sleep(POLL_INTERVAL).await;
                    }
                    Err(_) => {
                        tracing::warn!(topic = %topic_name, "the log stopped answering within {EXCHANGE:?} — ending the tail");
                        return;
                    }
                }
            }
        })
    }

    /// Returns every record `topic` holds right now, oldest first, and the
    /// offset that continues it — the bounded read a [`Fold`](crate::Fold)
    /// replays.
    ///
    /// Fail-safe: only a topic nobody has produced to reads as empty. A read
    /// that failed mid-flight is an error, because handing a caller a
    /// truncated prefix as a complete history is unrecoverable.
    pub(crate) async fn drain(&self, topic: &str) -> Result<(Vec<Record>, u64)> {
        named(topic)?;
        let stream_id: Identifier = Identifier::named(STREAM)?;
        let topic_id: Identifier = Identifier::named(topic)?;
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
                    // failed mid-flight. Anything else — broker down, stream
                    // gone mid-read — must surface too.
                    match deadline(self.client.get_topic(&stream_id, &topic_id)).await {
                        Ok(None) if out.is_empty() => return Ok((out, 0)),
                        _ => return Err(e).with_context(|| format!("replaying `{topic}`")),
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
                out.push(record(topic, &m));
            }
            if next > head {
                return Ok((out, next));
            }
        }
    }

    /// Returns every record `M`'s topic holds right now, oldest first,
    /// parsed as the message the topic carries — the bounded read a test
    /// asserts a producer's output with.
    ///
    /// Production readers are folds; [`Fold`](crate::Fold) is the read they
    /// use.
    #[cfg(feature = "fixture")]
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

/// Refuses an all-digit topic: the broker parses it as a numeric id, which
/// would address a different topic than its name.
fn named(topic: &str) -> Result<()> {
    if topic.parse::<u64>().is_ok() {
        bail!("expected a topic name carrying a non-digit, found `{topic}`");
    }
    Ok(())
}

/// Returns the broker's message `m` as the record a fold reads.
fn record(topic: &str, m: &IggyMessage) -> Record {
    let mut content_type = None;
    if let Some(map) = m.user_headers_map().ok().flatten() {
        for (key, value) in map {
            // `as_str`, not `to_string` — Display prepends the header kind.
            if key.as_str().unwrap_or_default() == CONTENT_TYPE {
                content_type = Some(value.as_str().unwrap_or_default().to_owned());
            }
        }
    }
    Record {
        topic: topic.to_owned(),
        offset: m.header.offset,
        timestamp: m.header.timestamp,
        content_type,
        payload: m.payload.to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex as SyncMutex;

    use bytes::{BufMut, Bytes, BytesMut};
    use iggy_common::{
        BinaryClient, BinaryTransport, Client, ClientState, DiagnosticEvent, IggyDuration,
        IggyError, IggyMessage, IggyMessageHeader,
    };
    use prost::Message;
    use protocol::{Event, Outcome, PathInfo, Status};

    use super::*;
    use crate::fixture;

    fn switched(endpoint: u8) -> Event {
        Status::new(
            &iroh::SecretKey::from_bytes(&[endpoint; 32]).public(),
            vec![endpoint; 32],
            Outcome::Switched,
            "",
        )
        .into()
    }

    /// Returns a record on the event topic carrying `payload`.
    fn record(content_type: Option<String>, payload: Vec<u8>) -> Record {
        Record {
            topic: Event::TOPIC.into(),
            offset: 3,
            timestamp: 0,
            content_type,
            payload,
        }
    }

    #[test]
    fn a_parsed_record_carries_its_message() {
        let want = switched(1);
        let record = record(Some(content_type::<Event>()), want.encode_to_vec());
        assert_eq!(record.parse::<Event>().unwrap().payload, want);
    }

    /// A payload can arrive carrying more media-type parameters than this
    /// side writes. What decides is the message the content type names.
    #[test]
    fn a_parameterised_content_type_still_names_its_message() {
        let want = switched(1);
        let record = record(
            Some(format!("{}; charset=utf-8", content_type::<Event>())),
            want.encode_to_vec(),
        );
        assert_eq!(record.parse::<Event>().unwrap().payload, want);
    }

    /// One type per topic, so a content type naming anything else is an
    /// anomaly: the record refuses rather than being skipped, and the refusal
    /// names what was expected, where, and at which offset.
    #[test]
    fn a_foreign_content_type_is_refused_by_name() {
        let err = format!(
            "{:#}",
            record(Some("application/json".into()), vec![])
                .parse::<Event>()
                .unwrap_err()
        );
        assert_eq!(
            err,
            "expected `belmont.v1.Event` on `event`, found `application/json` at offset 3"
        );
        // A content type naming another belmont message is refused too — the
        // reading is lenient about parameters, never about the name.
        assert!(
            record(Some(content_type::<PathInfo>()), vec![])
                .parse::<Event>()
                .is_err()
        );
        // And a record carrying no content type at all, which reads as the
        // absence it is rather than as an empty name.
        let err = format!("{:#}", record(None, vec![]).parse::<Event>().unwrap_err());
        assert_eq!(
            err,
            "expected `belmont.v1.Event` on `event`, found none at offset 3"
        );
    }

    /// The account prints its user and withholds its credential: `Zeroizing`
    /// forwards `Debug` to the string it holds, so a derived one would carry
    /// the broker's root password into every log line that names an account.
    #[test]
    fn an_accounts_debug_withholds_its_credential() {
        let printed = format!("{:?}", Account::new("iggy", "the-root-password"));
        assert!(printed.contains("iggy"), "{printed}");
        assert!(!printed.contains("the-root-password"), "{printed}");
    }

    /// The check costs no allocation: prost carries the package and the name
    /// as consts, and only the refusal spells the full name.
    #[test]
    fn a_message_name_is_read_against_its_package_and_name() {
        assert!(names::<Event>("belmont.v1.Event"));
        assert!(!names::<Event>("belmont.v1.PathInfo"));
        assert!(!names::<Event>("other.v1.Event"));
        assert!(!names::<Event>("Event"));
    }

    /// The bound above the transport clears the transport's own, so no
    /// exchange deadline here can cut a reconnect running below it.
    #[test]
    fn the_outer_bound_clears_the_transports_reconnect_budget() {
        assert!(EXCHANGE > mesh::RECONNECT);
    }

    #[test]
    fn an_all_digit_topic_is_refused() {
        assert!(named("2024").is_err());
        assert!(named(Event::TOPIC).is_ok());
    }

    /// A log answering a scripted sequence of raw exchanges.
    ///
    /// The blanket impls over [`BinaryClient`] supply the command surface, so
    /// a script is the whole double — and the only way to stage a poll that
    /// fails after a batch was already read.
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

    /// Returns one poll answer on the broker's wire: partition, the
    /// partition's head, the count, then the messages, offsets running from
    /// `from`.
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

    /// A clone is one connection with two names; two opens are two
    /// connections — the property a caller taking both handles refuses on.
    #[test]
    fn a_clone_shares_its_connection_and_a_second_open_does_not() {
        let log = Scripted::log([]);
        assert!(log.shares(&log.clone()));
        assert!(!log.shares(&Scripted::log([])));
    }

    /// The unrecoverable move: a read that failed mid-flight handed on as a
    /// complete, shorter log.
    #[tokio::test]
    async fn a_partial_replay_is_an_error_not_an_empty_topic() {
        let log = Scripted::log([
            Ok(polled(&[b"one"], 0, 9)),
            Err(IggyError::Disconnected),
            // The topic lookup that follows: absent.
            Ok(Bytes::new()),
        ]);
        let err = log.drain(PathInfo::TOPIC).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("replaying `path-info`"),
            "{err:#}"
        );
    }

    /// The head the first poll reported bounds the read: a producer still
    /// appending cannot stretch a replay past the prefix it began on, and the
    /// offset returned continues exactly where it stopped.
    #[tokio::test]
    async fn a_replay_stops_at_the_head_the_first_poll_reported() {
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

    /// The case the guard must not break: nothing read at all, and the topic
    /// genuinely absent, is still an empty replay continuing at zero.
    #[tokio::test]
    async fn a_replay_of_an_unproduced_topic_is_empty() {
        let log = Scripted::log([Err(IggyError::Disconnected), Ok(Bytes::new())]);
        let (records, next) = log.drain(PathInfo::TOPIC).await.unwrap();
        assert!(records.is_empty());
        assert_eq!(next, 0);
    }

    async fn scratch(broker: &fixture::Broker) -> Log {
        Log::open(broker.at()).await.unwrap()
    }

    /// The log's one read: a fold replays a topic from zero and sees every
    /// record it holds, in the order the broker wrote them.
    #[tokio::test]
    async fn a_fold_replays_every_record_in_log_order() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        for endpoint in [1, 2] {
            log.publish(&switched(endpoint)).await.unwrap();
        }

        let seen = crate::Fold::new(Vec::new())
            .on::<Event>(|seen: &mut Vec<Event>, record| seen.push(record.payload))
            .replay(&log)
            .await
            .unwrap();
        assert_eq!(seen, [switched(1), switched(2)]);
    }

    /// A batch is one exchange and one record per message, each on its own
    /// offset — the closure's thousands of facts, published as the broker's
    /// own API takes them. An empty batch appends nothing and creates no
    /// topic.
    #[tokio::test]
    async fn a_batch_publishes_one_record_per_message() {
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

    /// The write path and the bounded read against a real broker: what was
    /// published is what the drain returns, under the topic its type binds.
    #[tokio::test]
    async fn a_published_message_drains_from_the_topic_its_type_binds() {
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        let published = switched(1);
        log.publish(&published).await.unwrap();

        let (mut records, next) = log.drain(Event::TOPIC).await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(
            records.remove(0).parse::<Event>().unwrap().payload,
            published
        );
        assert_eq!(next, 1);
    }
}
