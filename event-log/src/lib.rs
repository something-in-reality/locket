//! The log — the one write path and the one source of truth: a thin client
//! over Iggy. Every payload is a protobuf message named by its `content_type`.
//!
//! The broker is adapted at its home: the log host's own daemon speaks the
//! loopback socket ([`LOCAL`]); every other member speaks the same wire over
//! the mesh on [`ALPN`], which the log host bridges to that socket.

#[cfg(feature = "fixture")]
pub mod fixture;
mod mesh;

use std::collections::{BTreeMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_stream::stream;
use futures_util::Stream;
use iggy::prelude::*;
use tokio::sync::Mutex;

pub const LOCAL: &str = "127.0.0.1:8012";

/// The log's mesh protocol: iggy's wire, one bidi stream per client connection.
pub const ALPN: &[u8] = b"012/log/0";

/// One Iggy stream namespaces the cluster; a topic is one ordered sequence on
/// a single partition.
const STREAM: &str = "log";
const PARTITION_COUNT: u32 = 1;
const PARTITION_ID: u32 = 0;

/// How many records a poll draws, and how long a drained consumer waits
/// before polling again.
const BATCH: u32 = 1000;
const POLL_INTERVAL: Duration = Duration::from_millis(200);

const CONTENT_TYPE: &str = "content-type";

/// A dead broker costs this much, not a hang: the connect is bounded.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// An appended record. Iggy assigns `offset` and `timestamp`; a consumer is a
/// position in this sequence.
#[derive(Clone, Debug)]
pub struct Event {
    pub topic: String,
    pub offset: u64,
    pub timestamp: u64,
    pub payload: Vec<u8>,
    pub content_type: Option<String>,
}

impl Event {
    /// Whether this event carries an `M`.
    pub fn is<M: Payload>(&self) -> bool {
        self.content_type.as_deref() == Some(&content_type::<M>())
    }

    /// Decode the payload as an `M`; the content type must name it.
    pub fn decode<M: Payload>(&self) -> Result<M> {
        let want = content_type::<M>();
        match self.content_type.as_deref() {
            Some(ct) if ct == want => {
                M::decode(self.payload.as_slice()).with_context(|| format!("decoding {want}"))
            }
            other => bail!("event at offset {} is {other:?}, not {want}", self.offset),
        }
    }
}

/// A log payload: a protobuf message whose type name rides the event as its
/// content type — the one encoding for everything on the log.
pub trait Payload: prost::Message + prost::Name + Default {}
impl<T: prost::Message + prost::Name + Default> Payload for T {}

/// The one payload encoding on the log: the content type names the protobuf message.
pub fn content_type_for(full_name: &str) -> String {
    format!("application/x-protobuf; type={full_name}")
}

/// `content_type_for` read backwards: the message a content type names, or `None` when it
/// names none.
pub fn message_name(content_type: &str) -> Option<&str> {
    content_type.split("type=").nth(1)
}

fn content_type<M: prost::Name>() -> String {
    content_type_for(&M::full_name())
}

/// Where a read begins: the consumer's committed offset, the start of the
/// topic, or an explicit offset.
#[derive(Clone, Copy, Debug)]
pub enum Cursor {
    Resume,
    Beginning,
    At(u64),
}

/// A handle to the log — one connection, loopback or mesh, behind one API.
/// Cloning shares the connection and the topic cache; the connection serialises
/// every exchange on it, so concurrent users — a tailing poll beside a publish —
/// each need a handle opened of their own, never a clone.
#[derive(Clone)]
pub struct Log {
    client: Arc<dyn Client>,
    /// Topics known to exist — existence is checked once per topic per handle.
    topics: Arc<Mutex<HashSet<String>>>,
}

/// The broker's root principal: every host, and palm's seed-holding ceremonies,
/// authenticate as it. The operator's seedless legs open as a lesser reader.
pub const ROOT_USER: &str = "iggy";

/// The delivered log credential every cluster host carries; [`Log::open`] and
/// [`Log::open_mesh`] read it. Absent (tests, a box outside any cluster, a host before its first
/// delivery), the broker's stock credential applies — matching a broker nobody
/// provisioned. The operator never rides this path: palm opens the log with a
/// seed-derived credential via [`Log::open_as`].
const TOKEN_PATH: &str = "/var/lib/secrets/log.token";

fn credential() -> String {
    std::fs::read_to_string(TOKEN_PATH)
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "iggy".to_string())
}

impl Log {
    /// Connect to the log at `addr` (typically [`LOCAL`]) as the broker root
    /// with the delivered file credential — the host path.
    pub async fn open(addr: &str) -> Result<Self> {
        Self::open_as(addr, ROOT_USER, &credential()).await
    }

    /// Connect as `user` with an explicit `credential` — the seed-holder's
    /// path: palm derives the credential at ceremony time and never touches the
    /// host's file or the stock fallback.
    pub async fn open_as(addr: &str, user: &str, credential: &str) -> Result<Self> {
        let client =
            IggyClient::from_connection_string(&format!("iggy://{user}:{credential}@{addr}"))
                .context("iggy connection string")?;
        tokio::time::timeout(CONNECT_TIMEOUT, client.connect())
            .await
            .with_context(|| format!("the log at {addr} did not answer"))?
            .context("connect to the log")?;
        Ok(Self::with(Arc::new(client)))
    }

    /// Connect to the log across the mesh as the broker root with the
    /// delivered file credential — the host path, away from the log's home.
    pub async fn open_mesh(endpoint: iroh::Endpoint, broker: iroh::EndpointAddr) -> Result<Self> {
        Self::open_mesh_as(endpoint, broker, ROOT_USER, &credential()).await
    }

    /// Connect to the log across the mesh as `user`: iggy's wire on [`ALPN`],
    /// one bidi stream from this member's `endpoint` to the log host at
    /// `broker` — its id plus whatever relay or direct addresses are known.
    pub async fn open_mesh_as(
        endpoint: iroh::Endpoint,
        broker: iroh::EndpointAddr,
        user: &str,
        credential: &str,
    ) -> Result<Self> {
        let id = broker.id;
        let client = mesh::MeshClient::new(endpoint, broker, user, credential);
        tokio::time::timeout(CONNECT_TIMEOUT, client.connect())
            .await
            .with_context(|| format!("the log at {id} did not answer"))?
            .context("connect to the log")?;
        Ok(Self::with(Arc::new(client)))
    }

    fn with(client: Arc<dyn Client>) -> Self {
        Self {
            client,
            topics: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// Provision `username` as a read-only reader (poll + read, no send, no
    /// manage) with `password`, replacing any prior so the credential always
    /// tracks the current derivation. The connection must hold the root's
    /// manage-users right. Idempotent across a seed rotation.
    pub async fn ensure_reader(&self, username: &str, password: &str) -> Result<()> {
        let permissions = Permissions {
            global: GlobalPermissions {
                read_streams: true,
                read_topics: true,
                poll_messages: true,
                ..Default::default()
            },
            streams: None,
        };
        let id = Identifier::named(username)?;
        if self.client.get_user(&id).await?.is_some() {
            self.client
                .delete_user(&id)
                .await
                .context("replacing the log reader")?;
        }
        self.client
            .create_user(username, password, UserStatus::Active, Some(permissions))
            .await
            .context("creating the log reader")?;
        Ok(())
    }

    /// Append a message to `topic` — the one write path. The topic is created
    /// on first use.
    pub async fn publish<M: Payload>(&self, topic: &str, message: &M) -> Result<()> {
        self.publish_raw(topic, message.encode_to_vec(), Some(&content_type::<M>()))
            .await
    }

    /// Append raw bytes; `publish` is the typed front. Kept public for the
    /// floor that relays foreign payloads (wasi:messaging) verbatim.
    pub async fn publish_raw(
        &self,
        topic: &str,
        payload: Vec<u8>,
        content_type: Option<&str>,
    ) -> Result<()> {
        self.ensure(topic).await?;
        let builder = IggyMessage::builder().payload(payload.into());
        let message = match content_type {
            Some(ct) => {
                let mut user = BTreeMap::new();
                user.insert(
                    HeaderKey::from_str(CONTENT_TYPE)?,
                    HeaderValue::from_str(ct)?,
                );
                builder.user_headers(user).build()?
            }
            None => builder.build()?,
        };
        self.client
            .send_messages(
                &Identifier::named(STREAM)?,
                &Identifier::named(topic)?,
                &Partitioning::balanced(),
                &mut [message],
            )
            .await
            .context("publish")?;
        Ok(())
    }

    /// Create the stream and `topic` on first use. Losing the creation race
    /// to another writer is success: the topic exists.
    async fn ensure(&self, topic: &str) -> Result<()> {
        named(topic)?;
        let mut topics = self.topics.lock().await;
        if topics.contains(topic) {
            return Ok(());
        }
        let stream_id = Identifier::named(STREAM)?;
        if self.client.get_stream(&stream_id).await?.is_none() {
            match self.client.create_stream(STREAM).await {
                Ok(_) | Err(IggyError::StreamNameAlreadyExists(_)) => {}
                Err(e) => return Err(e).context("create the log stream"),
            }
        }
        if self
            .client
            .get_topic(&stream_id, &Identifier::named(topic)?)
            .await?
            .is_none()
        {
            match self
                .client
                .create_topic(
                    &stream_id,
                    topic,
                    PARTITION_COUNT,
                    CompressionAlgorithm::None,
                    None,
                    IggyExpiry::NeverExpire,
                    MaxTopicSize::Unlimited,
                )
                .await
            {
                Ok(_) | Err(IggyError::TopicNameAlreadyExists(_, _)) => {}
                Err(e) => return Err(e).with_context(|| format!("create topic `{topic}`")),
            }
        }
        topics.insert(topic.to_owned());
        Ok(())
    }

    /// Read `topic` from `from`, then tail it. Resilient by design, which the
    /// item type states: a topic with no producer yet, or a transient poll
    /// error, reads as "nothing yet" — a consumer may start before its
    /// producer, and nothing but a drop ends the stream. `consumer` names the
    /// broker-side position [`Cursor::Resume`] reads and
    /// [`commit`](Log::commit) writes.
    pub fn consume(
        &self,
        consumer: &str,
        topic: &str,
        from: Cursor,
    ) -> Result<impl Stream<Item = Event>> {
        named(topic)?;
        let stream_id: Identifier = Identifier::named(STREAM)?;
        let topic_id: Identifier = Identifier::named(topic)?;
        let consumer = Consumer::new(Identifier::named(consumer)?);
        let client = self.client.clone();
        let topic_name = topic.to_owned();

        // Hand-rolled over IggyConsumer, whose contract differs: it wants the
        // topic to exist up front, it surfaces poll errors to the caller, and
        // it auto-commits on receipt — before the effect, which is not the
        // at-least-once `commit` states. Here a topic may be younger than its
        // consumer, retries ride inside the stream, and only `commit` commits.
        Ok(stream! {
            let mut next = start_offset(client.as_ref(), &consumer, &stream_id, &topic_id, from).await;
            loop {
                match client
                    .poll_messages(
                        &stream_id,
                        &topic_id,
                        Some(PARTITION_ID),
                        &consumer,
                        &PollingStrategy::offset(next),
                        BATCH,
                        false,
                    )
                    .await
                {
                    Ok(polled) if !polled.messages.is_empty() => {
                        for m in polled.messages {
                            next = m.header.offset + 1;
                            yield event(&topic_name, m);
                        }
                    }
                    Ok(_) => tokio::time::sleep(POLL_INTERVAL).await,
                    Err(e) => {
                        tracing::debug!(topic = %topic_name, error = %e, "log not ready");
                        tokio::time::sleep(POLL_INTERVAL).await;
                    }
                }
            }
        })
    }

    /// Every event `topic` holds right now, oldest first — a bounded read
    /// that stops at the current head instead of tailing. The fold's read:
    /// replay derives state; [`consume`](Log::consume) follows it.
    pub async fn replay(&self, topic: &str) -> Result<Vec<Event>> {
        self.drain(topic, false).await
    }

    /// [`replay`](Log::replay), fail-safe: only a topic nobody has produced
    /// to reads as empty — an unreachable log is an error. For readers that
    /// must distinguish "nothing yet" from "cannot know", such as GC's mark.
    pub async fn replay_checked(&self, topic: &str) -> Result<Vec<Event>> {
        self.drain(topic, true).await
    }

    async fn drain(&self, topic: &str, checked: bool) -> Result<Vec<Event>> {
        named(topic)?;
        let stream_id: Identifier = Identifier::named(STREAM)?;
        let topic_id: Identifier = Identifier::named(topic)?;
        let consumer = Consumer::new(Identifier::named("replay")?);
        let mut out = Vec::new();
        let mut next = 0;
        let mut head = None;
        loop {
            let polled = match self
                .client
                .poll_messages(
                    &stream_id,
                    &topic_id,
                    Some(PARTITION_ID),
                    &consumer,
                    &PollingStrategy::offset(next),
                    BATCH,
                    false,
                )
                .await
            {
                Ok(p) => p,
                // Unchecked: every failure reads as an empty topic.
                Err(_) if !checked => return Ok(out),
                Err(e) => {
                    // A topic nobody has produced to reads as empty, and only
                    // while nothing has been read: past the first batch the
                    // topic did exist, so its absence now is a read that
                    // failed mid-flight. Anything else — broker down, stream
                    // gone mid-read — must surface too.
                    match self.client.get_topic(&stream_id, &topic_id).await {
                        Ok(None) if out.is_empty() => return Ok(out),
                        _ => return Err(e).with_context(|| format!("replaying `{topic}`")),
                    }
                }
            };
            // The partition's head rides every poll; the first one taken is
            // the read's bound. Without it the drain ends at the first empty
            // poll instead, so a producer still appending stretches the read
            // and what it returns is no prefix of the log in particular.
            let head = *head.get_or_insert(polled.current_offset);
            if polled.messages.is_empty() {
                return Ok(out);
            }
            for m in polled.messages {
                next = m.header.offset + 1;
                out.push(event(topic, m));
            }
            if next > head {
                return Ok(out);
            }
        }
    }

    /// Record a consumer's progress: a later [`Cursor::Resume`] continues
    /// past `offset`. At-least-once delivery is the contract — commit after
    /// the effect, and make the effect idempotent.
    pub async fn commit(&self, consumer: &str, topic: &str, offset: u64) -> Result<()> {
        let consumer = Consumer::new(Identifier::named(consumer)?);
        self.client
            .store_consumer_offset(
                &consumer,
                &Identifier::named(STREAM)?,
                &Identifier::named(topic)?,
                Some(PARTITION_ID),
                offset,
            )
            .await
            .context("commit consumer offset")?;
        Ok(())
    }
}

/// Reject an all-digit topic: iggy parses it as a numeric id, which would
/// address a different topic than its name.
fn named(topic: &str) -> Result<()> {
    if topic.parse::<u64>().is_ok() {
        bail!("topic `{topic}` is all-digit; the log addresses topics by name");
    }
    Ok(())
}

async fn start_offset(
    client: &dyn Client,
    consumer: &Consumer,
    stream: &Identifier,
    topic: &Identifier,
    from: Cursor,
) -> u64 {
    match from {
        Cursor::Beginning => 0,
        Cursor::At(offset) => offset,
        // A consumer with no committed offset is fresh: start at 0.
        Cursor::Resume => match client
            .get_consumer_offset(consumer, stream, topic, Some(PARTITION_ID))
            .await
        {
            Ok(Some(committed)) => committed.stored_offset + 1,
            _ => 0,
        },
    }
}

fn event(topic: &str, m: IggyMessage) -> Event {
    let mut content_type = None;
    if let Some(map) = m.user_headers_map().ok().flatten() {
        for (key, value) in map {
            // `as_str`, not `to_string` — Display prepends the header kind.
            if key.as_str().unwrap_or_default() == CONTENT_TYPE {
                content_type = Some(value.as_str().unwrap_or_default().to_owned());
            }
        }
    }
    Event {
        topic: topic.to_owned(),
        offset: m.header.offset,
        timestamp: m.header.timestamp,
        payload: m.payload.to_vec(),
        content_type,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex as SyncMutex;

    use bytes::{BufMut, Bytes, BytesMut};
    use futures_util::StreamExt;
    use iggy_common::{
        BinaryClient, BinaryTransport, Client, ClientState, DiagnosticEvent, IggyDuration,
        IggyError, IggyMessage, IggyMessageHeader,
    };
    use prost::Message;

    use super::*;

    #[derive(Clone, PartialEq, prost::Message)]
    struct Ping {
        #[prost(string, tag = "1")]
        host: String,
        #[prost(uint64, tag = "2")]
        generation: u64,
    }

    impl prost::Name for Ping {
        const NAME: &'static str = "Ping";
        const PACKAGE: &'static str = "test";
    }

    #[test]
    fn typed_roundtrip_carries_the_type() {
        let ping = Ping {
            host: "host-a".into(),
            generation: 7,
        };
        let event = Event {
            topic: "t".into(),
            offset: 3,
            timestamp: 0,
            payload: ping.encode_to_vec(),
            content_type: Some(content_type::<Ping>()),
        };
        assert!(event.is::<Ping>());
        assert_eq!(event.decode::<Ping>().unwrap(), ping);
    }

    #[test]
    fn decode_refuses_a_mismatched_type() {
        let event = Event {
            topic: "t".into(),
            offset: 0,
            timestamp: 0,
            payload: vec![],
            content_type: Some("application/json".into()),
        };
        assert!(event.decode::<Ping>().is_err());
    }

    #[test]
    fn rejects_all_digit_topics() {
        assert!(named("2024").is_err());
        assert!(named("deploy").is_ok());
    }

    /// A log answering a scripted sequence of raw exchanges. The blanket
    /// impls over [`BinaryClient`] supply the command surface, so a script is
    /// the whole double — and the only way to stage a poll that fails after a
    /// batch was already read.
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
            // Past the script, an empty response: iggy reads it as "no such
            // topic", which is what a drain asks after a failed poll.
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

    /// One poll answer on iggy's wire: partition, the partition's head, the
    /// count, then the messages, offsets running from `from`.
    fn polled(payloads: &[&[u8]], from: u64, head: u64) -> Bytes {
        let mut out = BytesMut::new();
        out.put_u32_le(PARTITION_ID);
        out.put_u64_le(head);
        out.put_u32_le(payloads.len() as u32);
        for (n, payload) in payloads.iter().enumerate() {
            let payload = Bytes::copy_from_slice(payload);
            let message = IggyMessage {
                header: IggyMessageHeader {
                    offset: from + n as u64,
                    payload_length: payload.len() as u32,
                    ..Default::default()
                },
                payload,
                user_headers: None,
            };
            out.put_slice(&message.to_bytes());
        }
        out.freeze()
    }

    /// The one unrecoverable move: a read that failed mid-flight handed to GC
    /// as a complete, shorter log.
    #[tokio::test]
    async fn a_partial_checked_replay_is_an_error_not_an_empty_topic() {
        let log = Scripted::log([
            Ok(polled(&[b"one"], 0, 9)),
            Err(IggyError::Disconnected),
            // The topic lookup that follows: absent.
            Ok(Bytes::new()),
        ]);
        let err = log.replay_checked("closure").await.unwrap_err();
        assert!(
            format!("{err:#}").contains("replaying `closure`"),
            "{err:#}"
        );
    }

    /// The head the first poll reported bounds the read: a producer still
    /// appending cannot stretch a replay past the prefix it began on.
    #[tokio::test]
    async fn a_replay_stops_at_the_head_the_first_poll_reported() {
        let log = Scripted::log([
            Ok(polled(&[b"one", b"two"], 0, 1)),
            // Appended mid-drain, and never asked for.
            Ok(polled(&[b"three"], 2, 2)),
            Ok(polled(&[], 3, 2)),
        ]);
        let events = log.replay("closure").await.unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events.last().unwrap().offset, 1);
    }

    /// The case the guard must not break: nothing read at all, and the topic
    /// genuinely absent, is still an empty replay.
    #[tokio::test]
    async fn a_checked_replay_of_an_unproduced_topic_is_empty() {
        let log = Scripted::log([Err(IggyError::Disconnected), Ok(Bytes::new())]);
        assert!(log.replay_checked("closure").await.unwrap().is_empty());
    }

    async fn scratch(broker: &fixture::Broker) -> Log {
        Log::open_as(
            &broker.addr.to_string(),
            ROOT_USER,
            fixture::Broker::CREDENTIAL,
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn commit_then_resume() {
        let (topic, consumer) = ("resume-test", "resumer");
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        for generation in [1, 2] {
            let ping = Ping {
                host: "a".into(),
                generation,
            };
            log.publish(topic, &ping).await.unwrap();
        }

        let stream = log.consume(consumer, topic, Cursor::Resume).unwrap();
        futures_util::pin_mut!(stream);
        let first = stream.next().await.unwrap();
        log.commit(consumer, topic, first.offset).await.unwrap();

        let stream = log.consume(consumer, topic, Cursor::Resume).unwrap();
        futures_util::pin_mut!(stream);
        let second = stream.next().await.unwrap();
        assert_eq!(second.decode::<Ping>().unwrap().generation, 2);
    }

    #[tokio::test]
    async fn publish_then_replay() {
        let topic = "replay-test";
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        let ping = Ping {
            host: "a".into(),
            generation: 1,
        };
        log.publish(topic, &ping).await.unwrap();

        let stream = log.consume("t", topic, Cursor::Beginning).unwrap();
        futures_util::pin_mut!(stream);
        let first = stream.next().await.unwrap();
        assert_eq!(first.decode::<Ping>().unwrap(), ping);
    }
}
