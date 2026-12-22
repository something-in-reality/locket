//! [`Iroh`], an endpoint on iroh: messages and their streams framed on QUIC streams.
//!
//! The endpoint accepts connections only from members ([`Admission`]). iroh's handshake hook
//! closes any other connection with [`REFUSED`], and a connection whose peer is no longer a
//! member is closed at its next stream.
//!
//! A message is one bidirectional QUIC stream on [`ALPN`], identified by that stream's id. The
//! caller writes the message's head (its value and number of streams) as one frame ([`codec`])
//! and finishes the stream. The handler writes the response, which has the same shape, and
//! finishes. Each stream a message carries is a separate unidirectional QUIC stream of frames,
//! opened by the side that writes it: its [`StreamName`], which names the message's stream and the
//! stream's index; then its chunks, none empty and each split into frames of at most [`FRAME`]
//! bytes; then an empty frame and how the stream ended. A stream is kept, its name read and the
//! rest unread, until its message's head is read, and is then passed to the message's pipe or
//! stopped. A message whose head is never read, such as the response to a call dropped before
//! the response's head arrives, is forgotten, and its streams are stopped. When a connection is
//! cut, every stream on it ends with [`Error::Cut`] converted to a [`schema::Error`], and every
//! message on it that is waiting for a response fails with [`Error::Cut`]. Arrivals are delivered
//! to the endpoint's [`Inbox`]. If a message there is not answered, its stream is reset.
//!
//! A member can keep at most [`CONNECTIONS`] connections open to the endpoint. Opening one more
//! closes the member's oldest connection with [`EVICTED`] ([`Accepted`]). The resources a member
//! can make the endpoint keep are then bounded by QUIC's own limits on each connection: [`STREAMS`]
//! streams in each direction, and [`WINDOW`] bytes received and unread; by the connection's
//! [`Heads`]: [`WINDOW`] bytes of heads read and not yet answered, with [`SLOT`] bytes for each
//! stream they declare that has not arrived, plus the one head being read;
//! and by each carried stream being read, which buffers the frame it reads, of at most [`FRAME`]
//! bytes, beside the window, and its name, of at most [`NAME`] bytes. A message's head is kept, and
//! its handler runs, until the message is answered or the caller stops waiting.
//!
//! A peer that lost its power, or was killed, closes nothing, and its connection looks open until
//! QUIC gives up on it, half a minute later. So a message is sent only on a connection whose peer has
//! just answered, or answers when asked ([`Peer::answers`]), and otherwise on a new one. It is sent
//! once, whichever connection takes it.
//!
//! Each task of a connection, the reading of each stream's name and of each response, the writing of
//! each stream, and the answering of each message, belongs to the connection's [`Tasks`]. Closing
//! the endpoint ends the tasks of each of its connections and waits for them to end; the tasks of a
//! connection the endpoint accepted also end once it accepts no more messages.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::future::{BoxFuture, Shared};
use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, SinkExt as _, StreamExt as _};
use identity::{EndpointId, RelayUrl};
use iroh::address_lookup::{self, AddressLookup, EndpointInfo, Item};
use iroh::endpoint::{
    AfterHandshakeOutcome, Connection, ConnectionError, EndpointHooks, QuicTransportConfig,
    ReadError, RecvStream, SendStream, Side, StreamId, VarInt, presets,
};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{EndpointAddr, RelayConfig, RelayMap, RelayMode, TransportAddr, Watcher as _};
use parking_lot::Mutex;
use schema::wire::{End, MessageHead, StreamName};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout};
use tokio_util::codec::{FramedRead, FramedWrite, LengthDelimitedCodec};

use crate::endpoint::{Admission, Builder, Inbox, Incoming, Members, Responder};
use crate::frame::{codec, count, frame, pieces, too_long, unframing};
use crate::{Error, FRAME, Message, Result};

/// The code with which a handler resets the stream of a message it leaves unanswered. A
/// handler whose response exceeds a limit resets the stream with that limit as its code instead,
/// which the caller reports as [`Error::Limit`].
const UNANSWERED: VarInt = VarInt::from_u32(0);

/// The ALPN of messages between endpoints.
const ALPN: &[u8] = schema::wire::ALPN;

/// The maximum time to wait for a connection to a peer.
const CONNECT: Duration = Duration::from_secs(30);

/// How long a peer that answered is taken to answer still, and how long one that is asked has to.
const QUIET: Duration = Duration::from_secs(1);

/// The number of bytes a peer can send on a connection before it waits for the endpoint to read
/// them: QUIC's receive window, the length of the longest frame. Also the maximum number of bytes
/// a connection keeps for heads read and not yet answered, and for the streams they declare that
/// have not arrived ([`SLOT`]). A connection reads one head at a time ([`Heads`]), so the bytes of
/// heads it keeps are at most `WINDOW` plus one frame of [`FRAME`] bytes.
pub(crate) const WINDOW: u32 = {
    assert!(FRAME <= u32::MAX as usize, "a window is at most 4 GiB");
    FRAME as u32
};

/// The bytes of a connection's window that each stream a head declares keeps until the stream
/// arrives: more than the stream's slot in the connection's table and its pipe take. A head with
/// no value declares at most `WINDOW / SLOT` streams.
pub(crate) const SLOT: u32 = 256;

/// The longest the frame of a head takes to arrive once its first byte has. A sender that stalls
/// within a head delays the next head on its connection by this much at most.
const HEAD: Duration = Duration::from_secs(10);

/// The maximum number of streams in each direction a peer can have open on one connection at a
/// time: QUIC's concurrent stream limit, which iroh sets to 100 by default. A stream opened
/// beyond the limit waits for another to end. Each read of the database from another host that waits
/// for an event keeps one open.
const STREAMS: u32 = 4096;

/// The maximum length of the frame of a [`StreamName`], in bytes: two postcard varints, a `u64`'s
/// of at most ten bytes and a `u32`'s of at most five.
const NAME: usize = 15;

/// The QUIC error code used to close a connection from a peer that is not a member.
const REFUSED: VarInt = VarInt::from_u32(1);

/// The maximum number of connections of one protocol a member can have open to the endpoint at a
/// time. This leaves ample room for a person's concurrent commands under the locket's key, and
/// for a kernel's connection together with the connection that replaces it when it reconnects.
/// The resources a member can make the endpoint keep are at most this many times those of one
/// connection.
const CONNECTIONS: usize = 8;

/// The QUIC error code used to close a member's oldest connection of a protocol once the member
/// opens one beyond [`CONNECTIONS`].
const EVICTED: VarInt = VarInt::from_u32(2);

/// An endpoint on iroh.
pub(crate) struct Iroh {
    endpoint: iroh::Endpoint,
    /// Accepts messages until the endpoint is closed.
    router: Mutex<Option<Router>>,
    inbox: Inbox,
    /// The peers the endpoint accepts connections from.
    admission: Admission,
    /// The message connection to each peer, connected or in progress, shared by all messages to
    /// that peer.
    peers: Mutex<HashMap<EndpointId, Connecting<Arc<Peer>>>>,
}

impl fmt::Debug for Iroh {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Iroh").field(&self.endpoint.id()).finish()
    }
}

/// A connection to a peer, shared by everything sent to that peer: in progress, connected, or
/// failed.
type Connecting<T> = Shared<BoxFuture<'static, std::result::Result<T, Unconnected>>>;

/// Returns the connection for `key` in `connections`: the one in progress, or the one connected and
/// for which `open` returns true. Otherwise returns the connection that `connect` creates, after
/// storing it in `connections`.
fn sharing<K, T>(
    connections: &Mutex<HashMap<K, Connecting<T>>>,
    key: K,
    open: impl Fn(&T) -> bool,
    connect: impl Future<Output = std::result::Result<T, Unconnected>> + Send + 'static,
) -> Connecting<T>
where
    K: Eq + std::hash::Hash,
    T: Clone,
{
    let mut connections = connections.lock();
    if let Some(connecting) = connections.get(&key) {
        let shared = match connecting.peek() {
            None => true,
            Some(Ok(connected)) => open(connected),
            Some(Err(_)) => false,
        };
        if shared {
            return connecting.clone();
        }
    }
    let connecting = connect.boxed().shared();
    connections.insert(key, connecting.clone());
    connecting
}

/// The reason a connection was not established.
#[derive(Debug, Clone)]
enum Unconnected {
    Connect(Arc<iroh::endpoint::ConnectError>),
    TimedOut,
}

impl Unconnected {
    /// Returns the error for a connection to `peer` that was not established.
    fn error(self, peer: EndpointId) -> Error {
        match self {
            Unconnected::Connect(source) if refused(&*source) => Error::Refused { peer },
            Unconnected::Connect(source) => Error::Connect { peer, source },
            Unconnected::TimedOut => Error::TimedOut {
                peer,
                bound: CONNECT,
            },
        }
    }
}

/// A message connection to a peer, the streams that arrive on it, and its tasks.
struct Peer {
    connection: Connection,
    streams: Arc<Streams>,
    /// The heads of the responses on the connection, each read by a task of its call.
    heads: Heads,
    /// When the peer last answered on the connection, or `None` once it was asked and did not.
    heard: Mutex<Option<Instant>>,
    tasks: Tasks,
}

impl Peer {
    /// Returns the peer for `connection`, and starts accepting the streams that arrive on it.
    fn new(connection: Connection) -> Peer {
        let tasks = Tasks::default();
        Peer {
            streams: Streams::accept(connection.clone(), &tasks),
            connection,
            heads: Heads::default(),
            heard: Mutex::new(Some(Instant::now())),
            tasks,
        }
    }

    /// Returns whether messages may be sent on the connection: it is open, and the peer has not left
    /// a question on it unanswered.
    fn open(&self) -> bool {
        self.connection.close_reason().is_none() && self.heard.lock().is_some()
    }

    /// Returns whether the peer answers on the connection. Asks it unless it answered within the last
    /// [`QUIET`], and waits as long: the question is a stream that names no message, which the peer
    /// stops as it reads it. An answer to anything else meanwhile is one too.
    ///
    /// A message to a peer that died less than [`QUIET`] after it answered is sent on the dead
    /// connection, and fails once QUIC gives up on it. A peer that is back at another address is
    /// reached only then too: until it is closed, iroh sends to the address the connection uses.
    async fn answers(&self) -> bool {
        let heard = *self.heard.lock();
        if heard.is_some_and(|heard| heard.elapsed() < QUIET) {
            return true;
        }
        let asked = async {
            let mut question = self.connection.open_uni().await.ok()?;
            question.write_all(&frame(&()).ok()?).await.ok()?;
            question.stopped().await.ok()
        };
        let answered = timeout(QUIET, asked).await.ok().flatten().is_some();
        let mut now = self.heard.lock();
        if answered {
            *now = Some(Instant::now());
        } else if *now == heard {
            *now = None;
        }
        now.is_some()
    }

    /// Sends `message` on the connection and returns the response. A task of the connection reads it,
    /// so that a caller's future that is kept without being polled holds up no other call; the task
    /// ends, and the peer's handler with it, once that future is dropped.
    async fn call(self: &Arc<Peer>, message: Message) -> Result<Message> {
        let peer = self.connection.remote_id();
        let connection = &self.connection;
        let head = framed(&MessageHead {
            value: message.value,
            streams: count(&message.streams)?,
        })?;
        let opened = connection.open_bi().await;
        let (mut send, recv) = opened.map_err(|source| closed(connection, peer, source))?;
        let id = send.id();
        let unread = self.streams.open(id);
        let written = send.write_all(&head).await;
        written.map_err(|source| closed(connection, peer, source))?;
        send.finish()
            .map_err(|source| closed(connection, peer, source))?;
        for (index, pipe) in (0..).zip(message.streams) {
            (self.tasks).spawn(send_stream(connection.clone(), id, index, pipe));
        }
        let (mut answer, answered) = oneshot::channel();
        let read = self.clone().read(recv, unread);
        self.tasks.spawn(async move {
            tokio::select! {
                read = read => drop(answer.send(read)),
                () = answer.closed() => {}
            }
        });
        let ended = |source| Err(closed(connection, peer, source));
        answered.await.unwrap_or_else(ended)
    }

    /// Reads the response to the message `unread` from `recv`.
    async fn read(self: Arc<Peer>, mut recv: RecvStream, unread: Unread) -> Result<Message> {
        let answer = self.heads.read(&mut recv).await;
        let (answer, _window, declared) = answer.map_err(|error| match error {
            Read::Cut(source) => match exceeded(&source) {
                Some(limit) => Error::Limit { limit },
                None => closed(&self.connection, self.connection.remote_id(), source),
            },
            Read::Frame(error) => error,
        })?;
        *self.heard.lock() = Some(Instant::now());
        Ok(Message {
            value: answer.value,
            streams: unread.read(answer.streams, declared),
        })
    }
}

/// The hook that rejects a connection from a peer that is not a member, once the handshake
/// identifies the peer.
#[derive(Debug)]
struct Refuse(Admission);

impl EndpointHooks for Refuse {
    fn after_handshake<'a>(
        &'a self,
        connection: &'a Connection,
    ) -> impl Future<Output = AfterHandshakeOutcome> + Send + 'a {
        let admitted = connection.side() == Side::Client || self.0.contains(connection.remote_id());
        let outcome = if admitted {
            AfterHandshakeOutcome::Accept
        } else {
            AfterHandshakeOutcome::Reject {
                error_code: REFUSED,
                reason: b"no member".to_vec(),
            }
        };
        std::future::ready(outcome)
    }
}

impl Iroh {
    /// Binds the endpoint configured by `builder`.
    ///
    /// # Errors
    ///
    /// [`Error::Bind`] if the endpoint cannot bind.
    pub(crate) async fn bind(builder: Builder) -> Result<Iroh> {
        let Builder {
            key,
            relay,
            port,
            #[cfg(feature = "test-utils")]
            loopback,
        } = builder;
        let admission = Admission::default();
        let transport = QuicTransportConfig::builder()
            .max_concurrent_bidi_streams(VarInt::from_u32(STREAMS))
            .max_concurrent_uni_streams(VarInt::from_u32(STREAMS))
            .receive_window(VarInt::from_u32(WINDOW))
            .build();
        let iroh = iroh::Endpoint::builder(presets::Minimal)
            .secret_key(key)
            .transport_config(transport)
            .hooks(Refuse(admission.clone()));
        #[cfg(feature = "test-utils")]
        if let Some(loopback) = loopback {
            let iroh = iroh
                .relay_mode(RelayMode::Disabled)
                .clear_ip_transports()
                .bind_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, port.unwrap_or(0))))
                .expect("loopback is a bind address")
                .address_lookup(loopback.lookup.clone());
            let endpoint = iroh.bind().await.map_err(|source| Error::Bind {
                port: port.unwrap_or(0),
                source: Box::new(source),
            })?;
            loopback.lookup.add_endpoint_info(endpoint.addr());
            return Ok(Iroh::new(endpoint, admission));
        }
        let relays = relays(relay.as_ref());
        let iroh = iroh
            .address_lookup(RelayLookup(relays.urls()))
            .relay_mode(RelayMode::Custom(relays));
        let iroh = match port {
            Some(port) => iroh
                .bind_addr(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))
                .expect("the unspecified address is a bind address"),
            None => iroh,
        };
        let endpoint = iroh.bind().await.map_err(|source| Error::Bind {
            port: port.unwrap_or(0),
            source: Box::new(source),
        })?;
        Ok(Iroh::new(endpoint, admission))
    }

    /// Returns an endpoint on `endpoint` that accepts messages from the members of `admission`.
    fn new(endpoint: iroh::Endpoint, admission: Admission) -> Iroh {
        let (arrived, inbox) = Inbox::new();
        let messages = Messages {
            arrived,
            admission: admission.clone(),
            accepted: Accepted::default(),
        };
        let router = Router::builder(endpoint.clone()).accept(ALPN, messages);
        Iroh {
            endpoint,
            router: Mutex::new(Some(router.spawn())),
            inbox,
            admission,
            peers: Mutex::default(),
        }
    }

    /// Returns the endpoint's id.
    pub(crate) fn id(&self) -> EndpointId {
        self.endpoint.id()
    }

    /// Accepts connections only from the peers in `members`.
    pub(crate) fn admit(&self, members: impl Members) {
        self.admission.set(members);
    }

    /// Returns the endpoint's IP addresses: the addresses of its interfaces, and the addresses its
    /// relays observe it at.
    pub(crate) fn addresses(&self) -> BTreeSet<IpAddr> {
        ips(&self.endpoint.addr())
    }

    /// Returns a stream of the endpoint's IP addresses: the current addresses, then each change.
    pub(crate) fn watch_addresses(&self) -> BoxStream<'static, BTreeSet<IpAddr>> {
        let addresses = self.endpoint.watch_addr().stream();
        addresses.map(|addr| ips(&addr)).boxed()
    }

    /// Closes the endpoint: its router stops accepting and ends the tasks of each connection it
    /// accepted, the tasks of each connection to a peer end, and its connections are closed.
    pub(crate) async fn close(&self) {
        let router = self.router.lock().take();
        if let Some(router) = router {
            drop(router.shutdown().await);
        }
        let peers: Vec<_> = (self.peers.lock().values())
            .filter_map(|connecting| connecting.peek()?.as_ref().ok().cloned())
            .collect();
        for peer in peers {
            peer.tasks.close().await;
        }
        self.endpoint.close().await;
    }

    /// Returns the next arrival, or `None` once the endpoint is closed.
    pub(crate) async fn accept(&self) -> Option<Incoming> {
        self.inbox.next().await
    }

    /// Sends `message` to `peer` and returns the response.
    pub(crate) async fn call(&self, peer: EndpointId, message: Message) -> Result<Message> {
        let mut connected = self.peer(peer).await.map_err(|error| error.error(peer))?;
        if !connected.answers().await {
            connected = self.peer(peer).await.map_err(|error| error.error(peer))?;
        }
        connected.call(message).await
    }

    /// Returns the message connection to `id`: the one that is open ([`Peer::open`]) or in progress,
    /// or a new one if none is open or the last attempt failed. What is on the old one goes on there.
    fn peer(&self, id: EndpointId) -> Connecting<Arc<Peer>> {
        let endpoint = self.endpoint.clone();
        let open = |peer: &Arc<Peer>| peer.open();
        let connect = async move {
            let connection = connect(&endpoint, id).await?;
            Ok(Arc::new(Peer::new(connection)))
        };
        sharing(&self.peers, id, open, connect)
    }
}

/// Connects `endpoint` to `peer` on [`ALPN`], waiting at most [`CONNECT`].
async fn connect(
    endpoint: &iroh::Endpoint,
    peer: EndpointId,
) -> std::result::Result<Connection, Unconnected> {
    match timeout(CONNECT, endpoint.connect(peer, ALPN)).await {
        Ok(Ok(connection)) => Ok(connection),
        Ok(Err(source)) => Err(Unconnected::Connect(Arc::new(source))),
        Err(_) => Err(Unconnected::TimedOut),
    }
}

/// Returns the error for a stream of `connection` to `peer` that failed with `source`:
/// [`Error::Refused`] if the peer closed the connection because this endpoint is not a member,
/// and [`Error::Cut`] otherwise.
fn closed(
    connection: &Connection,
    peer: EndpointId,
    source: impl std::error::Error + Send + Sync + 'static,
) -> Error {
    match connection.close_reason() {
        Some(reason) if refused(&reason) => Error::Refused { peer },
        _ => Error::cut(source),
    }
}

/// Returns whether `error`, or any error in its source chain, is a connection that the peer
/// closed because this endpoint is not a member.
fn refused(error: &(dyn std::error::Error + 'static)) -> bool {
    std::iter::successors(Some(error), |error| error.source()).any(|error| {
        matches!(
            error.downcast_ref::<ConnectionError>(),
            Some(ConnectionError::ApplicationClosed(close)) if close.error_code == REFUSED
        )
    })
}

/// Closes `connection` because its peer is not a member.
fn refuse(connection: &Connection) {
    connection.close(REFUSED, b"no member");
}

/// The connections each member has open to the endpoint, oldest first, at most [`CONNECTIONS`]
/// per member, each with its tasks. Clones share the connections.
#[derive(Clone, Default)]
struct Accepted(Arc<Mutex<HashMap<EndpointId, VecDeque<Open>>>>);

/// A connection a member has open to the endpoint, and its tasks.
type Open = (Connection, Tasks);

impl fmt::Debug for Accepted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Accepted").finish_non_exhaustive()
    }
}

impl Accepted {
    /// Adds `connection`, whose tasks are `tasks`, to its peer's connections, and closes the
    /// oldest with [`EVICTED`] if there are more than [`CONNECTIONS`]. The connection is tracked
    /// until the returned [`Tracked`] is dropped.
    fn track(&self, connection: &Connection, tasks: &Tasks) -> Tracked {
        let key = connection.remote_id();
        let evicted = {
            let mut accepted = self.0.lock();
            let connections = accepted.entry(key).or_default();
            connections.push_back((connection.clone(), tasks.clone()));
            if connections.len() > CONNECTIONS {
                connections.pop_front()
            } else {
                None
            }
        };
        if let Some((evicted, _)) = evicted {
            evicted.close(EVICTED, b"evicted");
        }
        Tracked {
            accepted: self.clone(),
            key,
            id: connection.stable_id(),
        }
    }

    /// Ends the tasks of every connection tracked, and waits for them to end.
    async fn close(&self) {
        let tasks: Vec<_> = (self.0.lock().values().flatten())
            .map(|(_, tasks)| tasks.clone())
            .collect();
        for tasks in tasks {
            tasks.close().await;
        }
    }
}

/// A connection tracked by [`Accepted`]. Dropping it removes the connection.
struct Tracked {
    accepted: Accepted,
    key: EndpointId,
    /// The connection's [`Connection::stable_id`].
    id: usize,
}

impl Drop for Tracked {
    fn drop(&mut self) {
        let mut accepted = self.accepted.0.lock();
        if let Some(connections) = accepted.get_mut(&self.key) {
            connections.retain(|(connection, _)| connection.stable_id() != self.id);
            if connections.is_empty() {
                accepted.remove(&self.key);
            }
        }
    }
}

/// The handler for [`ALPN`], which delivers each message on a member's connection to the
/// endpoint's inbox.
struct Messages {
    arrived: mpsc::Sender<Incoming>,
    admission: Admission,
    accepted: Accepted,
}

impl fmt::Debug for Messages {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Messages").finish_non_exhaustive()
    }
}

impl ProtocolHandler for Messages {
    /// Answers each message on `connection` until it closes, then ends the connection's tasks.
    async fn accept(&self, connection: Connection) -> std::result::Result<(), AcceptError> {
        let peer = connection.remote_id();
        let tasks = Tasks::default();
        let _tracked = self.accepted.track(&connection, &tasks);
        let streams = Streams::accept(connection.clone(), &tasks);
        let heads = Arc::new(Heads::default());
        while let Ok((send, recv)) = connection.accept_bi().await {
            if !self.admission.contains(peer) {
                refuse(&connection);
                break;
            }
            let unread = streams.open(recv.id());
            let answering = answer(
                self.arrived.clone(),
                connection.clone(),
                tasks.clone(),
                unread,
                heads.clone(),
                send,
                recv,
            );
            tasks.spawn(answering);
        }
        tasks.close().await;
        Ok(())
    }

    /// Ends the tasks of every connection accepted, before the router stops accepting messages
    /// and closes the connections.
    async fn shutdown(&self) {
        self.accepted.close().await;
    }
}

/// Sends the message read from `recv`, `unread`, to `arrived`, and writes the response it
/// receives to `send`, opening the response's streams on `connection`, each written by a task of
/// `tasks`. The message's head is read through `heads`, and keeps its bytes of their window until
/// the message is answered. If the head is not a valid frame, no response is sent. If the message
/// is not answered, `send` is reset. If the caller stops waiting, the message is dropped without
/// a response.
async fn answer(
    arrived: mpsc::Sender<Incoming>,
    connection: Connection,
    tasks: Tasks,
    unread: Unread,
    heads: Arc<Heads>,
    mut send: SendStream,
    mut recv: RecvStream,
) {
    let id = recv.id();
    let Ok((head, _held, declared)) = heads.read(&mut recv).await else {
        return;
    };
    let message = Message {
        value: head.value,
        streams: unread.read(head.streams, declared),
    };
    let (answer, answered) = oneshot::channel();
    let incoming = Incoming {
        peer: connection.remote_id(),
        message,
        responder: Responder::new(answer),
    };
    if arrived.send(incoming).await.is_err() {
        drop(send.reset(UNANSWERED));
        return;
    }
    let stopped = send.stopped();
    let answered = tokio::select! {
        answered = answered => answered.ok(),
        _ = stopped => return,
    };
    let Some(answered) = answered else {
        drop(send.reset(UNANSWERED));
        return;
    };
    let framed = count(&answered.streams).and_then(|streams| {
        framed(&MessageHead {
            value: answered.value,
            streams,
        })
    });
    let framed = match framed {
        Ok(framed) => framed,
        Err(error) => {
            drop(send.reset(limited(&error)));
            return;
        }
    };
    if send.write_all(&framed).await.is_err() || send.finish().is_err() {
        return;
    }
    for (index, pipe) in (0..).zip(answered.streams) {
        tasks.spawn(send_stream(connection.clone(), id, index, pipe));
    }
}

/// Returns the code with which a handler resets the stream of a message whose response it could
/// not send for `error`: the limit the response exceeds if `error` is [`Error::Limit`], and
/// [`UNANSWERED`] otherwise.
fn limited(error: &Error) -> VarInt {
    let limit = match error {
        Error::Limit { limit } => u64::try_from(*limit).ok(),
        _ => None,
    };
    limit
        .and_then(|limit| VarInt::from_u64(limit).ok())
        .unwrap_or(UNANSWERED)
}

/// Returns the limit that a response exceeded, if `error`, with which the read of the response's
/// head failed, is a handler's reset with a code other than [`UNANSWERED`] ([`limited`]).
fn exceeded(error: &io::Error) -> Option<usize> {
    match error.get_ref()?.downcast_ref::<ReadError>()? {
        ReadError::Reset(code) if *code != UNANSWERED => usize::try_from(code.into_inner()).ok(),
        _ => None,
    }
}

/// The reason a head was not read.
#[derive(Debug)]
pub(crate) enum Read {
    /// The stream failed or ended before its head, or its head did not arrive within [`HEAD`].
    Cut(io::Error),
    /// The head's frame is longer than [`FRAME`], or is not the postcard encoding of a head.
    Frame(Error),
}

/// The heads of the messages on one connection, in one direction. They are read one at a time:
/// each once its first byte arrives, within [`HEAD`]. Each keeps its bytes of the window of
/// [`WINDOW`] bytes until its message is answered, and [`SLOT`] bytes for each stream it declares
/// until the stream arrives ([`charge`]). The next head is read only once the window holds the
/// one before. The heads a connection keeps are therefore at most `WINDOW` bytes, with the slots
/// of their streams, plus the one being read, of at most [`FRAME`] bytes.
#[derive(Debug)]
pub(crate) struct Heads {
    /// Locked while a head's frame is read and its bytes of the window acquired.
    reading: tokio::sync::Mutex<()>,
    /// The bytes of the heads read and not yet answered.
    window: Arc<Semaphore>,
}

impl Default for Heads {
    fn default() -> Heads {
        Heads {
            reading: tokio::sync::Mutex::new(()),
            window: Arc::new(Semaphore::new(WINDOW as usize)),
        }
    }
}

impl Heads {
    /// Reads the frame of a head from `recv` once its first byte arrives, after the head before
    /// it, then acquires the head's [`charge`] from the window. Returns the head together with
    /// the acquired permit, split in two: the frame's bytes, and [`SLOT`] bytes for each stream
    /// the head declares. A head whose charge exceeds the window is refused with
    /// [`Error::Limit`], before anything is acquired.
    pub(crate) async fn read<R: AsyncRead + Unpin>(
        &self,
        mut recv: R,
    ) -> std::result::Result<(MessageHead, OwnedSemaphorePermit, OwnedSemaphorePermit), Read> {
        let mut first = [0; 1];
        recv.read_exact(&mut first).await.map_err(Read::Cut)?;
        let reading = self.reading.lock().await;
        let mut frames = FramedRead::new(io::Cursor::new(first).chain(recv), codec());
        let frame = match timeout(HEAD, frames.next()).await {
            Ok(Some(Ok(frame))) => frame,
            Ok(Some(Err(error))) if too_long(&error) => return Err(Read::Frame(unframing(error))),
            Ok(Some(Err(error))) => return Err(Read::Cut(error)),
            Ok(None) => return Err(Read::Cut(io::ErrorKind::UnexpectedEof.into())),
            Err(_) => return Err(Read::Cut(io::ErrorKind::TimedOut.into())),
        };
        let head: MessageHead =
            schema::decode(&frame).map_err(|error| Read::Frame(Error::Decode(error)))?;
        let charged = charge(frame.len(), head.streams).map_err(Read::Frame)?;
        let mut head_bytes = (self.window.clone())
            .acquire_many_owned(charged)
            .await
            .expect("a connection's window is never closed");
        drop(reading);
        let declared = (head_bytes.split(declared(head.streams)))
            .expect("a head's charge includes its streams'");
        Ok((head, head_bytes, declared))
    }
}

/// Returns the bytes of a connection's window that a head of `length` bytes, declaring `streams`
/// streams, keeps: its own bytes, and [`SLOT`] bytes for each stream.
///
/// # Errors
///
/// [`Error::Limit`] if they are more than [`WINDOW`] bytes.
pub(crate) fn charge(length: usize, streams: u32) -> Result<u32> {
    let charged = u64::try_from(length).map_or(u64::MAX, |length| {
        length.saturating_add(u64::from(streams) * u64::from(SLOT))
    });
    u32::try_from(charged)
        .ok()
        .filter(|charged| *charged <= WINDOW)
        .ok_or(Error::Limit {
            limit: WINDOW as usize,
        })
}

/// Returns the bytes of a connection's window that `streams` declared streams keep.
fn declared(streams: u32) -> usize {
    streams as usize * SLOT as usize
}

/// Returns the frame of `head`, the head of a message or of its response, as a connection reads
/// it.
///
/// # Errors
///
/// [`Error::Limit`] if the frame is longer than [`FRAME`] bytes, or if the head's [`charge`]
/// exceeds a connection's window.
pub(crate) fn framed(head: &MessageHead) -> Result<Bytes> {
    let framed = frame(head)?;
    let length = framed.len() - size_of::<u32>();
    charge(length, head.streams)?;
    Ok(framed)
}

/// Opens a stream on `connection`, named by the message's stream `id` and `index`, and writes
/// `pipe` to it ([`write_stream`]) until the pipe ends, the reader stops the stream, or the
/// connection closes, whichever is first. Drops the pipe then, so its producer stops even while
/// it has nothing to write. Finishes the stream once it is written.
async fn send_stream(
    connection: Connection,
    id: StreamId,
    index: u32,
    pipe: BoxStream<'static, schema::Result<Bytes>>,
) {
    let Ok(send) = connection.open_uni().await else {
        return;
    };
    let stopped = send.stopped();
    let name = StreamName {
        message: u64::from(id),
        index,
    };
    let mut frames = FramedWrite::new(send, codec());
    let written = tokio::select! {
        written = write_stream(&mut frames, name, pipe) => written.is_ok(),
        _ = stopped => false,
    };
    if written {
        drop(frames.into_inner().finish());
    }
}

/// Writes `pipe` to `frames` as a stream that a message carries: `name`, then each chunk of the
/// pipe that is not empty, split into frames of at most [`FRAME`] bytes, then an empty frame and
/// the postcard encoding of how the pipe ended.
///
/// # Errors
///
/// Returns the error writing a frame failed with.
pub(crate) async fn write_stream<W: AsyncWrite + Unpin>(
    frames: &mut FramedWrite<W, LengthDelimitedCodec>,
    name: StreamName,
    mut pipe: BoxStream<'static, schema::Result<Bytes>>,
) -> io::Result<()> {
    frames.send(Bytes::from(schema::encode(&name))).await?;
    let ended: End = loop {
        match pipe.next().await {
            Some(Ok(chunk)) => {
                for frame in pieces(chunk) {
                    frames.send(frame).await?;
                }
            }
            Some(Err(error)) => break Err(error),
            None => break Ok(()),
        }
    };
    frames.send(Bytes::new()).await?;
    frames.send(Bytes::from(schema::encode(&ended))).await
}

/// Returns a pipe of the chunks read from `frames`, a stream that a message carries, whose name
/// was read, as written by [`write_stream`]. The pipe ends with the error its writer ended it
/// with, or with [`Error::Cut`] if the stream is cut before its end.
pub(crate) fn chunks<R>(
    frames: FramedRead<R, LengthDelimitedCodec>,
) -> BoxStream<'static, schema::Result<Bytes>>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let chunks = stream::unfold(Some(frames), |frames| async move {
        let mut frames = frames?;
        let ended: End = match frames.next().await {
            Some(Ok(chunk)) if !chunk.is_empty() => {
                return Some((Ok(chunk.freeze()), Some(frames)));
            }
            Some(Ok(_)) => match frames.next().await {
                Some(Ok(ended)) => schema::decode::<End>(&ended)
                    .unwrap_or_else(|error| Err(Error::Decode(error).into())),
                Some(Err(error)) => Err(unframing(error).into()),
                None => Err(cut()),
            },
            Some(Err(error)) => Err(unframing(error).into()),
            None => Err(cut()),
        };
        ended.err().map(|error| (Err(error), None))
    });
    Box::pin(chunks)
}

/// Returns the error of a stream that ended before its end was written.
fn cut() -> schema::Error {
    Error::cut(io::Error::from(io::ErrorKind::UnexpectedEof)).into()
}

/// A stream that a message carries, whose name was read.
type Frames = FramedRead<RecvStream, LengthDelimitedCodec>;

/// The streams that arrive on a connection, each kept until its message's head is read.
struct Streams {
    /// `None` once the connection is closed.
    slots: Mutex<Option<Slots<Frames>>>,
}

/// The streams `F` of a connection, keyed by their message's stream id and their index, and the
/// messages whose head has not been read.
#[derive(Debug)]
pub(crate) struct Slots<F> {
    /// Each stream that is expected, or that arrived before its message's head was read.
    streams: BTreeMap<(u64, u32), Slot<F>>,
    /// The opened messages whose head has not been read.
    unread: BTreeSet<u64>,
    /// The index of the next bidirectional stream each side opens, indexed by [`Side`].
    next: [u64; 2],
}

impl<F> Default for Slots<F> {
    fn default() -> Slots<F> {
        Slots {
            streams: BTreeMap::new(),
            unread: BTreeSet::new(),
            next: [0; 2],
        }
    }
}

/// A stream that is expected or has arrived.
#[derive(Debug)]
enum Slot<F> {
    /// The stream's receiver, and the stream's bytes of its connection's window.
    Expected(oneshot::Sender<F>, Option<OwnedSemaphorePermit>),
    Arrived(F),
}

impl<F> Slots<F> {
    /// Returns whether a stream of the message `id` may arrive before the message's head is
    /// read: true if the message is opened and its head is unread, or if it is not yet opened.
    fn unread(&self, id: StreamId) -> bool {
        let opened = id.index() < self.next[id.initiator() as usize];
        !opened || self.unread.contains(&u64::from(id))
    }

    /// Records that the message on the bidirectional stream `id` is open and its head is unread.
    pub(crate) fn open(&mut self, id: StreamId) {
        let next = &mut self.next[id.initiator() as usize];
        *next = (*next).max(id.index() + 1);
        self.unread.insert(u64::from(id));
    }

    /// Sends `recv`, the stream `index` of the message `id`, to the receiver that expects it. If
    /// none expects it, keeps it if the message's head is unread, and drops it otherwise.
    pub(crate) fn arrive(&mut self, id: u64, index: u32, recv: F) {
        match self.streams.remove(&(id, index)) {
            Some(Slot::Expected(sender, _declared)) => drop(sender.send(recv)),
            Some(Slot::Arrived(_)) => {}
            None => {
                let Ok(message) = VarInt::from_u64(id).map(StreamId::from) else {
                    return;
                };
                if self.unread(message) {
                    self.streams.insert((id, index), Slot::Arrived(recv));
                }
            }
        }
    }

    /// Records that the head of the message `id` was read and declares `count` streams, and
    /// returns a receiver of each, which receives its stream once the stream arrives. Each
    /// stream that has not arrived keeps [`SLOT`] bytes of `declared` until it does. Every other
    /// kept stream of the message is dropped.
    pub(crate) fn read(
        &mut self,
        id: u64,
        count: u32,
        mut declared: Option<OwnedSemaphorePermit>,
    ) -> Vec<oneshot::Receiver<F>> {
        let receivers = (0..count).map(|index| {
            let (sender, receiver) = oneshot::channel();
            let slot = declared
                .as_mut()
                .and_then(|declared| declared.split(SLOT as usize));
            match self.streams.remove(&(id, index)) {
                Some(Slot::Arrived(recv)) => drop(sender.send(recv)),
                _ => {
                    self.streams
                        .insert((id, index), Slot::Expected(sender, slot));
                }
            }
            receiver
        });
        let receivers = receivers.collect();
        self.unread.remove(&id);
        let unclaimed = self.streams.range((id, count)..=(id, u32::MAX));
        let unclaimed: Vec<_> = unclaimed.map(|(key, _)| *key).collect();
        for key in unclaimed {
            self.streams.remove(&key);
        }
        receivers
    }

    /// Returns the bytes of their connection's window that the streams expected keep.
    #[cfg(fuzzing)]
    pub(crate) fn declared(&self) -> usize {
        let declared = self.streams.values().map(|slot| match slot {
            Slot::Expected(_, Some(declared)) => declared.num_permits(),
            Slot::Expected(_, None) | Slot::Arrived(_) => 0,
        });
        declared.sum()
    }

    /// Returns whether a stream of the message `id` is kept, or its head is unread.
    #[cfg(fuzzing)]
    pub(crate) fn keeps(&self, id: u64) -> bool {
        let mut kept = self.streams.range((id, 0)..=(id, u32::MAX));
        self.unread.contains(&id) || kept.any(|(_, slot)| matches!(slot, Slot::Arrived(_)))
    }
}

impl Streams {
    /// Returns the streams of `connection`, accepting each as it arrives, and reading its name,
    /// in a task of `tasks`, until the connection closes or the tasks end. Then each expected
    /// stream ends with an error.
    fn accept(connection: Connection, tasks: &Tasks) -> Arc<Streams> {
        let streams = Arc::new(Streams {
            slots: Mutex::new(Some(Slots::default())),
        });
        let accepting = Accepting(streams.clone());
        let named = tasks.clone();
        tasks.spawn(async move {
            while let Ok(recv) = connection.accept_uni().await {
                let streams = accepting.0.clone();
                named.spawn(async move {
                    let mut frames = FramedRead::new(recv, codec());
                    if let Some(name) = name(&mut frames).await {
                        streams.arrive(name.message, name.index, frames);
                    }
                });
            }
        });
        streams
    }

    /// Records that the message on the bidirectional stream `id` is open and its head is unread,
    /// and returns the message, whose streams are kept until it is read or dropped.
    fn open(self: &Arc<Streams>, id: StreamId) -> Unread {
        if let Some(slots) = self.slots.lock().as_mut() {
            slots.open(id);
        }
        Unread {
            streams: Some(self.clone()),
            id,
        }
    }

    /// Sends `recv`, the stream `index` of the message `id`, to the pipe that expects it. If no
    /// pipe expects it, keeps it if the message's head is unread, and stops it otherwise.
    fn arrive(&self, id: u64, index: u32, recv: Frames) {
        if let Some(slots) = self.slots.lock().as_mut() {
            slots.arrive(id, index, recv);
        }
    }

    /// Records that the head of the message `id` was read and declares `count` streams, and
    /// returns a pipe for each. A pipe reads its stream once the stream arrives, and ends with an
    /// error if the connection closes first. Each stream that has not arrived keeps its bytes of
    /// `declared` ([`Slots::read`]). Every other kept stream of the message is stopped.
    fn read(
        &self,
        id: StreamId,
        count: u32,
        declared: Option<OwnedSemaphorePermit>,
    ) -> Vec<BoxStream<'static, schema::Result<Bytes>>> {
        let receivers = match self.slots.lock().as_mut() {
            Some(slots) => slots.read(u64::from(id), count, declared),
            None => (0..count).map(|_| oneshot::channel().1).collect(),
        };
        receivers.into_iter().map(pipe).collect()
    }
}

/// The streams of a connection while it accepts them. Dropping it, as the accepting ends or its
/// task is ended, ends each expected stream with an error.
struct Accepting(Arc<Streams>);

impl Drop for Accepting {
    fn drop(&mut self) {
        *self.0.slots.lock() = None;
    }
}

/// The tasks of one connection: the reading of each stream's name and of each response, the writing
/// of each stream, and the answering of each message. Each runs until it ends or the tasks are closed
/// ([`Tasks::close`]); once the last clone is dropped, those still running are aborted. Clones
/// share the tasks.
#[derive(Clone)]
struct Tasks(Arc<Mutex<Option<JoinSet<()>>>>);

impl Default for Tasks {
    fn default() -> Tasks {
        Tasks(Arc::new(Mutex::new(Some(JoinSet::new()))))
    }
}

impl Tasks {
    /// Runs `task` until it ends or the tasks are closed; once they are closed, drops it. Forgets
    /// each task that has ended.
    fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        if let Some(tasks) = self.0.lock().as_mut() {
            while tasks.try_join_next().is_some() {}
            tasks.spawn(task);
        }
    }

    /// Aborts every task and waits for each to end. A task spawned later is dropped.
    async fn close(&self) {
        let tasks = self.0.lock().take();
        if let Some(mut tasks) = tasks {
            tasks.shutdown().await;
        }
    }
}

/// Reads the name of a stream that a message carries from `frames`, a frame of at most [`NAME`]
/// bytes, and leaves `frames` reading frames of at most [`FRAME`] bytes. Returns `None` if the
/// stream ends first, or its first frame is not the name of a stream.
pub(crate) async fn name<R: AsyncRead + Unpin>(
    frames: &mut FramedRead<R, LengthDelimitedCodec>,
) -> Option<StreamName> {
    frames.decoder_mut().set_max_frame_length(NAME);
    let name = frames.next().await;
    frames.decoder_mut().set_max_frame_length(FRAME);
    schema::decode(&name?.ok()?).ok()
}

/// A message on a connection whose head is unread. Its streams that arrive are kept until its
/// head is read ([`Unread::read`]). Dropping it unread forgets the message: each stream of it that
/// is kept is stopped, and so is each that arrives later.
struct Unread {
    /// `None` once the head is read.
    streams: Option<Arc<Streams>>,
    /// The message's bidirectional stream.
    id: StreamId,
}

impl Unread {
    /// Records that the message's head was read and declares `count` streams, and returns a pipe
    /// for each ([`Streams::read`]), each stream keeping its bytes of `declared` until it arrives.
    fn read(
        mut self,
        count: u32,
        declared: OwnedSemaphorePermit,
    ) -> Vec<BoxStream<'static, schema::Result<Bytes>>> {
        let streams = self
            .streams
            .take()
            .expect("a message is read once, as it is consumed");
        streams.read(self.id, count, Some(declared))
    }
}

impl Drop for Unread {
    /// Forgets the message unless its head was read, as a head that declares no streams does.
    fn drop(&mut self) {
        if let Some(streams) = self.streams.take() {
            drop(streams.read(self.id, 0, None));
        }
    }
}

/// Returns a pipe of the stream that `receiver` receives. The pipe reads the stream once it
/// arrives, and ends with an error if the connection closes first.
pub(crate) fn pipe<R>(
    receiver: oneshot::Receiver<FramedRead<R, LengthDelimitedCodec>>,
) -> BoxStream<'static, schema::Result<Bytes>>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let chunks = stream::once(receiver).flat_map(|received| match received {
        Ok(frames) => chunks(frames).left_stream(),
        Err(_) => {
            let closed = io::Error::new(io::ErrorKind::ConnectionAborted, "closed");
            stream::iter([Err(Error::cut(closed).into())]).right_stream()
        }
    });
    Box::pin(chunks)
}

/// Returns iroh's relays, as configured by its preset `N0`, plus `relay` if it is `Some`.
fn relays(relay: Option<&RelayUrl>) -> RelayMap {
    let relays = iroh::endpoint::default_relay_mode().relay_map();
    if let Some(relay) = relay {
        relays.insert(relay.clone(), Arc::new(RelayConfig::from(relay.clone())));
    }
    relays
}

/// The address lookup that uses an endpoint's relays. A peer uses one of them as its home relay,
/// and iroh sends a connection's first packets through each of the peer's relays until one
/// responds.
#[derive(Debug)]
struct RelayLookup(Vec<RelayUrl>);

impl AddressLookup for RelayLookup {
    /// Resolves `endpoint` to its id at each of the relays.
    fn resolve(
        &self,
        endpoint: EndpointId,
    ) -> Option<BoxStream<'static, std::result::Result<Item, address_lookup::Error>>> {
        let relays = self.0.iter().cloned().map(TransportAddr::Relay);
        let address = EndpointAddr::from_parts(endpoint, relays);
        let item = Item::new(EndpointInfo::from(address), "relay_lookup", None);
        Some(stream::iter([Ok(item)]).boxed())
    }
}

/// Endpoints on loopback that discover each other within the process, with no relay. Clones
/// refer to the same set of endpoints.
#[cfg(feature = "test-utils")]
#[derive(Debug, Clone)]
pub struct Loopback {
    lookup: address_lookup::memory::MemoryLookup,
}

#[cfg(feature = "test-utils")]
impl Default for Loopback {
    fn default() -> Loopback {
        Loopback {
            lookup: address_lookup::memory::MemoryLookup::new(),
        }
    }
}

/// Returns the IP addresses of `addr`.
fn ips(addr: &EndpointAddr) -> BTreeSet<IpAddr> {
    addr.ip_addrs().map(SocketAddr::ip).collect()
}

#[cfg(test)]
#[cfg(feature = "test-utils")]
mod tests {
    use std::assert_matches;

    use identity::SecretKey;

    use super::*;

    /// The longest a test waits on one step, in real time: a step on loopback takes milliseconds.
    const STEP: Duration = Duration::from_secs(10);

    /// Returns an endpoint on `loopback` with the key whose every byte is `byte`, which admits `members`.
    async fn bound(loopback: &Loopback, byte: u8, members: impl Members) -> Iroh {
        let key = SecretKey::from_bytes(&[byte; 32]);
        let builder = crate::Endpoint::builder(key).loopback(loopback);
        let bound = timeout(STEP, Iroh::bind(builder)).await;
        let iroh = bound
            .expect("the endpoint binds in time")
            .expect("the endpoint binds");
        iroh.admit(members);
        iroh
    }

    /// Returns the chunks that arrive on `chunks`.
    fn received(
        chunks: mpsc::Receiver<schema::Result<Bytes>>,
    ) -> BoxStream<'static, schema::Result<Bytes>> {
        let next = |mut chunks: mpsc::Receiver<_>| async { Some((chunks.recv().await?, chunks)) };
        stream::unfold(chunks, next).boxed()
    }

    /// Responds to each message `iroh` receives with the message's own value.
    fn echo(iroh: Arc<Iroh>) {
        tokio::spawn(async move {
            while let Some(incoming) = iroh.accept().await {
                incoming
                    .responder
                    .respond(Message::from(incoming.message.value));
            }
        });
    }

    /// The name of the streams of the tests of [`write_stream`] and [`chunks`].
    const NAMED: StreamName = StreamName {
        message: 0,
        index: 0,
    };

    /// Returns the bytes that [`write_stream`] writes of `pipe`.
    async fn written(pipe: Vec<schema::Result<Bytes>>) -> Vec<u8> {
        let mut frames = FramedWrite::new(Vec::new(), codec());
        let pipe = stream::iter(pipe).boxed();
        let written = write_stream(&mut frames, NAMED, pipe).await;
        written.expect("the stream is written");
        frames.into_inner()
    }

    /// Returns the chunks of `bytes`, a stream that a message carries, read after its name.
    async fn read(bytes: &[u8]) -> Vec<schema::Result<Bytes>> {
        let mut frames = FramedRead::new(io::Cursor::new(bytes.to_vec()), codec());
        let name = frames.next().await;
        let name = name.and_then(|name| schema::decode::<StreamName>(&name.ok()?).ok());
        assert_eq!(name, Some(NAMED));
        chunks(frames).collect().await
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_reads_one_head_at_a_time_each_for_at_most_its_bound() {
        use tokio::io::AsyncWriteExt as _;

        let heads = Heads::default();
        let (stalled, mut stalling) = tokio::io::duplex(64);
        let written = stalling.write_all(&[0]).await;
        written.expect("the first byte of a head is written");
        let (next, mut sending) = tokio::io::duplex(64);
        let head = MessageHead {
            value: vec![1],
            streams: 0,
        };
        let framed = frame(&head).expect("a head is framed");
        let written = sending.write_all(&framed).await;
        written.expect("the next head is written");
        let started = Instant::now();
        let (stalled, (next, waited)) = tokio::join!(heads.read(stalled), async {
            (heads.read(next).await, started.elapsed())
        });
        assert_matches!(stalled, Err(Read::Cut(error)) if error.kind() == io::ErrorKind::TimedOut);
        assert_matches!(next, Ok((read, ..)) if read == head);
        assert_eq!(waited, HEAD);
    }

    #[tokio::test]
    async fn a_stream_ends_with_its_writers_error_unchanged() {
        let refused = schema::Error::Reject("refused".into());
        let pipe = vec![Ok(Bytes::from_static(b"chunk")), Err(refused.clone())];
        let read = read(&written(pipe).await).await;
        assert_eq!(read, [Ok(Bytes::from_static(b"chunk")), Err(refused)]);
    }

    #[tokio::test]
    async fn a_stream_cut_before_its_end_ends_cut() {
        let bytes = written(vec![Ok(Bytes::from_static(b"chunk"))]).await;
        let name = frame(&NAMED).expect("a name is framed").len();
        for cut in name..bytes.len() {
            let read = read(&bytes[..cut]).await;
            assert_matches!(
                read.last(),
                Some(Err(schema::Error::Retry(_))),
                "cut at {cut}"
            );
        }
    }

    #[tokio::test]
    async fn a_chunk_longer_than_a_frame_crosses_as_several_frames() {
        let chunk = Bytes::from(vec![7; FRAME + 1]);
        let read = read(&written(vec![Ok(chunk.clone())]).await).await;
        let lengths: Vec<usize> = read.iter().flatten().map(Bytes::len).collect();
        assert_eq!(lengths, [FRAME, 1]);
        let read: schema::Result<Vec<Bytes>> = read.into_iter().collect();
        assert_eq!(read.map(|chunks| chunks.concat()), Ok(chunk.to_vec()));
    }

    #[tokio::test]
    async fn a_peer_that_is_no_member_is_refused_at_the_connection() {
        let loopback = Loopback::default();
        let a = bound(&loopback, 1, |_| false).await;
        let b = Arc::new(bound(&loopback, 2, |_| false).await);
        echo(b.clone());
        let refused = timeout(STEP, a.call(b.id(), Message::from(vec![1]))).await;
        let refused = refused.expect("the call is refused in time");
        assert_matches!(refused, Err(Error::Refused { peer }) if peer == b.id());
        let member = a.id();
        b.admit(move |peer| peer == member);
        let called = timeout(STEP, a.call(b.id(), Message::from(vec![1]))).await;
        let called = called.expect("the call is answered in time");
        assert_matches!(called, Ok(Message { value, .. }) if value == [1]);
    }

    #[tokio::test]
    async fn sessions_opened_at_once_share_one_connection_and_all_stay_open() {
        const SESSIONS: u8 = 20;
        let loopback = Loopback::default();
        let a = Arc::new(bound(&loopback, 1, |_| false).await);
        let member = a.id();
        let b = Arc::new(bound(&loopback, 2, move |peer| peer == member).await);
        let serving = Arc::clone(&b);
        tokio::spawn(async move {
            while let Some(incoming) = serving.accept().await {
                incoming.responder.respond(incoming.message);
            }
        });
        let opened = (0..SESSIONS).map(|session| {
            let (a, b) = (Arc::clone(&a), b.id());
            async move {
                let (typed, typing) = mpsc::channel(1);
                let input = received(typing);
                let message = Message {
                    value: vec![session],
                    streams: vec![input],
                };
                let answer = a.call(b, message).await.expect("a session");
                assert_eq!(answer.value, [session]);
                (typed, answer.streams)
            }
        });
        let opened = timeout(STEP, futures::future::join_all(opened)).await;
        let mut sessions = opened.expect("the sessions open in time");
        for (session, (typed, shown)) in (0..).zip(&mut sessions) {
            let key = Bytes::from(vec![session]);
            typed.send(Ok(key.clone())).await.expect("a key is typed");
            let echo = timeout(STEP, shown[0].next()).await;
            assert_eq!(echo.expect("the key is echoed in time"), Some(Ok(key)));
        }
        assert_eq!(a.peers.lock().len(), 1);
    }

    #[tokio::test]
    async fn a_member_removed_is_refused_at_its_next_stream() {
        let loopback = Loopback::default();
        let a = bound(&loopback, 1, |_| false).await;
        let member = a.id();
        let b = Arc::new(bound(&loopback, 2, move |peer| peer == member).await);
        echo(b.clone());
        let called = timeout(STEP, a.call(b.id(), Message::from(vec![1]))).await;
        let called = called.expect("the call is answered in time");
        assert_matches!(called, Ok(Message { value, .. }) if value == [1]);
        b.admit(|_| false);
        let refused = timeout(STEP, a.call(b.id(), Message::from(vec![2]))).await;
        let refused = refused.expect("the call is refused in time");
        assert_matches!(refused, Err(Error::Refused { peer }) if peer == b.id());
    }

    #[tokio::test]
    async fn callers_that_connect_at_once_share_one_connection() {
        let connections = Mutex::new(HashMap::new());
        let connects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let connect = || {
            let connects = connects.clone();
            async move {
                tokio::task::yield_now().await;
                Ok(connects.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
            }
        };
        let first = sharing(&connections, (), |_| true, connect());
        let second = sharing(&connections, (), |_| true, connect());
        assert_eq!((first.await.ok(), second.await.ok()), (Some(0), Some(0)));
        let reused = sharing(&connections, (), |_| true, connect());
        assert_eq!(reused.await.ok(), Some(0));
        let closed = sharing(&connections, (), |_| false, connect());
        assert_eq!(closed.await.ok(), Some(1));
    }

    /// Returns `a`'s message connection to `b`, which admits `a` and echoes its messages, after
    /// one message has been answered on it.
    async fn connected(a: &Iroh, b: EndpointId) -> Arc<Peer> {
        let called = timeout(STEP, a.call(b, Message::from(vec![1]))).await;
        assert_matches!(called, Ok(Ok(_)), "the call is answered in time");
        let peer = timeout(STEP, a.peer(b)).await;
        let Ok(Ok(peer)) = peer else {
            panic!("the connection is open in time");
        };
        peer
    }

    /// Returns a new message connection from `a` to `b`, after one message has been answered on
    /// it.
    async fn another(a: &Iroh, b: EndpointId) -> Arc<Peer> {
        let connection = timeout(STEP, connect(&a.endpoint, b)).await;
        let Ok(Ok(connection)) = connection else {
            panic!("a second connection opens in time");
        };
        let peer = Arc::new(Peer::new(connection));
        let called = timeout(STEP, peer.call(Message::from(vec![2]))).await;
        let called = called.expect("the call is answered in time");
        assert_matches!(called, Ok(Message { value, .. }) if value == [2]);
        peer
    }

    /// Returns two endpoints on `loopback`. The second admits the first and echoes its messages.
    async fn pair(loopback: &Loopback) -> (Iroh, Arc<Iroh>) {
        let a = bound(loopback, 1, |_| false).await;
        let member = a.id();
        let b = Arc::new(bound(loopback, 2, move |peer| peer == member).await);
        echo(b.clone());
        (a, b)
    }

    #[tokio::test]
    async fn a_peer_that_was_killed_answers_again_once_it_is_back() {
        let loopback = Loopback::default();
        let a = bound(&loopback, 1, |_| false).await;
        let member = a.id();
        // A runtime of its own, whose end closes no connection, as the end of a killed program.
        let start = |port: Option<u16>| {
            let runtime = tokio::runtime::Runtime::new().expect("a runtime");
            let key = SecretKey::from_bytes(&[2; 32]);
            let builder = crate::Endpoint::builder(key).loopback(&loopback).port(port);
            let started = runtime.spawn(async move {
                let b = Iroh::bind(builder).await.expect("the endpoint binds");
                b.admit(move |peer| peer == member);
                let at = (b.id(), b.endpoint.bound_sockets()[0].port());
                echo(Arc::new(b));
                at
            });
            (runtime, started)
        };
        let (runtime, started) = start(None);
        let (b, port) = started.await.expect("the peer starts");
        let old = connected(&a, b).await;
        let killed = tokio::task::spawn_blocking(|| drop(runtime)).await;
        killed.expect("the peer ends");
        let (runtime, started) = start(Some(port));
        started.await.expect("the peer starts again");
        tokio::time::sleep(QUIET).await;
        assert!(old.open(), "nobody has noticed");
        let called = timeout(QUIET * 2, a.call(b, Message::from(vec![3]))).await;
        let called = called.expect("the peer answers within two seconds");
        assert_matches!(called, Ok(Message { value, .. }) if value == [3]);
        assert!(!old.open());
        runtime.shutdown_background();
    }

    #[tokio::test]
    async fn two_connections_of_one_member_both_stay_open_and_both_answer() {
        let loopback = Loopback::default();
        let (a, b) = pair(&loopback).await;
        let first = connected(&a, b.id()).await;
        let second = another(&a, b.id()).await;
        let called = timeout(STEP, first.call(Message::from(vec![3]))).await;
        let called = called.expect("the first connection answers in time");
        assert_matches!(called, Ok(Message { value, .. }) if value == [3]);
        let called = timeout(STEP, second.call(Message::from(vec![4]))).await;
        let called = called.expect("the second connection answers in time");
        assert_matches!(called, Ok(Message { value, .. }) if value == [4]);
        assert!(first.connection.close_reason().is_none());
        assert!(second.connection.close_reason().is_none());
    }

    #[tokio::test]
    async fn a_members_connection_past_the_bound_closes_its_oldest() {
        let loopback = Loopback::default();
        let (a, b) = pair(&loopback).await;
        let first = connected(&a, b.id()).await;
        let mut others = Vec::new();
        for _ in 0..CONNECTIONS {
            others.push(another(&a, b.id()).await);
        }
        let closed = timeout(STEP, first.connection.closed()).await;
        let closed = closed.expect("the oldest connection closes in time");
        assert_matches!(
            closed,
            ConnectionError::ApplicationClosed(close) if close.error_code == EVICTED
        );
        assert!(
            others
                .iter()
                .all(|other| other.connection.close_reason().is_none())
        );
        let called = timeout(STEP, a.call(b.id(), Message::from(vec![5]))).await;
        let called = called.expect("the call is answered in time");
        assert_matches!(called, Ok(Message { value, .. }) if value == [5]);
    }

    #[tokio::test]
    async fn a_members_stream_naming_a_message_already_answered_is_not_held() {
        let loopback = Loopback::default();
        let a = bound(&loopback, 1, |_| false).await;
        let member = a.id();
        let b = Arc::new(bound(&loopback, 2, move |peer| peer == member).await);
        echo(b.clone());
        let peer = connected(&a, b.id()).await;
        let answered = StreamId::new(Side::Client, iroh::endpoint::Dir::Bi, 0);
        let send = timeout(STEP, peer.connection.open_uni()).await;
        let mut send = send
            .expect("a stream opens in time")
            .expect("a stream opens");
        let name = StreamName {
            message: u64::from(answered),
            index: 0,
        };
        let name = frame(&name).expect("a name is framed");
        let written = timeout(STEP, send.write_all(&name)).await;
        written
            .expect("the name is written in time")
            .expect("the name is written");
        let stopped = timeout(STEP, send.stopped()).await;
        let stopped = stopped.expect("the stream is stopped in time");
        assert_matches!(stopped, Ok(Some(_)));
    }

    /// Returns an endpoint on `loopback` with the key whose every byte is `byte`, which accepts
    /// connections on [`ALPN`] and runs no handler, so that a test writes what a peer sends.
    async fn raw(loopback: &Loopback, byte: u8) -> iroh::Endpoint {
        let bound = iroh::Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::from_bytes(&[byte; 32]))
            .alpns(vec![ALPN.to_vec()])
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .expect("loopback is a bind address")
            .address_lookup(loopback.lookup.clone())
            .bind();
        let endpoint = timeout(STEP, bound).await;
        let endpoint = endpoint
            .expect("the endpoint binds in time")
            .expect("the endpoint binds");
        loopback.lookup.add_endpoint_info(endpoint.addr());
        endpoint
    }

    /// Opens a stream on `connection` named by the message `id` and `index`, and writes its name.
    async fn named(connection: &Connection, id: StreamId, index: u32) -> SendStream {
        let send = timeout(STEP, connection.open_uni()).await;
        let mut send = send
            .expect("a stream opens in time")
            .expect("a stream opens");
        let name = StreamName {
            message: u64::from(id),
            index,
        };
        let name = frame(&name).expect("a name is framed");
        let written = timeout(STEP, send.write_all(&name)).await;
        written
            .expect("the name is written in time")
            .expect("the name is written");
        send
    }

    /// Returns the number of streams of the message `id` that `streams` expects or keeps, plus one
    /// if it keeps the message's head unread.
    fn kept(streams: &Streams, id: StreamId) -> usize {
        let id = u64::from(id);
        let slots = streams.slots.lock();
        slots.as_ref().map_or(0, |slots| {
            let streams = slots.streams.range((id, 0)..=(id, u32::MAX)).count();
            streams + usize::from(slots.unread.contains(&id))
        })
    }

    /// Returns `a`'s connection to `b`, an endpoint without a handler ([`raw`]), and `b`'s side of it.
    async fn by_hand(a: &Iroh, b: &iroh::Endpoint) -> (Arc<Peer>, Connection) {
        let accepting = async {
            let incoming = b.accept().await.expect("the endpoint accepts");
            incoming.await.expect("the connection is accepted")
        };
        let (connection, accepted) = timeout(STEP, async {
            tokio::join!(connect(&a.endpoint, b.id()), accepting)
        })
        .await
        .expect("the connection opens in time");
        let peer = Peer::new(connection.expect("the connection opens"));
        (Arc::new(peer), accepted)
    }

    #[tokio::test]
    async fn a_call_that_is_no_longer_polled_holds_up_no_other() {
        let loopback = Loopback::default();
        let a = bound(&loopback, 1, |_| false).await;
        let b = raw(&loopback, 2).await;
        let (peer, accepted) = by_hand(&a, &b).await;
        let answer = frame(&MessageHead {
            value: vec![7],
            streams: 0,
        });
        let answer = answer.expect("a head is framed");
        // Answers the next message with the first `sent` bytes of the answer.
        let answered = async |sent: usize| {
            let message = accepted.accept_bi().await;
            let (mut send, mut recv) = message.expect("the message arrives");
            let head = recv.read_to_end(FRAME).await;
            head.expect("the head arrives");
            let written = send.write_all(&answer[..sent]).await;
            written.expect("the answer is written");
            send
        };
        let mut kept = Box::pin(peer.call(Message::from(vec![1])));
        let mut first = tokio::select! {
            _ = &mut kept => panic!("the answer is not whole"),
            first = async {
                let first = answered(1).await;
                tokio::time::sleep(Duration::from_millis(100)).await;
                first
            } => first,
        };
        // From here `kept` has read the beginning of its answer, and is not polled.
        let written = first.write_all(&answer[1..]).await;
        written.expect("the rest is written");
        let next = timeout(STEP, async {
            tokio::join!(peer.call(Message::from(vec![2])), answered(answer.len()))
        });
        let (next, _send) = next.await.expect("the next call is answered in time");
        assert_matches!(next, Ok(Message { value, .. }) if value == [7]);
        assert_matches!(kept.await, Ok(Message { value, .. }) if value == [7]);
    }

    #[tokio::test]
    async fn a_call_dropped_before_its_answers_head_keeps_none_of_its_answers_streams() {
        let loopback = Loopback::default();
        let a = bound(&loopback, 1, |_| false).await;
        let b = raw(&loopback, 2).await;
        let (peer, accepted) = by_hand(&a, &b).await;
        let calling = tokio::spawn({
            let peer = peer.clone();
            async move { peer.call(Message::from(vec![1])).await }
        });
        let message = timeout(STEP, accepted.accept_bi()).await;
        let (_answer, mut recv) = message
            .expect("the message arrives in time")
            .expect("the message arrives");
        let id = recv.id();
        let head = timeout(STEP, recv.read_to_end(FRAME)).await;
        head.expect("the head arrives in time")
            .expect("the head arrives");
        let early = named(&accepted, id, 0).await;
        let arrived = timeout(STEP, async {
            while kept(&peer.streams, id) < 2 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        });
        arrived.await.expect("the early stream is kept in time");
        calling.abort();
        assert_matches!(calling.await, Err(error) if error.is_cancelled());
        let stopped = timeout(STEP, early.stopped()).await;
        let stopped = stopped.expect("the early stream is stopped in time");
        assert_matches!(stopped, Ok(Some(_)));
        let late = named(&accepted, id, 1).await;
        let stopped = timeout(STEP, late.stopped()).await;
        let stopped = stopped.expect("the late stream is stopped in time");
        assert_matches!(stopped, Ok(Some(_)));
        assert_eq!(kept(&peer.streams, id), 0);
    }

    #[tokio::test]
    async fn a_head_declaring_more_streams_than_the_window_holds_is_refused_and_keeps_nothing() {
        let loopback = Loopback::default();
        let a = bound(&loopback, 1, |_| false).await;
        let b = raw(&loopback, 2).await;
        let (peer, accepted) = by_hand(&a, &b).await;
        let answering = async {
            let message = timeout(STEP, accepted.accept_bi()).await;
            let (mut send, mut recv) = message
                .expect("the message arrives in time")
                .expect("the message arrives");
            let head = timeout(STEP, recv.read_to_end(FRAME)).await;
            head.expect("the head arrives in time")
                .expect("the head arrives");
            let answer = MessageHead {
                value: Vec::new(),
                streams: u32::MAX,
            };
            let answer = frame(&answer).expect("a head is framed");
            let written = timeout(STEP, send.write_all(&answer)).await;
            written
                .expect("the answer is written in time")
                .expect("the answer is written");
            send.finish().expect("the answer is finished");
            recv.id()
        };
        let (called, id) =
            tokio::join!(timeout(STEP, peer.call(Message::from(vec![1]))), answering);
        let called = called.expect("the call ends in time");
        assert_matches!(called, Err(Error::Limit { limit }) if limit == WINDOW as usize);
        assert_eq!(kept(&peer.streams, id), 0);
        let slots = peer.streams.slots.lock();
        assert_eq!(slots.as_ref().map(|slots| slots.streams.len()), Some(0));
        drop(slots);
        assert_eq!(peer.heads.window.available_permits(), WINDOW as usize);
    }
}
