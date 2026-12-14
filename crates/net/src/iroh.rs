//! [`Iroh`], an endpoint on iroh: messages and their streams framed on QUIC streams, and the
//! streams of other protocols.
//!
//! The endpoint accepts connections only from members ([`Admission`]). iroh's handshake hook
//! closes any other connection with [`REFUSED`], and a connection whose peer is no longer a
//! member is closed at its next stream.
//!
//! A message is one bidirectional QUIC stream on [`ALPN`], identified by that stream's id. The
//! caller writes the message's head (its value and number of streams) and finishes the stream.
//! The handler writes the response, which has the same shape, and finishes. A head is encoded as
//! its length followed by its postcard encoding. Each stream a message carries is a separate
//! unidirectional QUIC stream, opened by the side that writes it. Its first bytes identify the
//! message's stream and the stream's index. Then come its chunks, each preceded by its length,
//! then a length of zero and how the stream ended. A stream is kept until its message's head is
//! read, and is then passed to the message's pipe or stopped. When a connection is cut, every
//! stream on it ends with [`Error::Cut`] converted to a [`schema::Error`], and every message on
//! it that is waiting for a response fails with [`Error::Cut`]. A stream of another protocol is a
//! bidirectional QUIC stream on that protocol's ALPN. Arrivals are delivered to the endpoint's
//! [`Inbox`]. If a message there is not answered, its stream is reset.
//!
//! A member can keep at most [`CONNECTIONS`] connections open to the endpoint for each protocol.
//! Opening one more closes the member's oldest connection of that protocol with [`EVICTED`]
//! ([`Accepted`]). The resources a member can make the endpoint keep are then bounded by QUIC's
//! own limits on each connection: [`STREAMS`] streams in each direction, and [`WINDOW`] bytes of
//! heads, read or unread. A message's head is kept, and its handler runs, until the message is
//! answered or the caller stops waiting.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::future::{BoxFuture, Shared};
use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _};
use identity::{EndpointId, RelayUrl};
use iroh::address_lookup::{self, AddressLookup, EndpointInfo, Item};
use iroh::endpoint::{
    AfterHandshakeOutcome, Connection, ConnectionError, EndpointHooks, QuicTransportConfig,
    RecvStream, SendStream, Side, StreamId, VarInt, presets,
};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{EndpointAddr, RelayConfig, RelayMap, RelayMode, TransportAddr, Watcher as _};
use parking_lot::Mutex;
use schema::wire::{End, MessageHead};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};

use crate::endpoint::{Admission, Builder, Inbox, Incoming, Members};
use crate::{BiStream, Error, Message, Result};

/// The ALPN of messages between endpoints.
const ALPN: &[u8] = schema::wire::ALPN;

/// The maximum time to wait for a connection to a peer.
const CONNECT: Duration = Duration::from_secs(30);

/// The number of bytes a peer can send on a connection before it waits for the endpoint to read
/// them, which is QUIC's receive window. Also the maximum number of bytes of heads read and not
/// yet answered on a connection, and the maximum size of a head or a chunk.
const WINDOW: u32 = 64 << 20;

/// The maximum number of streams in each direction a peer can have open on one connection at a
/// time: QUIC's concurrent stream limit, which iroh sets to 100 by default. A stream opened
/// beyond the limit waits for another to end. A connection carries each database subscription
/// between two hosts as a stream that stays open.
const STREAMS: u32 = 4096;

/// The number of bytes that identify a stream: its message's stream id and its index,
/// little-endian.
const NAME: usize = 12;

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
    /// Accepts messages and the streams of the endpoint's protocols until the endpoint is closed.
    router: Mutex<Option<Router>>,
    inbox: Inbox,
    /// The peers the endpoint accepts connections from.
    admission: Admission,
    /// The message connection to each peer, connected or in progress, shared by all messages to
    /// that peer.
    peers: Mutex<HashMap<EndpointId, Connecting<Arc<Peer>>>>,
    /// The connection of each other protocol to each peer, connected or in progress, shared by
    /// all streams to that peer.
    opened: Mutex<HashMap<Peered, Connecting<Connection>>>,
}

impl fmt::Debug for Iroh {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Iroh").field(&self.endpoint.id()).finish()
    }
}

/// A connection to a peer, shared by everything sent to that peer: in progress, connected, or
/// failed.
type Connecting<T> = Shared<BoxFuture<'static, std::result::Result<T, Unconnected>>>;

/// Returns the connection for `key` in `held`: the one in progress, or the one connected and for
/// which `open` returns true. Otherwise returns the connection that `connect` creates, after
/// storing it in `held`.
fn sharing<K, T>(
    held: &Mutex<HashMap<K, Connecting<T>>>,
    key: K,
    open: impl Fn(&T) -> bool,
    connect: impl Future<Output = std::result::Result<T, Unconnected>> + Send + 'static,
) -> Connecting<T>
where
    K: Eq + std::hash::Hash,
    T: Clone,
{
    let mut held = held.lock();
    if let Some(connecting) = held.get(&key) {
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
    held.insert(key, connecting.clone());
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

/// A message connection to a peer, and the streams that arrive on it.
struct Peer {
    connection: Connection,
    streams: Arc<Streams>,
    /// Limits the bytes of the responses being read on the connection.
    window: Arc<Semaphore>,
}

impl Peer {
    /// Returns the peer for `connection`, and starts accepting the streams that arrive on it.
    fn new(connection: Connection) -> Peer {
        Peer {
            streams: Streams::accept(connection.clone()),
            connection,
            window: window(),
        }
    }

    /// Sends `message` on the connection and returns the response.
    async fn call(&self, message: Message) -> Result<Message> {
        let peer = self.connection.remote_id();
        let connection = &self.connection;
        let head = frame(&MessageHead {
            value: message.value,
            streams: count(&message.streams)?,
        })?;
        let opened = connection.open_bi().await;
        let (mut send, mut recv) = opened.map_err(|source| closed(connection, peer, source))?;
        let id = send.id();
        self.streams.open(id);
        let sent = async {
            let written = send.write_all(&head).await;
            written.map_err(|source| closed(connection, peer, source))?;
            send.finish()
                .map_err(|source| closed(connection, peer, source))
        };
        if let Err(error) = sent.await {
            self.streams.read(id, 0);
            return Err(error);
        }
        for (index, pipe) in (0..).zip(message.streams) {
            tokio::spawn(send_stream(connection.clone(), id, index, pipe));
        }
        let answer = read_head(&mut recv, &self.window).await;
        let (answer, _window) = match answer {
            Ok(answer) => answer,
            Err(error) => {
                self.streams.read(id, 0);
                return Err(match error {
                    Read::Cut(source) => closed(connection, peer, source),
                    Read::Frame(error) => error,
                });
            }
        };
        Ok(Message {
            value: answer.value,
            streams: self.streams.read(id, answer.streams),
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
            alpns,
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
                .bind_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
                .expect("loopback is a bind address")
                .address_lookup(loopback.lookup.clone());
            let endpoint = iroh.bind().await.map_err(|source| Error::Bind {
                port: 0,
                source: Box::new(source),
            })?;
            loopback.lookup.add_endpoint_info(endpoint.addr());
            return Ok(Iroh::new(endpoint, alpns, admission));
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
        Ok(Iroh::new(endpoint, alpns, admission))
    }

    /// Returns an endpoint on `endpoint` that accepts messages and streams of the protocols
    /// `alpns` from the members of `admission`.
    fn new(
        endpoint: iroh::Endpoint,
        alpns: &'static [&'static [u8]],
        admission: Admission,
    ) -> Iroh {
        let (arrived, inbox) = Inbox::new();
        let accepted = Accepted::default();
        let messages = Messages {
            arrived: arrived.clone(),
            admission: admission.clone(),
            accepted: accepted.clone(),
        };
        let mut router = Router::builder(endpoint.clone()).accept(ALPN, messages);
        for &alpn in alpns {
            let protocol = Protocol {
                alpn,
                arrived: arrived.clone(),
                admission: admission.clone(),
                accepted: accepted.clone(),
            };
            router = router.accept(alpn, protocol);
        }
        Iroh {
            endpoint,
            router: Mutex::new(Some(router.spawn())),
            inbox,
            admission,
            peers: Mutex::default(),
            opened: Mutex::default(),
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

    /// Closes the endpoint: its router stops accepting, and its connections are closed.
    pub(crate) async fn close(&self) {
        let router = self.router.lock().take();
        if let Some(router) = router {
            drop(router.shutdown().await);
        }
        self.endpoint.close().await;
    }

    /// Returns the next arrival, or `None` once the endpoint is closed.
    pub(crate) async fn accept(&self) -> Option<Incoming> {
        self.inbox.next().await
    }

    /// Sends `message` to `peer` and returns the response.
    pub(crate) async fn call(&self, peer: EndpointId, message: Message) -> Result<Message> {
        let connected = self.peer(peer).await.map_err(|error| error.error(peer))?;
        connected.call(message).await
    }

    /// Opens a stream of the protocol `alpn` to `peer` on the existing connection of that
    /// protocol to the peer, or on a new connection if the existing one is closed.
    pub(crate) async fn open(&self, peer: EndpointId, alpn: &'static [u8]) -> Result<BiStream> {
        let held = self.opened(peer, alpn).await;
        let connection = held.map_err(|error| error.error(peer))?;
        if let Ok((send, recv)) = connection.open_bi().await {
            return Ok(stream(send, recv));
        }
        let anew = self.opened(peer, alpn).await;
        let connection = anew.map_err(|error| error.error(peer))?;
        let opened = connection.open_bi().await;
        let (send, recv) = opened.map_err(|source| closed(&connection, peer, source))?;
        Ok(stream(send, recv))
    }

    /// Returns the connection of the protocol `alpn` to `id`: the one that is open or in
    /// progress, or a new one if none is open or the last attempt failed.
    fn opened(&self, id: EndpointId, alpn: &'static [u8]) -> Connecting<Connection> {
        let endpoint = self.endpoint.clone();
        let open = |connection: &Connection| connection.close_reason().is_none();
        let connect = async move { connect(&endpoint, id, alpn).await };
        sharing(&self.opened, (id, alpn), open, connect)
    }

    /// Returns the message connection to `id`: the one that is open or in progress, or a new one
    /// if none is open or the last attempt failed.
    fn peer(&self, id: EndpointId) -> Connecting<Arc<Peer>> {
        let endpoint = self.endpoint.clone();
        let open = |peer: &Arc<Peer>| peer.connection.close_reason().is_none();
        let connect = async move {
            let connection = connect(&endpoint, id, ALPN).await?;
            Ok(Arc::new(Peer::new(connection)))
        };
        sharing(&self.peers, id, open, connect)
    }
}

/// Connects `endpoint` to `peer` on `alpn`, waiting at most [`CONNECT`].
async fn connect(
    endpoint: &iroh::Endpoint,
    peer: EndpointId,
    alpn: &[u8],
) -> std::result::Result<Connection, Unconnected> {
    match tokio::time::timeout(CONNECT, endpoint.connect(peer, alpn)).await {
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

/// Returns the semaphore that limits the bytes of heads a connection keeps to [`WINDOW`].
fn window() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(WINDOW as usize))
}

/// A member and a protocol of the endpoint.
type Peered = (EndpointId, &'static [u8]);

/// The connections each member has open to the endpoint for each protocol, oldest first, at
/// most [`CONNECTIONS`] per member and protocol. Clones share the connections.
#[derive(Debug, Clone, Default)]
struct Accepted(Arc<Mutex<HashMap<Peered, VecDeque<Connection>>>>);

impl Accepted {
    /// Adds `connection`, of the protocol `alpn`, to its peer's connections of that protocol, and
    /// closes the oldest with [`EVICTED`] if there are more than [`CONNECTIONS`]. The connection
    /// is kept until the returned [`Held`] is dropped.
    fn hold(&self, alpn: &'static [u8], connection: &Connection) -> Held {
        let key = (connection.remote_id(), alpn);
        let evicted = {
            let mut accepted = self.0.lock();
            let held = accepted.entry(key).or_default();
            held.push_back(connection.clone());
            if held.len() > CONNECTIONS {
                held.pop_front()
            } else {
                None
            }
        };
        if let Some(evicted) = evicted {
            evicted.close(EVICTED, b"evicted");
        }
        Held {
            accepted: self.clone(),
            key,
            id: connection.stable_id(),
        }
    }
}

/// A connection kept by [`Accepted`]. Dropping it removes the connection.
struct Held {
    accepted: Accepted,
    key: Peered,
    /// The connection's [`Connection::stable_id`].
    id: usize,
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut accepted = self.accepted.0.lock();
        if let Some(held) = accepted.get_mut(&self.key) {
            held.retain(|connection| connection.stable_id() != self.id);
            if held.is_empty() {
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
    async fn accept(&self, connection: Connection) -> std::result::Result<(), AcceptError> {
        let peer = connection.remote_id();
        let _held = self.accepted.hold(ALPN, &connection);
        let streams = Streams::accept(connection.clone());
        let window = window();
        while let Ok((send, recv)) = connection.accept_bi().await {
            if !self.admission.contains(peer) {
                refuse(&connection);
                break;
            }
            streams.open(recv.id());
            let answering = answer(
                self.arrived.clone(),
                connection.clone(),
                streams.clone(),
                window.clone(),
                send,
                recv,
            );
            tokio::spawn(answering);
        }
        Ok(())
    }
}

/// The handler for another protocol, which delivers each stream on a member's connection to the
/// endpoint's inbox.
struct Protocol {
    alpn: &'static [u8],
    arrived: mpsc::Sender<Incoming>,
    admission: Admission,
    accepted: Accepted,
}

impl fmt::Debug for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Protocol")
            .field("alpn", &String::from_utf8_lossy(self.alpn))
            .finish_non_exhaustive()
    }
}

impl ProtocolHandler for Protocol {
    async fn accept(&self, connection: Connection) -> std::result::Result<(), AcceptError> {
        let peer = connection.remote_id();
        let _held = self.accepted.hold(self.alpn, &connection);
        while let Ok((send, recv)) = connection.accept_bi().await {
            if !self.admission.contains(peer) {
                refuse(&connection);
                break;
            }
            let incoming = Incoming::BiStream {
                peer,
                alpn: self.alpn,
                stream: stream(send, recv),
            };
            if self.arrived.send(incoming).await.is_err() {
                break;
            }
        }
        Ok(())
    }
}

/// Sends the message read from `recv` to `arrived`, and writes the response it receives to
/// `send`, opening the response's streams on `connection`. The message's head keeps its bytes of
/// `window` until the message is answered. If the head is not a valid frame, no response is
/// sent. If the message is not answered, `send` is reset. If the caller stops waiting, the
/// message is dropped without a response.
async fn answer(
    arrived: mpsc::Sender<Incoming>,
    connection: Connection,
    streams: Arc<Streams>,
    window: Arc<Semaphore>,
    mut send: SendStream,
    mut recv: RecvStream,
) {
    let id = recv.id();
    let Ok((head, _held)) = read_head(&mut recv, &window).await else {
        streams.read(id, 0);
        return;
    };
    let message = Message {
        value: head.value,
        streams: streams.read(id, head.streams),
    };
    let (answer, answered) = oneshot::channel();
    let incoming = Incoming::Message {
        peer: connection.remote_id(),
        message,
        answer,
    };
    if arrived.send(incoming).await.is_err() {
        drop(send.reset(VarInt::from_u32(0)));
        return;
    }
    let stopped = send.stopped();
    let answered = tokio::select! {
        answered = answered => answered.ok(),
        _ = stopped => return,
    };
    let Some(answered) = answered else {
        drop(send.reset(VarInt::from_u32(0)));
        return;
    };
    let framed = count(&answered.streams).and_then(|streams| {
        frame(&MessageHead {
            value: answered.value,
            streams,
        })
    });
    let Ok(framed) = framed else {
        drop(send.reset(VarInt::from_u32(0)));
        return;
    };
    if send.write_all(&framed).await.is_err() || send.finish().is_err() {
        return;
    }
    for (index, pipe) in (0..).zip(answered.streams) {
        tokio::spawn(send_stream(connection.clone(), id, index, pipe));
    }
}

/// The reason a head was not read.
enum Read {
    /// The stream failed.
    Cut(io::Error),
    /// The head's bytes exceed [`WINDOW`] or are not a valid frame.
    Frame(Error),
}

/// Returns the frame of `head`: its length, little-endian, followed by its postcard encoding.
///
/// # Errors
///
/// [`Error::Limit`] if the encoding exceeds [`WINDOW`].
fn frame(head: &MessageHead) -> Result<Vec<u8>> {
    let encoded = schema::encode(head);
    let length = u32::try_from(encoded.len())
        .ok()
        .filter(|length| *length <= WINDOW)
        .ok_or(Error::Limit {
            limit: WINDOW as usize,
        })?;
    Ok([length.to_le_bytes().as_slice(), &encoded].concat())
}

/// Reads a head framed by [`frame`] from `recv`, after acquiring its bytes from `window`, and
/// returns it together with the acquired permit.
async fn read_head(
    recv: &mut RecvStream,
    window: &Arc<Semaphore>,
) -> std::result::Result<(MessageHead, OwnedSemaphorePermit), Read> {
    let mut length = [0; 4];
    recv.read_exact(&mut length)
        .await
        .map_err(|error| Read::Cut(io::Error::other(error)))?;
    let length = u32::from_le_bytes(length);
    if length > WINDOW {
        return Err(Read::Frame(Error::Limit {
            limit: WINDOW as usize,
        }));
    }
    let held = window
        .clone()
        .acquire_many_owned(length)
        .await
        .expect("a connection's window is never closed");
    let mut bytes = vec![0; length as usize];
    recv.read_exact(&mut bytes)
        .await
        .map_err(|error| Read::Cut(io::Error::other(error)))?;
    let head = schema::decode(&bytes).map_err(|error| Read::Frame(Error::Decode(error)))?;
    Ok((head, held))
}

/// Returns the number of `streams`.
fn count(streams: &[BoxStream<'static, schema::Result<Bytes>>]) -> Result<u32> {
    u32::try_from(streams.len()).map_err(|_| Error::Limit {
        limit: u32::MAX as usize,
    })
}

/// Opens a stream on `connection`, identified by the message's stream `id` and `index`, and
/// writes `pipe` to it as frames: each chunk as its length followed by its bytes, then a length
/// of zero and the postcard encoding of how the pipe ended, then the end of the stream.
async fn send_stream(
    connection: Connection,
    id: StreamId,
    index: u32,
    mut pipe: BoxStream<'static, schema::Result<Bytes>>,
) {
    let Ok(mut send) = connection.open_uni().await else {
        return;
    };
    let mut name = [0; NAME];
    name[..8].copy_from_slice(&u64::from(id).to_le_bytes());
    name[8..].copy_from_slice(&index.to_le_bytes());
    if send.write_all(&name).await.is_err() {
        return;
    }
    let ended: End = loop {
        match pipe.next().await {
            Some(Ok(chunk)) if chunk.is_empty() => {}
            Some(Ok(chunk)) => {
                let Some(length) = u32::try_from(chunk.len())
                    .ok()
                    .filter(|length| *length <= WINDOW)
                else {
                    drop(send.reset(VarInt::from_u32(0)));
                    return;
                };
                let written = async {
                    send.write_all(&length.to_le_bytes()).await?;
                    send.write_all(&chunk).await
                };
                if written.await.is_err() {
                    return;
                }
            }
            Some(Err(error)) => break Err(error),
            None => break Ok(()),
        }
    };
    let written = async {
        send.write_all(&0u32.to_le_bytes()).await?;
        send.write_all(&schema::encode(&ended)).await
    };
    if written.await.is_ok() {
        drop(send.finish());
    }
}

/// Returns a pipe of the frames read from `recv`, as written by [`send_stream`]. The pipe ends
/// with the error its writer ended it with, or with [`Error::Cut`] if the stream is cut before
/// its end.
fn frames(recv: RecvStream) -> BoxStream<'static, schema::Result<Bytes>> {
    let chunks = stream::unfold(Some(recv), |recv| async move {
        let mut recv = recv?;
        let mut length = [0; 4];
        if let Err(error) = recv.read_exact(&mut length).await {
            return Some((Err(Error::cut(error).into()), None));
        }
        let length = u32::from_le_bytes(length);
        let limit = WINDOW as usize;
        if length > WINDOW {
            return Some((Err(Error::Limit { limit }.into()), None));
        }
        if length == 0 {
            let ended = match recv.read_to_end(limit).await {
                Ok(ended) => schema::decode::<End>(&ended)
                    .unwrap_or_else(|error| Err(Error::Decode(error).into())),
                Err(error) => Err(Error::cut(error).into()),
            };
            return ended.err().map(|error| (Err(error), None));
        }
        let mut chunk = vec![0; length as usize];
        match recv.read_exact(&mut chunk).await {
            Ok(()) => Some((Ok(Bytes::from(chunk)), Some(recv))),
            Err(error) => Some((Err(Error::cut(error).into()), None)),
        }
    });
    Box::pin(chunks)
}

/// The streams that arrive on a connection, each kept until its message's head is read.
struct Streams {
    /// `None` once the connection is closed.
    slots: Mutex<Option<Slots>>,
}

/// The streams of a connection, keyed by their message's stream id and their index, and the
/// messages whose head has not been read.
#[derive(Default)]
struct Slots {
    /// Each stream that is expected, or that arrived before its message's head was read.
    held: BTreeMap<(u64, u32), Slot>,
    /// The opened messages whose head has not been read.
    unread: BTreeSet<u64>,
    /// The index of the next bidirectional stream each side opens, indexed by [`Side`].
    next: [u64; 2],
}

/// A stream that is expected or has arrived.
enum Slot {
    Expected(oneshot::Sender<RecvStream>),
    Arrived(RecvStream),
}

impl Slots {
    /// Returns whether a stream of the message `id` may arrive before the message's head is
    /// read: true if the message is opened and its head is unread, or if it is not yet opened.
    fn unread(&self, id: StreamId) -> bool {
        let opened = id.index() < self.next[id.initiator() as usize];
        !opened || self.unread.contains(&u64::from(id))
    }
}

impl Streams {
    /// Returns the streams of `connection`, accepting each as it arrives until the connection
    /// closes. Closing ends each expected stream with an error.
    fn accept(connection: Connection) -> Arc<Streams> {
        let streams = Arc::new(Streams {
            slots: Mutex::new(Some(Slots::default())),
        });
        let accepting = streams.clone();
        tokio::spawn(async move {
            while let Ok(mut recv) = connection.accept_uni().await {
                let streams = accepting.clone();
                tokio::spawn(async move {
                    let mut name = [0; NAME];
                    if recv.read_exact(&mut name).await.is_ok() {
                        let id = u64::from_le_bytes(name[..8].try_into().expect("8 bytes"));
                        let index = u32::from_le_bytes(name[8..].try_into().expect("4 bytes"));
                        streams.arrive(id, index, recv);
                    }
                });
            }
            *accepting.slots.lock() = None;
        });
        streams
    }

    /// Records that the message on the bidirectional stream `id` is open and its head is unread.
    fn open(&self, id: StreamId) {
        if let Some(slots) = self.slots.lock().as_mut() {
            let next = &mut slots.next[id.initiator() as usize];
            *next = (*next).max(id.index() + 1);
            slots.unread.insert(u64::from(id));
        }
    }

    /// Sends `recv`, the stream `index` of the message `id`, to the pipe that expects it. If no
    /// pipe expects it, keeps it if the message's head is unread, and stops it otherwise.
    fn arrive(&self, id: u64, index: u32, recv: RecvStream) {
        let mut slots = self.slots.lock();
        let Some(slots) = slots.as_mut() else {
            return;
        };
        match slots.held.remove(&(id, index)) {
            Some(Slot::Expected(sender)) => drop(sender.send(recv)),
            Some(Slot::Arrived(_)) => {}
            None => {
                let Ok(message) = VarInt::from_u64(id).map(StreamId::from) else {
                    return;
                };
                if slots.unread(message) {
                    slots.held.insert((id, index), Slot::Arrived(recv));
                }
            }
        }
    }

    /// Records that the head of the message `id` was read and declares `count` streams, and
    /// returns a pipe for each. A pipe reads its stream once the stream arrives, and ends with an
    /// error if the connection closes first. Every other kept stream of the message is stopped.
    fn read(&self, id: StreamId, count: u32) -> Vec<BoxStream<'static, schema::Result<Bytes>>> {
        let id = u64::from(id);
        let mut slots = self.slots.lock();
        let receivers: Vec<_> = (0..count)
            .map(|index| {
                let (sender, receiver) = oneshot::channel();
                if let Some(slots) = slots.as_mut() {
                    match slots.held.remove(&(id, index)) {
                        Some(Slot::Arrived(recv)) => drop(sender.send(recv)),
                        _ => {
                            slots.held.insert((id, index), Slot::Expected(sender));
                        }
                    }
                }
                receiver
            })
            .collect();
        if let Some(slots) = slots.as_mut() {
            slots.unread.remove(&id);
            let unclaimed = slots.held.range((id, count)..=(id, u32::MAX));
            let unclaimed: Vec<_> = unclaimed.map(|(key, _)| *key).collect();
            for key in unclaimed {
                slots.held.remove(&key);
            }
        }
        drop(slots);
        receivers.into_iter().map(pipe).collect()
    }
}

/// Returns a pipe of the stream that `receiver` receives. The pipe reads the stream once it
/// arrives, and ends with an error if the connection closes first.
fn pipe(receiver: oneshot::Receiver<RecvStream>) -> BoxStream<'static, schema::Result<Bytes>> {
    let chunks = stream::once(receiver).flat_map(|received| match received {
        Ok(recv) => frames(recv).left_stream(),
        Err(_) => {
            let closed = io::Error::new(io::ErrorKind::ConnectionAborted, "closed");
            stream::iter([Err(Error::cut(closed).into())]).right_stream()
        }
    });
    Box::pin(chunks)
}

/// Returns a [`BiStream`] made of the two halves of one QUIC stream.
fn stream(send: SendStream, recv: RecvStream) -> BiStream {
    BiStream {
        send: Box::pin(send),
        recv: Box::pin(recv),
    }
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

#[cfg(all(test, feature = "test-utils"))]
mod tests {
    use std::assert_matches;

    use identity::SecretKey;

    use super::*;

    /// Returns an endpoint on `loopback` with a key made of `byte`, which admits `members`.
    async fn bound(loopback: &Loopback, byte: u8, members: impl Members) -> Iroh {
        let key = SecretKey::from_bytes(&[byte; 32]);
        let builder = crate::Endpoint::builder(key).loopback(loopback);
        let iroh = Iroh::bind(builder).await.expect("the endpoint binds");
        iroh.admit(members);
        iroh
    }

    /// Responds to each message `iroh` receives with the message's own value.
    fn echo(iroh: Arc<Iroh>) {
        tokio::spawn(async move {
            while let Some(incoming) = iroh.accept().await {
                if let Incoming::Message {
                    message, answer, ..
                } = incoming
                {
                    drop(answer.send(Message::from(message.value)));
                }
            }
        });
    }

    #[tokio::test]
    async fn a_peer_that_is_no_member_is_refused_at_the_connection() {
        let loopback = Loopback::default();
        let a = bound(&loopback, 1, |_| false).await;
        let b = Arc::new(bound(&loopback, 2, |_| false).await);
        echo(b.clone());
        let refused = a.call(b.id(), Message::from(vec![1])).await;
        assert_matches!(refused, Err(Error::Refused { peer }) if peer == b.id());
        let member = a.id();
        b.admit(move |peer| peer == member);
        let called = a.call(b.id(), Message::from(vec![1])).await;
        assert_matches!(called, Ok(Message { value, .. }) if value == [1]);
    }

    #[tokio::test]
    async fn callers_that_connect_at_once_share_one_connection() {
        let held = Mutex::new(HashMap::new());
        let made = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let connect = || {
            let made = made.clone();
            async move {
                tokio::task::yield_now().await;
                Ok(made.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
            }
        };
        let first = sharing(&held, (), |_| true, connect());
        let second = sharing(&held, (), |_| true, connect());
        assert_eq!((first.await.ok(), second.await.ok()), (Some(0), Some(0)));
        let held_open = sharing(&held, (), |_| true, connect());
        assert_eq!(held_open.await.ok(), Some(0));
        let closed = sharing(&held, (), |_| false, connect());
        assert_eq!(closed.await.ok(), Some(1));
    }

    /// Returns `a`'s message connection to `b`, which admits `a` and echoes its messages, after
    /// one message has been answered on it.
    async fn connected(a: &Iroh, b: EndpointId) -> Arc<Peer> {
        let called = a.call(b, Message::from(vec![1])).await;
        assert_matches!(called, Ok(_));
        let Ok(peer) = a.peer(b).await else {
            panic!("the connection is open");
        };
        peer
    }

    /// Returns a new message connection from `a` to `b`, after one message has been answered on
    /// it.
    async fn another(a: &Iroh, b: EndpointId) -> Peer {
        let connection = connect(&a.endpoint, b, ALPN).await;
        let Ok(connection) = connection else {
            panic!("a second connection opens");
        };
        let peer = Peer::new(connection);
        let called = peer.call(Message::from(vec![2])).await;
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
    async fn two_connections_of_one_member_both_stay_open_and_both_answer() {
        let loopback = Loopback::default();
        let (a, b) = pair(&loopback).await;
        let first = connected(&a, b.id()).await;
        let second = another(&a, b.id()).await;
        let called = first.call(Message::from(vec![3])).await;
        assert_matches!(called, Ok(Message { value, .. }) if value == [3]);
        let called = second.call(Message::from(vec![4])).await;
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
        let closed = tokio::time::timeout(Duration::from_secs(10), first.connection.closed()).await;
        assert_matches!(
            closed,
            Ok(ConnectionError::ApplicationClosed(close)) if close.error_code == EVICTED
        );
        assert!(
            others
                .iter()
                .all(|other| other.connection.close_reason().is_none())
        );
        let called = a.call(b.id(), Message::from(vec![5])).await;
        assert_matches!(called, Ok(Message { value, .. }) if value == [5]);
    }

    #[tokio::test]
    async fn a_members_stream_that_no_message_claims_is_not_held() {
        let loopback = Loopback::default();
        let a = bound(&loopback, 1, |_| false).await;
        let member = a.id();
        let b = Arc::new(bound(&loopback, 2, move |peer| peer == member).await);
        echo(b.clone());
        let called = a.call(b.id(), Message::from(vec![1])).await;
        assert_matches!(called, Ok(_));
        let Ok(peer) = a.peer(b.id()).await else {
            panic!("the connection is open");
        };
        let answered = StreamId::new(Side::Client, iroh::endpoint::Dir::Bi, 0);
        let mut send = peer.connection.open_uni().await.expect("a stream opens");
        let mut name = [0; NAME];
        name[..8].copy_from_slice(&u64::from(answered).to_le_bytes());
        send.write_all(&name).await.expect("the name is written");
        let stopped = tokio::time::timeout(Duration::from_secs(10), send.stopped()).await;
        assert_matches!(stopped, Ok(Ok(Some(_))));
    }
}
