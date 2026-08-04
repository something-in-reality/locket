//! The client: one connection to the broker — loopback on a log host, the
//! same wire over the mesh anywhere else — carrying the write path and the
//! two reads a [`Fold`](crate::Fold) is built from.

use std::collections::{BTreeMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_stream::stream;
use futures_util::Stream;
use iggy::prelude::*;
use protocol::{Payload, content_type, message_name};
use tokio::sync::Mutex;

use crate::mesh;

/// The broker's loopback address, from the one copy the broker's own unit
/// renders as `IGGY_TCP_ADDRESS` (`protocol/machine.json`).
pub const LOCAL: &str = protocol::sockets::LOG;

/// The log's mesh protocol: the broker's wire, one bidi stream per client
/// connection.
pub const ALPN: &[u8] = b"belmont/log/0";

/// One stream namespaces the cluster; a topic is one ordered sequence on a
/// single partition. The stream is also the whole of a host's reach —
/// [`Log::ensure_host`] scopes the grant to it, and scopes appending further
/// still, to the topics that host publishes.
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
/// bounded here. The mesh open carries the transport's own deadlines — the
/// dial, and the login's exchange with the reconnect behind it — and
/// composes those instead.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// What the outer bound leaves above the mesh transport's whole reconnect —
/// room for a reconnect that runs to its own last deadline to answer here,
/// rather than be cut into a timeout of this bound's.
const RECONNECT_MARGIN: Duration = Duration::from_secs(30);

/// Every exchange past the open is bounded end to end. The value is the mesh
/// transport's whole reconnect budget ([`mesh::RECONNECT`] — the failed
/// exchange at 30s, the re-dial at 10s, and the reconnect's login and retry
/// at 30s each, 100s in all) plus [`RECONNECT_MARGIN`], so on the mesh the
/// inner deadlines fire and reconnect first and this one catches the
/// transport with no deadline of its own: the loopback broker, whose hang
/// would otherwise hold a publish or a replay indefinitely.
const EXCHANGE: Duration =
    Duration::from_secs(mesh::RECONNECT.as_secs() + RECONNECT_MARGIN.as_secs());

/// Bound one exchange by [`EXCHANGE`], keeping the broker's error type so a
/// caller can still read the benign statuses. A deadline reads as the
/// transport failing — which for the caller it has.
async fn deadline<T>(exchange: impl Future<Output = Result<T, IggyError>>) -> Result<T, IggyError> {
    match tokio::time::timeout(EXCHANGE, exchange).await {
        Ok(answer) => answer,
        Err(_) => {
            tracing::warn!("the log did not answer an exchange within {EXCHANGE:?}");
            Err(IggyError::Disconnected)
        }
    }
}

/// An appended record. The broker assigns `offset` and `timestamp`; a
/// consumer is a position in this sequence.
#[derive(Clone, Debug)]
pub struct Event {
    pub topic: String,
    pub offset: u64,
    /// Publication time, μs — fact time, which a fold may compare against
    /// fact time.
    pub timestamp: u64,
    pub payload: Vec<u8>,
    pub content_type: Option<String>,
}

impl Event {
    /// Decode the payload as an `M`; the content type must name it. Naming is
    /// [`protocol::message_name`]'s reading, not string equality — the
    /// wasi:messaging runtime relays a foreign content type verbatim, and a
    /// trailing media-type parameter still names the same message. This is
    /// the contract a [`Fold`](crate::Fold) also dispatches on.
    pub fn decode<M: Payload>(&self) -> Result<M> {
        let want = M::full_name();
        match self.content_type.as_deref().and_then(message_name) {
            Some(name) if name == want => {
                M::decode(self.payload.as_slice()).with_context(|| format!("decoding {want}"))
            }
            _ => bail!(
                "the event at offset {} carries content type {:?}; {want} was expected",
                self.offset,
                self.content_type
            ),
        }
    }
}

/// Where a read begins: the consumer's committed offset, or an explicit
/// offset. A fold replays from zero and continues at the head it reached;
/// only a consumer that commits resumes.
#[derive(Clone, Copy, Debug)]
pub enum Cursor {
    Resume,
    At(u64),
}

/// A handle to the log — one connection, loopback or mesh, behind one API.
/// Cloning shares the connection and the topic cache; the connection
/// serialises every exchange on it, so concurrent users — a tailing poll
/// beside a publish — each need a handle opened of their own, never a clone.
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

/// Which transport reaches the broker. On a log host that is the socket
/// it binds ([`LOCAL`]); anywhere else it is the same wire on [`ALPN`], one
/// bidi stream from this host's endpoint to the log host's address.
pub enum At {
    Local(String),
    Mesh(iroh::Endpoint, iroh::EndpointAddr),
}

impl Log {
    /// Connect as `user` with `credential` — the way in. Every caller
    /// derives what it presents at the moment it dials
    /// ([`crate::credential`]): the log host as the broker's root, a host as
    /// itself, the seed owner as either. No credential is ever read from a
    /// file, so none has to be delivered to one.
    pub async fn open(at: At, user: &str, credential: &str) -> Result<Self> {
        let client: Arc<dyn Client> = match at {
            At::Local(addr) => {
                let client: Arc<dyn Client> = Arc::new(
                    IggyClient::from_connection_string(&format!(
                        "iggy://{user}:{credential}@{addr}"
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
                let client: Arc<dyn Client> =
                    Arc::new(mesh::MeshClient::new(endpoint, addr, user, credential));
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

    fn with(client: Arc<dyn Client>) -> Self {
        Self {
            client: client.clone(),
            topics: Arc::new(Mutex::new(HashSet::new())),
            _shutdown: Arc::new(Shutdown { client }),
        }
    }

    /// Provision `username` as a host account: on the cluster's one stream —
    /// [`STREAM`], created here so the grant has an id to name — it reads
    /// every topic and appends to exactly the ones in `publishes`, the topics
    /// that host's own loops produce. The grant holds nothing globally, so
    /// the account reaches no other stream at all, deletes and purges none
    /// (including the durable log itself), creates none, manages no topic,
    /// and manages no users — no host can generate another principal or retire a
    /// topic the log's history lives on.
    ///
    /// Only the seed owner can make it: the broker and a host share no root,
    /// so nothing on the cluster can derive what a host presents. `palm
    /// release` is where it runs, and the platform's topics are made here
    /// because a topic-scoped grant names topic ids.
    pub async fn ensure_host(
        &self,
        username: &str,
        password: &str,
        publishes: &[&str],
    ) -> Result<()> {
        // iggy keys a stream-scoped grant by the broker's numeric id, so the
        // stream exists before a host is told about it. Every global flag
        // reaches every stream — `manage_streams` carries delete and purge —
        // so the global set stays empty and the whole grant hangs off this
        // one id.
        let stream = self.stream().await?;
        let mut topics = BTreeMap::new();
        for topic in publishes {
            topics.insert(
                self.topic_id(topic).await? as usize,
                TopicPermissions {
                    send_messages: true,
                    ..Default::default()
                },
            );
        }
        let permissions = Permissions {
            global: GlobalPermissions::default(),
            streams: Some(BTreeMap::from([(
                stream as usize,
                StreamPermissions {
                    // `get_stream` and `get_topic`, which every publish and
                    // every replay begins with; and poll, with the consumer
                    // offsets a resume reads and a commit writes. Every host
                    // folds the whole log, so reading is the stream's;
                    // appending is not.
                    read_stream: true,
                    poll_messages: true,
                    // Append, per topic — the topics this host's loops
                    // publish and no others. `manage_topics` stays withheld
                    // beside it: iggy scopes that one flag to topic creation
                    // *and* topic deletion, so granting it would let any host
                    // delete the topic every deploy is instructed on.
                    topics: Some(topics),
                    ..Default::default()
                },
            )])),
        };
        let id = Identifier::named(username)?;
        if deadline(self.client.get_user(&id)).await?.is_some() {
            // Create-or-update, never delete-then-create: a create that
            // timed out after its delete had landed would leave that host
            // with no account at all — every release, every host, while
            // status still read converged. The grant is rewritten in place
            // and the credential re-asserted.
            deadline(
                self.client
                    .update_permissions(&id, Some(permissions.clone())),
            )
            .await
            .context("re-granting the log account")?;
            match deadline(self.client.change_password(&id, password, password)).await {
                Ok(()) => return Ok(()),
                // The account no longer answers to what this seed derives —
                // a rotation. Replacing it is the only route, and the
                // account being replaced was already unusable by its host,
                // so the window the delete opens costs nothing.
                Err(e) => tracing::warn!(
                    user = username,
                    error = %e,
                    "the log account predates this seed — replacing it"
                ),
            }
            deadline(self.client.delete_user(&id))
                .await
                .context("replacing the log account")?;
        }
        deadline(self.client.create_user(
            username,
            password,
            UserStatus::Active,
            Some(permissions),
        ))
        .await
        .context("creating the log account")?;
        Ok(())
    }

    /// Append a message to `topic` — the write path. The topic is created
    /// on first use.
    pub async fn publish<M: Payload>(&self, topic: &str, message: &M) -> Result<()> {
        self.publish_raw(topic, message.encode_to_vec(), Some(&content_type::<M>()))
            .await
    }

    /// Append raw bytes; [`publish`](Log::publish) is the typed front. Kept
    /// public for the runtime that relays foreign payloads (wasi:messaging)
    /// verbatim.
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
        deadline(self.client.send_messages(
            &Identifier::named(STREAM)?,
            &Identifier::named(topic)?,
            &Partitioning::balanced(),
            &mut [message],
        ))
        .await
        .context("publish")?;
        Ok(())
    }

    /// The cluster's one stream, by the numeric id the broker assigned it,
    /// created on first use. Losing the creation race to another writer is
    /// success: the stream exists, under the id the winner was given.
    async fn stream(&self) -> Result<u32> {
        let named = Identifier::named(STREAM)?;
        if let Some(stream) = deadline(self.client.get_stream(&named)).await? {
            return Ok(stream.id);
        }
        match deadline(self.client.create_stream(STREAM)).await {
            Ok(stream) => Ok(stream.id),
            Err(IggyError::StreamNameAlreadyExists(_)) => deadline(self.client.get_stream(&named))
                .await?
                .map(|stream| stream.id)
                .context("the log stream that just existed"),
            Err(e) => Err(e).context("create the log stream"),
        }
    }

    /// The broker's numeric id for `topic`, created on first use — the id a
    /// topic-scoped grant names.
    async fn topic_id(&self, topic: &str) -> Result<u32> {
        self.ensure(topic).await?;
        deadline(
            self.client
                .get_topic(&Identifier::named(STREAM)?, &Identifier::named(topic)?),
        )
        .await?
        .map(|topic| topic.id)
        .with_context(|| format!("the topic `{topic}` that just existed"))
    }

    /// Create the stream and `topic` on first use. Losing the creation race
    /// to another writer is success: the topic exists.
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
        // consumer, retries are handled inside the stream, and only `commit` commits.
        Ok(stream! {
            let mut next = start_offset(client.as_ref(), &consumer, &stream_id, &topic_id, from).await;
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
                            yield event(&topic_name, m);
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

    /// Every event `topic` holds right now, oldest first, and the offset that
    /// continues it — the bounded read a [`Fold`](crate::Fold) replays.
    ///
    /// Fail-safe: only a topic nobody has produced to reads as empty. A read
    /// that failed mid-flight is an error, because handing a caller a
    /// truncated prefix as a complete history is unrecoverable.
    pub(crate) async fn drain(&self, topic: &str) -> Result<(Vec<Event>, u64)> {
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
                out.push(event(topic, m));
            }
            if next > head {
                return Ok((out, next));
            }
        }
    }

    /// Every event `topic` holds right now, oldest first — the bounded read a
    /// test asserts a producer's output with. Production readers are folds;
    /// [`Fold`](crate::Fold) is the read they use.
    #[cfg(feature = "fixture")]
    pub async fn replay(&self, topic: &str) -> Result<Vec<Event>> {
        Ok(self.drain(topic).await?.0)
    }

    /// Make a stream by name — the broker's own surface, exposed for the
    /// test that stands a host's credential against the moves
    /// [`ensure_host`](Log::ensure_host) withholds. The cluster's one stream
    /// is made on first use, so nothing in production calls this.
    #[cfg(feature = "fixture")]
    pub async fn create_stream(&self, stream: &str) -> Result<()> {
        self.client.create_stream(stream).await?;
        Ok(())
    }

    /// Delete one topic — the move `manage_topics` carries beside creation,
    /// and the reason a host holds neither. Exposed for the test that the
    /// topic every deploy is instructed on is no host's to retire.
    #[cfg(feature = "fixture")]
    pub async fn delete_topic(&self, topic: &str) -> Result<()> {
        self.client
            .delete_topic(&Identifier::named(STREAM)?, &Identifier::named(topic)?)
            .await?;
        Ok(())
    }

    /// Delete a stream and every topic in it — the move no host account
    /// holds, exposed for the test that none does.
    #[cfg(feature = "fixture")]
    pub async fn delete_stream(&self, stream: &str) -> Result<()> {
        self.client
            .delete_stream(&Identifier::named(stream)?)
            .await?;
        Ok(())
    }

    /// Record a consumer's progress: a later [`Cursor::Resume`] continues
    /// past `offset`. At-least-once delivery is the contract — commit after
    /// the effect, and make the effect idempotent.
    pub async fn commit(&self, consumer: &str, topic: &str, offset: u64) -> Result<()> {
        let consumer = Consumer::new(Identifier::named(consumer)?);
        deadline(self.client.store_consumer_offset(
            &consumer,
            &Identifier::named(STREAM)?,
            &Identifier::named(topic)?,
            Some(PARTITION_ID),
            offset,
        ))
        .await
        .context("commit consumer offset")?;
        Ok(())
    }
}

/// Reject an all-digit topic: the broker parses it as a numeric id, which
/// would address a different topic than its name.
fn named(topic: &str) -> Result<()> {
    if topic.parse::<u64>().is_ok() {
        bail!(
            "topic `{topic}` is all-digit; the broker reads such a name as a numeric id — \
             name the topic with at least one non-digit"
        );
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
        Cursor::At(offset) => offset,
        // A consumer with no committed offset is fresh: start at 0.
        Cursor::Resume => {
            match deadline(client.get_consumer_offset(consumer, stream, topic, Some(PARTITION_ID)))
                .await
            {
                Ok(Some(committed)) => committed.stored_offset + 1,
                _ => 0,
            }
        }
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
    use protocol::{Outcome, STATUS, Status};

    use super::*;
    use crate::{ROOT_USER, fixture};

    fn status(host: &str) -> Status {
        Status::of(host, "/nix/store/0-toplevel", Outcome::Switched, "")
    }

    #[test]
    fn typed_roundtrip_carries_the_type() {
        let want = status("host-a");
        let event = Event {
            topic: STATUS.into(),
            offset: 3,
            timestamp: 0,
            payload: want.encode_to_vec(),
            content_type: Some(content_type::<Status>()),
        };
        assert_eq!(event.decode::<Status>().unwrap(), want);
    }

    /// The runtime relays a foreign content type verbatim, so a payload can
    /// arrive carrying more media-type parameters than this side writes. What
    /// decides is the message the content type names — the contract the fold
    /// dispatches on.
    #[test]
    fn a_parameterised_content_type_still_names_its_message() {
        let want = status("host-a");
        let event = Event {
            topic: STATUS.into(),
            offset: 3,
            timestamp: 0,
            payload: want.encode_to_vec(),
            content_type: Some(format!("{}; charset=utf-8", content_type::<Status>())),
        };
        assert_eq!(event.decode::<Status>().unwrap(), want);
    }

    #[test]
    fn decode_refuses_a_mismatched_type() {
        let event = Event {
            topic: STATUS.into(),
            offset: 0,
            timestamp: 0,
            payload: vec![],
            content_type: Some("application/json".into()),
        };
        assert!(event.decode::<Status>().is_err());
        // A content type naming another belmont message is refused too — the
        // reading is lenient about parameters, never about the name.
        let event = Event {
            content_type: Some(content_type::<protocol::Build>()),
            ..event
        };
        assert!(event.decode::<Status>().is_err());
    }

    /// The bound above the transport clears the transport's own, so no
    /// exchange deadline here can cut a reconnect running below it.
    #[test]
    fn the_outer_bound_clears_the_transports_reconnect_budget() {
        assert!(EXCHANGE > mesh::RECONNECT);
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

    /// One poll answer on the broker's wire: partition, the partition's head,
    /// the count, then the messages, offsets running from `from`.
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
        let err = log.drain("closure").await.unwrap_err();
        assert!(
            format!("{err:#}").contains("replaying `closure`"),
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
        let (events, next) = log.drain("closure").await.unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events.last().unwrap().offset, 1);
        assert_eq!(next, 2);
    }

    /// The case the guard must not break: nothing read at all, and the topic
    /// genuinely absent, is still an empty replay continuing at zero.
    #[tokio::test]
    async fn a_replay_of_an_unproduced_topic_is_empty() {
        let log = Scripted::log([Err(IggyError::Disconnected), Ok(Bytes::new())]);
        let (events, next) = log.drain("closure").await.unwrap();
        assert!(events.is_empty());
        assert_eq!(next, 0);
    }

    async fn scratch(broker: &fixture::Broker) -> Log {
        Log::open(
            At::Local(broker.addr.to_string()),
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
        for host in ["a", "b"] {
            log.publish(topic, &status(host)).await.unwrap();
        }

        let stream = log.consume(consumer, topic, Cursor::Resume).unwrap();
        futures_util::pin_mut!(stream);
        let first = stream.next().await.unwrap();
        log.commit(consumer, topic, first.offset).await.unwrap();

        let stream = log.consume(consumer, topic, Cursor::Resume).unwrap();
        futures_util::pin_mut!(stream);
        let second = stream.next().await.unwrap();
        assert_eq!(second.decode::<Status>().unwrap().host, "b");
    }

    #[tokio::test]
    async fn publish_then_drain() {
        let topic = "drain-test";
        let broker = fixture::Broker::start();
        let log = scratch(&broker).await;
        let published = status("a");
        log.publish(topic, &published).await.unwrap();

        let (events, next) = log.drain(topic).await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].decode::<Status>().unwrap(), published);
        assert_eq!(next, 1);
    }
}
