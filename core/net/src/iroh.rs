//! [`Iroh`], an endpoint on iroh. What a member makes it keep is bounded: [`CONNECTIONS`] that
//! carry nothing, and on each, [`STREAMS`] streams in each direction, [`WINDOW`] bytes received and
//! unread, the heads of its messages ([`Heads`]), and one frame of each stream that is being read.
//!
//! A caller may keep the future of its call without polling it. Nothing that others wait for is
//! therefore done in that future: a task of the connection does it ([`Tasks`]).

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
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout};
use tokio_util::codec::{FramedRead, FramedWrite, LengthDelimitedCodec};

use crate::endpoint::{Admission, Builder, Inbox, Incoming, Members, Responder};
use crate::frame::{codec, frame, pieces, unframing};
use crate::{Error, FRAME, Message, Pipe, Result};

/// The code with which a handler resets the stream of a message it leaves unanswered. One whose
/// response exceeds a limit resets it with that limit instead, which the caller reports as
/// [`Error::Limit`].
const UNANSWERED: VarInt = VarInt::from_u32(0);

const ALPN: &[u8] = schema::wire::ALPN;

/// The maximum time to wait for a connection to a peer.
const CONNECT: Duration = Duration::from_secs(30);

/// How long a peer that answered is taken to answer still, and how long one that is asked has to.
const QUIET: Duration = Duration::from_secs(1);

/// The number of bytes a peer can send on a connection before it waits for the endpoint to read
/// them, QUIC's receive window, and the most that a connection keeps for heads read and not yet
/// answered.
pub(crate) const WINDOW: u32 = {
    assert!(FRAME <= u32::MAX as usize, "a window is at most 4 GiB");
    FRAME as u32
};

/// The bytes of a connection's window that each stream a head declares keeps until the stream
/// arrives: more than its slot in the connection's table and its pipe take.
pub(crate) const SLOT: u32 = 256;

/// The longest a head takes to arrive once its first byte has. A sender that stalls within one
/// delays the next head on its connection by this much at most.
const HEAD: Duration = Duration::from_secs(10);

/// The maximum number of streams in each direction a peer can have open on one connection. One
/// opened beyond it waits for another to end. Each read of the database from another host that
/// waits for an event keeps one open.
const STREAMS: u32 = 4096;

/// The maximum length of the frame of a [`StreamName`], in bytes: two postcard varints, a `u64`'s
/// of at most ten bytes and a `u32`'s of at most five.
const NAME: usize = 15;

/// The QUIC error code that closes a connection from a peer that is not a member.
const REFUSED: VarInt = VarInt::from_u32(1);

/// The connections that a member can have open to the endpoint before it closes the oldest that
/// carries nothing. A member replaces one on which the endpoint did not answer in time, and one
/// that still carries a shell or a build stays for as long as that takes.
const CONNECTIONS: usize = 8;

/// The QUIC error code that closes a member's connection once it opens one beyond [`CONNECTIONS`].
const EVICTED: VarInt = VarInt::from_u32(2);

pub(crate) struct Iroh {
    endpoint: iroh::Endpoint,
    /// `None` once the endpoint is closed.
    router: Mutex<Option<Router>>,
    inbox: Inbox,
    admission: Admission,
    /// The message connection to each peer, connected or in progress, shared by all messages to
    /// that peer.
    peers: Mutex<HashMap<EndpointId, Connecting>>,
    /// The relays that `endpoint` uses, or `None` on loopback, which has none.
    relays: Option<RelayMap>,
    /// The addresses of [`Builder::addresses`].
    #[cfg(feature = "test-utils")]
    given: BTreeSet<IpAddr>,
}

impl fmt::Debug for Iroh {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Iroh").field(&self.endpoint.id()).finish()
    }
}

type Connecting = Shared<BoxFuture<'static, std::result::Result<Arc<Peer>, Unconnected>>>;

#[derive(Debug, Clone)]
enum Unconnected {
    Connect(Arc<iroh::endpoint::ConnectError>),
    TimedOut,
}

impl Unconnected {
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
    /// The heads of the responses.
    heads: Heads,
    /// When the peer last answered on the connection, or `None` once it was asked and did not.
    heard: Mutex<Option<Instant>>,
    tasks: Tasks,
}

impl Peer {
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

    /// Returns whether messages may be sent on the connection.
    fn open(&self) -> bool {
        self.connection.close_reason().is_none() && self.heard.lock().is_some()
    }

    /// Returns whether the peer answers. A peer that lost its power closes nothing, and its
    /// connection looks open until QUIC gives up on it, half a minute later. So one that did not
    /// answer within the last [`QUIET`] is asked, with a stream that names no message, which it
    /// stops as it reads it.
    ///
    /// A message to a peer that died less than [`QUIET`] after it answered fails once QUIC gives
    /// up. A peer that is back at another address is reached only then too: until the connection is
    /// closed, iroh sends to the address it uses.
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

    /// The task that sends the message ends, and the peer's handler with it, once this future is
    /// dropped.
    async fn call(self: &Arc<Peer>, message: Message) -> Result<Message> {
        let (mut answer, answered) = oneshot::channel();
        let peer = self.clone();
        self.tasks.spawn(async move {
            tokio::select! {
                answered = peer.exchange(message) => drop(answer.send(answered)),
                () = answer.closed() => {}
            }
        });
        let answered = answered.await.map_err(Error::cut).flatten();
        answered.map_err(|error| closed(&self.connection, error))
    }

    async fn exchange(&self, message: Message) -> Result<Message> {
        let head = framed(message.value, &message.streams)?;
        let (mut send, mut recv) = self.connection.open_bi().await.map_err(Error::cut)?;
        let id = send.id();
        let unread = self.streams.open(id);
        send.write_all(&head).await.map_err(Error::cut)?;
        send.finish().map_err(Error::cut)?;
        for (index, pipe) in (0..).zip(message.streams) {
            (self.tasks).spawn(send_stream(self.connection.clone(), id, index, pipe));
        }
        let answer = self.heads.read(&mut recv).await;
        let (answer, _window, declared) = answer.map_err(|error| match exceeded(&error) {
            Some(limit) => Error::Limit { limit },
            None => error,
        })?;
        *self.heard.lock() = Some(Instant::now());
        Ok(Message {
            value: answer.value,
            streams: unread.read(answer.streams, declared),
        })
    }
}

/// Rejects a connection from a peer that is not a member, once the handshake identifies the peer.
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
    pub(crate) async fn bind(builder: Builder) -> Result<Iroh> {
        let Builder {
            key,
            relay,
            port,
            #[cfg(feature = "test-utils")]
            loopback,
            #[cfg(feature = "test-utils")]
            given,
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
            return Ok(Iroh {
                given,
                ..Iroh::new(endpoint, admission)
            });
        }
        let relays = relays(relay.as_ref());
        let iroh = iroh
            .address_lookup(RelayLookup(relays.clone()))
            .relay_mode(RelayMode::Custom(relays.clone()));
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
        Ok(Iroh {
            relays: Some(relays),
            ..Iroh::new(endpoint, admission)
        })
    }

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
            relays: None,
            #[cfg(feature = "test-utils")]
            given: BTreeSet::new(),
        }
    }

    pub(crate) fn id(&self) -> EndpointId {
        self.endpoint.id()
    }

    pub(crate) fn admit(&self, members: impl Members) {
        self.admission.set(members);
    }

    pub(crate) async fn relay(&self, relay: Option<&RelayUrl>) {
        let Some(has) = &self.relays else { return };
        let wanted = relays(relay);
        for gone in has.urls::<Vec<_>>() {
            if !wanted.contains(&gone) {
                self.endpoint.remove_relay(&gone).await;
            }
        }
        for new in wanted.relays::<Vec<_>>() {
            if !has.contains(&new.url) {
                self.endpoint.insert_relay(new.url.clone(), new).await;
            }
        }
    }

    pub(crate) fn addresses(&self) -> BTreeSet<IpAddr> {
        self.ips()(&self.endpoint.addr())
    }

    pub(crate) fn watch_addresses(&self) -> BoxStream<'static, BTreeSet<IpAddr>> {
        let addresses = self.endpoint.watch_addr().stream();
        let ips = self.ips();
        addresses.map(move |addr| ips(&addr)).boxed()
    }

    fn ips(&self) -> impl Fn(&EndpointAddr) -> BTreeSet<IpAddr> + Send + 'static {
        #[cfg(feature = "test-utils")]
        let given = self.given.clone();
        move |addr| {
            let addresses = addr.ip_addrs().map(SocketAddr::ip);
            #[cfg(feature = "test-utils")]
            let addresses = addresses.chain(given.iter().copied());
            addresses.collect()
        }
    }

    /// Ends the tasks of each connection before it closes them.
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

    pub(crate) async fn accept(&self) -> Option<Incoming> {
        self.inbox.next().await
    }

    pub(crate) async fn call(&self, peer: EndpointId, message: Message) -> Result<Message> {
        self.connected(peer).await?.call(message).await
    }

    pub(crate) async fn answers(&self, peer: EndpointId) -> bool {
        self.connected(peer).await.is_ok()
    }

    /// Returns a connection to `peer`, which answered on it or has only now accepted it.
    async fn connected(&self, peer: EndpointId) -> Result<Arc<Peer>> {
        let connected = self.peer(peer).await.map_err(|error| error.error(peer))?;
        if connected.answers().await {
            return Ok(connected);
        }
        self.peer(peer).await.map_err(|error| error.error(peer))
    }

    /// Returns the message connection to `id`: the one that is open or in progress, or a new one.
    /// What is on an old one goes on there.
    fn peer(&self, id: EndpointId) -> Connecting {
        let mut peers = self.peers.lock();
        if let Some(connecting) = peers.get(&id) {
            let shared = match connecting.peek() {
                None => true,
                Some(Ok(peer)) => peer.open(),
                Some(Err(_)) => false,
            };
            if shared {
                return connecting.clone();
            }
        }
        let endpoint = self.endpoint.clone();
        let connect = async move {
            let connection = connect(&endpoint, id).await?;
            Ok(Arc::new(Peer::new(connection)))
        };
        // A task, so that a caller that stops waiting leaves no connection half made for the next.
        let connect = tokio::spawn(connect);
        let connect = connect.map(|made| made.unwrap_or(Err(Unconnected::TimedOut)));
        let connecting = connect.boxed().shared();
        peers.insert(id, connecting.clone());
        connecting
    }
}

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

/// Returns [`Error::Refused`] if the peer closed `connection` because this endpoint is not a
/// member, and `error` otherwise.
fn closed(connection: &Connection, error: Error) -> Error {
    match connection.close_reason() {
        Some(reason) if refused(&reason) => Error::Refused {
            peer: connection.remote_id(),
        },
        _ => error,
    }
}

/// Returns whether `error`, or any error in its source chain, is a connection that the peer closed
/// because this endpoint is not a member.
fn refused(error: &(dyn std::error::Error + 'static)) -> bool {
    std::iter::successors(Some(error), |error| error.source()).any(|error| {
        matches!(
            error.downcast_ref::<ConnectionError>(),
            Some(ConnectionError::ApplicationClosed(close)) if close.error_code == REFUSED
        )
    })
}

fn refuse(connection: &Connection) {
    connection.close(REFUSED, b"no member");
}

/// The connections each member has open to the endpoint, oldest first, each with its tasks. Clones
/// share the connections.
#[derive(Clone, Default)]
struct Accepted(Arc<Mutex<HashMap<EndpointId, VecDeque<Open>>>>);

type Open = (Connection, Tasks);

impl fmt::Debug for Accepted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Accepted").finish_non_exhaustive()
    }
}

impl Accepted {
    /// Adds `connection`, and closes the peer's oldest that carries nothing if it has
    /// [`CONNECTIONS`] already. The connection is tracked until the returned [`Tracked`] is
    /// dropped.
    fn track(&self, connection: &Connection, tasks: &Tasks) -> Tracked {
        let key = connection.remote_id();
        let evicted = {
            let mut accepted = self.0.lock();
            let connections = accepted.entry(key).or_default();
            let mut idle = None;
            if connections.len() >= CONNECTIONS {
                idle = connections.iter().position(|(_, tasks)| tasks.are_idle());
            }
            let idle = idle.and_then(|at| connections.remove(at));
            connections.push_back((connection.clone(), tasks.clone()));
            idle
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

    async fn close(&self) {
        let tasks: Vec<_> = (self.0.lock().values().flatten())
            .map(|(_, tasks)| tasks.clone())
            .collect();
        for tasks in tasks {
            tasks.close().await;
        }
    }
}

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

    async fn shutdown(&self) {
        self.accepted.close().await;
    }
}

/// Delivers the message read from `recv` to `arrived`, and writes the response to `send`. The head
/// keeps its bytes of the window of `heads` until the message is answered. If the caller stops
/// waiting, the message is dropped without a response.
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
    let framed = match framed(answered.value, &answered.streams) {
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

fn limited(error: &Error) -> VarInt {
    let limit = match error {
        Error::Limit { limit } => u64::try_from(*limit).ok(),
        _ => None,
    };
    limit
        .and_then(|limit| VarInt::from_u64(limit).ok())
        .unwrap_or(UNANSWERED)
}

/// Returns the limit that a response exceeded, if `error` is a handler's reset with it
/// ([`limited`]).
fn exceeded(error: &Error) -> Option<usize> {
    let Error::Cut(source) = error else {
        return None;
    };
    let source = source.downcast_ref::<io::Error>()?.get_ref()?;
    match source.downcast_ref::<ReadError>()? {
        ReadError::Reset(code) if *code != UNANSWERED => usize::try_from(code.into_inner()).ok(),
        _ => None,
    }
}

/// The heads of the messages on one connection, in one direction, read one at a time. Each keeps
/// its bytes of a window of [`WINDOW`] bytes until its message is answered, and [`SLOT`] bytes for
/// each stream it declares until the stream arrives. The next is read only once the window holds
/// the one before.
#[derive(Debug)]
pub(crate) struct Heads {
    /// Locked while a head's frame is read and its bytes of the window acquired.
    reading: tokio::sync::Mutex<()>,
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
    /// Returns the head with the bytes it keeps of the window: the frame's, and those of the
    /// streams it declares. One that would keep more than the window is refused with
    /// [`Error::Limit`].
    pub(crate) async fn read<R: AsyncRead + Unpin>(
        &self,
        mut recv: R,
    ) -> Result<(MessageHead, OwnedSemaphorePermit, OwnedSemaphorePermit)> {
        let mut first = [0; 1];
        recv.read_exact(&mut first).await.map_err(Error::cut)?;
        let reading = self.reading.lock().await;
        let mut frames = FramedRead::new(io::Cursor::new(first).chain(recv), codec());
        let frame = timeout(HEAD, frames.next()).await.map_err(Error::cut)?;
        let frame = frame.ok_or_else(Error::ended)?.map_err(unframing)?;
        let head: MessageHead = schema::decode(&frame).map_err(Error::Decode)?;
        let charged = charge(frame.len(), head.streams)?;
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
/// streams, keeps, or [`Error::Limit`] if they are more than [`WINDOW`].
fn charge(length: usize, streams: u32) -> Result<u32> {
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

fn declared(streams: u32) -> usize {
    streams as usize * SLOT as usize
}

/// Returns the frame of a message's head, or [`Error::Limit`] if a connection would refuse it.
pub(crate) fn framed(value: Vec<u8>, streams: &[Pipe]) -> Result<Bytes> {
    let limit = u32::MAX as usize;
    let streams = u32::try_from(streams.len()).map_err(|_| Error::Limit { limit })?;
    let framed = frame(&MessageHead { value, streams })?;
    charge(framed.len() - size_of::<u32>(), streams)?;
    Ok(framed)
}

/// Writes `pipe` until it ends, the reader stops the stream, or the connection closes, and drops it
/// then, so its producer stops even while it has nothing to write.
async fn send_stream(connection: Connection, id: StreamId, index: u32, pipe: Pipe) {
    let Ok(send) = connection.open_uni().await else {
        return;
    };
    let stopped = send.stopped();
    let name = StreamName {
        message: u64::from(id),
        index,
    };
    write(send, stopped, name, pipe).await;
}

pub(crate) async fn write<W: AsyncWrite + Unpin>(
    send: W,
    stopped: impl Future,
    name: StreamName,
    pipe: Pipe,
) {
    let mut frames = FramedWrite::new(send, codec());
    let written = tokio::select! {
        written = write_stream(&mut frames, name, pipe) => written.is_ok(),
        _ = stopped => false,
    };
    if written {
        drop(frames.into_inner().shutdown().await);
    }
}

/// Writes `pipe` to `frames`: `name`, then each chunk that is not empty, in frames of at most
/// [`FRAME`] bytes, then an empty frame and the postcard encoding of how the pipe ended.
pub(crate) async fn write_stream<W: AsyncWrite + Unpin>(
    frames: &mut FramedWrite<W, LengthDelimitedCodec>,
    name: StreamName,
    mut pipe: Pipe,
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

/// Returns a pipe of the chunks read from `frames`, as written by [`write_stream`], whose name was
/// read. A stream cut before its end ends with [`Error::Cut`].
pub(crate) fn chunks<R>(frames: FramedRead<R, LengthDelimitedCodec>) -> Pipe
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
                None => Err(Error::ended().into()),
            },
            Some(Err(error)) => Err(unframing(error).into()),
            None => Err(Error::ended().into()),
        };
        ended.err().map(|error| (Err(error), None))
    });
    Box::pin(chunks)
}

/// A stream that a message carries, whose name was read.
type Frames = FramedRead<RecvStream, LengthDelimitedCodec>;

struct Streams {
    /// `None` once the connection is closed.
    slots: Mutex<Option<Slots>>,
}

/// The streams of a connection, keyed by their message's stream id and their index.
#[derive(Default)]
struct Slots {
    /// Each stream that is expected, or that arrived before its message's head was read.
    streams: BTreeMap<(u64, u32), Slot>,
    /// The opened messages whose head has not been read.
    unread: BTreeSet<u64>,
    /// The index of the next bidirectional stream each side opens, indexed by [`Side`].
    next: [u64; 2],
}

enum Slot {
    /// With the stream's bytes of its connection's window.
    Expected(oneshot::Sender<Frames>, Option<OwnedSemaphorePermit>),
    Arrived(Frames),
}

impl Slots {
    /// Returns whether a stream of the message `id` may arrive before the message's head is read:
    /// the message is not yet opened, or its head is unread.
    fn unread(&self, id: StreamId) -> bool {
        let opened = id.index() < self.next[id.initiator() as usize];
        !opened || self.unread.contains(&u64::from(id))
    }

    fn open(&mut self, id: StreamId) {
        let next = &mut self.next[id.initiator() as usize];
        *next = (*next).max(id.index() + 1);
        self.unread.insert(u64::from(id));
    }

    /// Sends `recv`, the stream `index` of the message `id`, to the receiver that expects it. If
    /// none does, keeps it if the message's head is unread, and drops it otherwise.
    fn arrive(&mut self, id: u64, index: u32, recv: Frames) {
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

    /// Records that the head of the message `id` was read and declares `count` streams, and returns
    /// a receiver of each. Each that has not arrived keeps [`SLOT`] bytes of `declared` until it
    /// does. Every other kept stream of the message is dropped.
    fn read(
        &mut self,
        id: u64,
        count: u32,
        mut declared: Option<OwnedSemaphorePermit>,
    ) -> Vec<oneshot::Receiver<Frames>> {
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
}

impl Streams {
    /// Accepts each stream of `connection` in a task of `tasks`, until the connection closes or the
    /// tasks end. Then each expected stream ends with an error.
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

    fn open(self: &Arc<Streams>, id: StreamId) -> Unread {
        if let Some(slots) = self.slots.lock().as_mut() {
            slots.open(id);
        }
        Unread {
            streams: Some(self.clone()),
            id,
        }
    }

    fn arrive(&self, id: u64, index: u32, recv: Frames) {
        if let Some(slots) = self.slots.lock().as_mut() {
            slots.arrive(id, index, recv);
        }
    }

    fn read(&self, id: StreamId, count: u32, declared: Option<OwnedSemaphorePermit>) -> Vec<Pipe> {
        let receivers = match self.slots.lock().as_mut() {
            Some(slots) => slots.read(u64::from(id), count, declared),
            None => (0..count).map(|_| oneshot::channel().1).collect(),
        };
        receivers.into_iter().map(pipe).collect()
    }
}

/// Dropping it, as the accepting ends or its task is aborted, ends each expected stream with an
/// error.
struct Accepting(Arc<Streams>);

impl Drop for Accepting {
    fn drop(&mut self) {
        *self.0.slots.lock() = None;
    }
}

/// The tasks of one connection. Once the last clone is dropped, those still running are aborted.
#[derive(Clone)]
struct Tasks(Arc<Mutex<Option<JoinSet<()>>>>);

impl Default for Tasks {
    fn default() -> Tasks {
        Tasks(Arc::new(Mutex::new(Some(JoinSet::new()))))
    }
}

impl Tasks {
    /// Forgets each task that has ended. Drops `task` once the tasks are closed.
    fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        if let Some(tasks) = self.0.lock().as_mut() {
            while tasks.try_join_next().is_some() {}
            tasks.spawn(task);
        }
    }

    /// Returns whether none runs but the one that accepts streams: the connection carries nothing.
    fn are_idle(&self) -> bool {
        self.0.lock().as_mut().is_none_or(|tasks| {
            while tasks.try_join_next().is_some() {}
            tasks.len() <= 1
        })
    }

    async fn close(&self) {
        let tasks = self.0.lock().take();
        if let Some(mut tasks) = tasks {
            tasks.shutdown().await;
        }
    }
}

/// Reads a stream's name, a frame of at most [`NAME`] bytes, and leaves `frames` reading frames of
/// at most [`FRAME`]. Returns `None` if the first frame is no name.
pub(crate) async fn name<R: AsyncRead + Unpin>(
    frames: &mut FramedRead<R, LengthDelimitedCodec>,
) -> Option<StreamName> {
    frames.decoder_mut().set_max_frame_length(NAME);
    let name = frames.next().await;
    frames.decoder_mut().set_max_frame_length(FRAME);
    schema::decode(&name?.ok()?).ok()
}

/// A message whose head is unread, and whose streams that arrive are kept until it is. Dropping it
/// unread forgets the message: each stream of it is stopped.
struct Unread {
    /// `None` once the head is read.
    streams: Option<Arc<Streams>>,
    id: StreamId,
}

impl Unread {
    fn read(mut self, count: u32, declared: OwnedSemaphorePermit) -> Vec<Pipe> {
        let streams = self
            .streams
            .take()
            .expect("a message is read once, as it is consumed");
        streams.read(self.id, count, Some(declared))
    }
}

impl Drop for Unread {
    fn drop(&mut self) {
        if let Some(streams) = self.streams.take() {
            drop(streams.read(self.id, 0, None));
        }
    }
}

/// Returns a pipe of the stream that `receiver` receives, which ends with an error if the
/// connection closes first.
pub(crate) fn pipe<R>(receiver: oneshot::Receiver<FramedRead<R, LengthDelimitedCodec>>) -> Pipe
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

/// Returns iroh's relays, as configured by its preset `N0`, plus `relay`.
fn relays(relay: Option<&RelayUrl>) -> RelayMap {
    let relays = iroh::endpoint::default_relay_mode().relay_map();
    if let Some(relay) = relay {
        relays.insert(relay.clone(), Arc::new(RelayConfig::from(relay.clone())));
    }
    relays
}

/// A peer uses one of an endpoint's relays as its home relay, and iroh sends a connection's first
/// packets through each of the peer's relays until one responds.
#[derive(Debug)]
struct RelayLookup(RelayMap);

impl AddressLookup for RelayLookup {
    fn resolve(
        &self,
        endpoint: EndpointId,
    ) -> Option<BoxStream<'static, std::result::Result<Item, address_lookup::Error>>> {
        let relays: Vec<_> = self.0.urls();
        let relays = relays.into_iter().map(TransportAddr::Relay);
        let address = EndpointAddr::from_parts(endpoint, relays);
        let item = Item::new(EndpointInfo::from(address), "relay_lookup", None);
        Some(stream::iter([Ok(item)]).boxed())
    }
}

/// Endpoints on loopback that find each other within the process, with no relay. Clones refer to
/// the same set.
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

#[cfg(test)]
#[cfg(feature = "test-utils")]
mod tests {
    use std::assert_matches;

    use identity::SecretKey;

    use super::*;
    use crate::endpoint::tests::soon;

    async fn bound(loopback: &Loopback, byte: u8, members: impl Members) -> Iroh {
        let key = SecretKey::from_bytes(&[byte; 32]);
        let builder = crate::Endpoint::builder(key).loopback(loopback);
        let iroh = soon(Iroh::bind(builder)).await.expect("the endpoint binds");
        iroh.admit(members);
        iroh
    }

    fn echo(iroh: Arc<Iroh>) {
        tokio::spawn(async move {
            while let Some(incoming) = iroh.accept().await {
                incoming
                    .responder
                    .respond(Message::from(incoming.message.value));
            }
        });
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
        assert_matches!(stalled, Err(Error::Cut(_)));
        assert_matches!(next, Ok((read, ..)) if read == head);
        assert_eq!(waited, HEAD);
    }

    #[tokio::test]
    async fn a_stream_cut_before_its_end_ends_cut() {
        let name = StreamName {
            message: 0,
            index: 0,
        };
        let named = frame(&name).expect("a name is framed").len();
        let mut frames = FramedWrite::new(Vec::new(), codec());
        let pipe = stream::iter([Ok(Bytes::from_static(b"chunk"))]).boxed();
        let written = write_stream(&mut frames, name, pipe).await;
        written.expect("the stream is written");
        let bytes = frames.into_inner();
        for cut in named..bytes.len() {
            let left = io::Cursor::new(bytes[named..cut].to_vec());
            let read: Vec<_> = chunks(FramedRead::new(left, codec())).collect().await;
            let ended = read.last();
            assert_matches!(ended, Some(Err(schema::Error::Retry(_))), "cut at {cut}");
        }
    }

    async fn connected(a: &Iroh, b: EndpointId) -> Arc<Peer> {
        let called = soon(a.call(b, Message::from(vec![1]))).await;
        assert_matches!(called, Ok(_));
        soon(a.peer(b)).await.expect("the connection is open")
    }

    async fn another(a: &Iroh, b: EndpointId) -> Arc<Peer> {
        let connection = soon(connect(&a.endpoint, b)).await;
        let peer = Arc::new(Peer::new(connection.expect("a second connection opens")));
        let called = soon(peer.call(Message::from(vec![2]))).await;
        assert_matches!(called, Ok(Message { value, .. }) if value == [2]);
        peer
    }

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
        assert!(a.answers(b).await);
        let killed = tokio::task::spawn_blocking(|| drop(runtime)).await;
        killed.expect("the peer ends");
        tokio::time::sleep(QUIET).await;
        let answers = timeout(QUIET * 2, a.answers(b)).await;
        assert_ne!(answers, Ok(true));
    }

    #[tokio::test]
    async fn callers_that_connect_at_once_share_one_connection() {
        let loopback = Loopback::default();
        let (a, b) = pair(&loopback).await;
        let at_once = futures::future::try_join(a.peer(b.id()), a.peer(b.id()));
        let (first, second) = soon(at_once).await.expect("the connection opens");
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[tokio::test]
    async fn a_connection_past_the_bound_closes_the_members_oldest_that_carries_nothing() {
        let loopback = Loopback::default();
        let a = bound(&loopback, 1, |_| false).await;
        let member = a.id();
        let b = Arc::new(bound(&loopback, 2, move |peer| peer == member).await);
        let at = b.id();
        let (holds, held) = oneshot::channel();
        // Answers every message but the one that has no byte.
        tokio::spawn(async move {
            let (mut holds, mut unanswered) = (Some(holds), Vec::new());
            while let Some(incoming) = b.accept().await {
                if incoming.message.value.is_empty() {
                    unanswered.push(incoming);
                    holds.take().map(|holds| holds.send(()));
                } else {
                    let value = incoming.message.value;
                    incoming.responder.respond(Message::from(value));
                }
            }
        });
        let busy = connected(&a, at).await;
        let shell = busy.clone();
        let shell = tokio::spawn(async move { shell.call(Message::from(Vec::new())).await });
        soon(held).await.expect("the message arrives");
        let idle = another(&a, at).await;
        let mut others = Vec::new();
        for _ in 1..CONNECTIONS {
            others.push(another(&a, at).await);
        }
        let closed = soon(idle.connection.closed()).await;
        assert_matches!(
            closed,
            ConnectionError::ApplicationClosed(close) if close.error_code == EVICTED
        );
        let open = |peer: &Arc<Peer>| peer.connection.close_reason().is_none();
        assert!(open(&busy) && others.iter().all(open));
        assert!(!shell.is_finished());
    }

    #[tokio::test]
    async fn a_members_stream_naming_a_message_already_answered_is_not_held() {
        let loopback = Loopback::default();
        let (a, b) = pair(&loopback).await;
        let peer = connected(&a, b.id()).await;
        let answered = StreamId::new(Side::Client, iroh::endpoint::Dir::Bi, 0);
        let send = named(&peer.connection, answered, 0).await;
        let stopped = soon(send.stopped()).await;
        assert_matches!(stopped, Ok(Some(_)));
    }

    /// Returns an endpoint on `loopback` that runs no handler, so that a test writes what a peer
    /// sends.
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
        let endpoint = soon(bound).await.expect("the endpoint binds");
        loopback.lookup.add_endpoint_info(endpoint.addr());
        endpoint
    }

    async fn named(connection: &Connection, id: StreamId, index: u32) -> SendStream {
        let mut send = soon(connection.open_uni()).await.expect("a stream opens");
        let name = StreamName {
            message: u64::from(id),
            index,
        };
        let name = frame(&name).expect("a name is framed");
        soon(send.write_all(&name))
            .await
            .expect("the name is written");
        send
    }

    /// Returns the number of streams of the message `id` that `streams` expects or keeps, plus one
    /// if its head is unread.
    fn kept(streams: &Streams, id: StreamId) -> usize {
        let id = u64::from(id);
        let slots = streams.slots.lock();
        slots.as_ref().map_or(0, |slots| {
            let streams = slots.streams.range((id, 0)..=(id, u32::MAX)).count();
            streams + usize::from(slots.unread.contains(&id))
        })
    }

    /// Returns `a`'s connection to `b`, an endpoint without a handler, and `b`'s side of it.
    async fn by_hand(a: &Iroh, b: &iroh::Endpoint) -> (Arc<Peer>, Connection) {
        let accepting = async {
            let incoming = b.accept().await.expect("the endpoint accepts");
            incoming.await.expect("the connection is accepted")
        };
        let connecting = connect(&a.endpoint, b.id());
        let (connection, accepted) = soon(futures::future::join(connecting, accepting)).await;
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
        let next = peer.call(Message::from(vec![2]));
        let (next, _send) = soon(futures::future::join(next, answered(answer.len()))).await;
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
        let (_answer, mut recv) = soon(accepted.accept_bi())
            .await
            .expect("the message arrives");
        let id = recv.id();
        soon(recv.read_to_end(FRAME))
            .await
            .expect("the head arrives");
        let early = named(&accepted, id, 0).await;
        let arrived = async {
            while kept(&peer.streams, id) < 2 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        soon(arrived).await;
        calling.abort();
        assert_matches!(calling.await, Err(error) if error.is_cancelled());
        let stopped = soon(early.stopped()).await;
        assert_matches!(stopped, Ok(Some(_)));
        let late = named(&accepted, id, 1).await;
        let stopped = soon(late.stopped()).await;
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
            let (mut send, mut recv) = soon(accepted.accept_bi())
                .await
                .expect("the message arrives");
            soon(recv.read_to_end(FRAME))
                .await
                .expect("the head arrives");
            let answer = MessageHead {
                value: Vec::new(),
                streams: u32::MAX,
            };
            let answer = frame(&answer).expect("a head is framed");
            soon(send.write_all(&answer))
                .await
                .expect("the answer is written");
            send.finish().expect("the answer is finished");
            recv.id()
        };
        let (called, id) = tokio::join!(soon(peer.call(Message::from(vec![1]))), answering);
        assert_matches!(called, Err(Error::Limit { limit }) if limit == WINDOW as usize);
        assert_eq!(kept(&peer.streams, id), 0);
        let slots = peer.streams.slots.lock();
        assert_eq!(slots.as_ref().map(|slots| slots.streams.len()), Some(0));
        drop(slots);
        assert_eq!(peer.heads.window.available_permits(), WINDOW as usize);
    }
}
