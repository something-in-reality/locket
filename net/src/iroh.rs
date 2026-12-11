//! [`Iroh`], an endpoint on iroh: messages and their streams framed on QUIC streams, and the
//! streams of the other protocols.
//!
//! A message is one bidirectional QUIC stream on [`ALPN`]: the caller writes its head (the
//! message's id, its value and the number of its streams) and finishes; the handler writes its
//! answer (its value and the number of its streams) and finishes. Each stream a message carries
//! is a unidirectional QUIC stream of its own, opened by the side that writes it, whose first
//! bytes name the message's id and the stream's index; then come its chunks, each after its
//! length, then a length of zero and how it ended. A cut connection ends every stream on it with
//! [`Error::Cut`] as a [`schema::Error`], and every message awaiting its answer on it with
//! [`Error::Cut`]. A stream of another protocol is a bidirectional QUIC stream on that
//! protocol's ALPN. What arrives is handed to the endpoint's [`Inbox`]: a message unanswered there
//! resets its stream.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use futures::future::{BoxFuture, Shared};
use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _};
use identity::{EndpointId, RelayUrl};
use iroh::address_lookup::{self, AddressLookup, EndpointInfo, Item};
use iroh::endpoint::{Connection, QuicTransportConfig, RecvStream, SendStream, VarInt, presets};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{EndpointAddr, RelayConfig, RelayMap, RelayMode, TransportAddr, Watcher as _};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use crate::endpoint::{Builder, Inbox, Incoming};
use crate::{BiStream, Error, Message, Result};

/// The ALPN of messages between endpoints.
const ALPN: &[u8] = b"locket/kernel/3";

/// The longest a connection to a peer waits.
const CONNECT: Duration = Duration::from_secs(30);

/// The bytes of a head, an answer or a chunk at most.
const LIMIT: usize = 64 << 20;

/// The most streams of each direction a peer holds open on one connection at a time: QUIC's
/// concurrent stream limit, which iroh leaves at 100. A stream opened past it waits for one to
/// end. A connection carries each subscription of the log between two hosts as a stream that
/// stays open.
const STREAMS: u32 = 4096;

/// The bytes that name a stream: its message's id and its index, little-endian.
const NAME: usize = 12;

/// An endpoint on iroh.
pub(crate) struct Iroh {
    endpoint: iroh::Endpoint,
    /// Accepts messages and the streams of the endpoint's protocols, until it is closed.
    router: Mutex<Option<Router>>,
    inbox: Inbox,
    /// The connection of messages to each peer, or its connecting, which the messages to the
    /// peer share.
    peers: Mutex<HashMap<EndpointId, Connecting>>,
    /// The connection of each other protocol to each peer.
    opened: Mutex<HashMap<(EndpointId, Vec<u8>), Connection>>,
    /// The id of the next message.
    next: AtomicU64,
}

impl fmt::Debug for Iroh {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Iroh").field(&self.endpoint.id()).finish()
    }
}

/// A connection of messages to a peer, as the messages to it share it: connecting, connected,
/// or failed.
type Connecting = Shared<BoxFuture<'static, Result<Arc<Peer>, Unconnected>>>;

/// Why a connection was not made.
#[derive(Debug, Clone)]
enum Unconnected {
    Connect(Arc<iroh::endpoint::ConnectError>),
    TimedOut,
}

impl Unconnected {
    /// Returns the error of a connection to `peer` not made.
    fn error(self, peer: EndpointId) -> Error {
        match self {
            Unconnected::Connect(source) => Error::Connect { peer, source },
            Unconnected::TimedOut => Error::TimedOut {
                peer,
                bound: CONNECT,
            },
        }
    }
}

/// A connection of messages to a peer, and the streams that arrive on it.
struct Peer {
    connection: Connection,
    streams: Arc<Streams>,
}

/// A message's head, as the caller writes it.
#[derive(Debug, Serialize, Deserialize)]
struct Head {
    /// Unique among the messages on its connection.
    id: u64,
    value: Vec<u8>,
    /// The number of its streams.
    streams: u32,
}

/// A message's answer, as the handler writes it.
#[derive(Debug, Serialize, Deserialize)]
struct Answer {
    value: Vec<u8>,
    /// The number of its streams.
    streams: u32,
}

impl Iroh {
    /// Binds the endpoint `builder` states.
    ///
    /// # Errors
    ///
    /// [`Error::Bind`] where it cannot bind.
    pub(crate) async fn bind(builder: Builder) -> Result<Iroh> {
        let Builder {
            key,
            relay,
            port,
            alpns,
            #[cfg(feature = "test-utils")]
            loopback,
        } = builder;
        let transport = QuicTransportConfig::builder()
            .max_concurrent_bidi_streams(VarInt::from_u32(STREAMS))
            .max_concurrent_uni_streams(VarInt::from_u32(STREAMS))
            .build();
        let iroh = iroh::Endpoint::builder(presets::Minimal)
            .secret_key(key)
            .transport_config(transport);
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
            return Ok(Iroh::new(endpoint, alpns));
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
        Ok(Iroh::new(endpoint, alpns))
    }

    /// Returns the endpoint on `endpoint`, which accepts messages and the streams of `alpns`.
    fn new(endpoint: iroh::Endpoint, alpns: &'static [&'static [u8]]) -> Iroh {
        let (arrived, inbox) = Inbox::new();
        let mut router = Router::builder(endpoint.clone()).accept(ALPN, Messages(arrived.clone()));
        for &alpn in alpns {
            let protocol = Protocol {
                alpn,
                arrived: arrived.clone(),
            };
            router = router.accept(alpn, protocol);
        }
        Iroh {
            endpoint,
            router: Mutex::new(Some(router.spawn())),
            inbox,
            peers: Mutex::default(),
            opened: Mutex::default(),
            next: AtomicU64::new(0),
        }
    }

    /// Returns the endpoint's id.
    pub(crate) fn id(&self) -> EndpointId {
        self.endpoint.id()
    }

    /// Returns the IP addresses the endpoint holds: its interfaces', and those its relays observe
    /// it at.
    pub(crate) fn addresses(&self) -> BTreeSet<IpAddr> {
        ips(&self.endpoint.addr())
    }

    /// Returns the IP addresses the endpoint holds as they change: those it holds, then each
    /// change.
    pub(crate) fn watch_addresses(&self) -> BoxStream<'static, BTreeSet<IpAddr>> {
        let addresses = self.endpoint.watch_addr().stream();
        addresses.map(|addr| ips(&addr)).boxed()
    }

    /// Closes the endpoint: its router stops accepting, and its connections close.
    pub(crate) async fn close(&self) {
        let router = lock(&self.router).take();
        if let Some(router) = router {
            drop(router.shutdown().await);
        }
        self.endpoint.close().await;
    }

    /// Returns what arrives next; `None` once the endpoint is closed.
    pub(crate) async fn accept(&self) -> Option<Incoming> {
        self.inbox.next().await
    }

    /// Sends `message` to `peer`, and returns its answer.
    pub(crate) async fn call(&self, peer: EndpointId, message: Message) -> Result<Message> {
        let connected = self.peer(peer).await.map_err(|error| error.error(peer))?;
        let connection = &connected.connection;
        let (mut send, mut recv) = connection.open_bi().await.map_err(Error::cut)?;
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let head = Head {
            id,
            value: message.value,
            streams: count(&message.streams)?,
        };
        send.write_all(&encode(&head)).await.map_err(Error::cut)?;
        send.finish().map_err(Error::cut)?;
        for (index, pipe) in (0..).zip(message.streams) {
            tokio::spawn(send_stream(connection.clone(), id, index, pipe));
        }
        let answer = recv.read_to_end(LIMIT).await.map_err(Error::cut)?;
        let answer: Answer = postcard::from_bytes(&answer).map_err(Error::Decode)?;
        let streams = (0..answer.streams)
            .map(|index| connected.streams.expect(id, index))
            .collect();
        Ok(Message {
            value: answer.value,
            streams,
        })
    }

    /// Opens a stream of the protocol `alpn` to `peer`: on the connection open, or a new one.
    pub(crate) async fn open(&self, peer: EndpointId, alpn: &'static [u8]) -> Result<BiStream> {
        let key = (peer, alpn.to_vec());
        let held = lock(&self.opened).get(&key).cloned();
        if let Some(connection) = held
            && let Ok((send, recv)) = connection.open_bi().await
        {
            return Ok(stream(send, recv));
        }
        let connection = connect(&self.endpoint, peer, alpn)
            .await
            .map_err(|error| error.error(peer))?;
        let (send, recv) = connection.open_bi().await.map_err(Error::cut)?;
        lock(&self.opened).insert(key, connection);
        Ok(stream(send, recv))
    }

    /// Returns the connection of messages to `id`: the one open or connecting, or a new one
    /// where none is open and the last failed.
    fn peer(&self, id: EndpointId) -> Connecting {
        let mut peers = lock(&self.peers);
        if let Some(connecting) = peers.get(&id) {
            let open = match connecting.peek() {
                None => true,
                Some(Ok(peer)) => peer.connection.close_reason().is_none(),
                Some(Err(_)) => false,
            };
            if open {
                return connecting.clone();
            }
        }
        let endpoint = self.endpoint.clone();
        let connecting = async move {
            let connection = connect(&endpoint, id, ALPN).await?;
            let streams = Streams::accept(connection.clone());
            Ok(Arc::new(Peer {
                connection,
                streams,
            }))
        }
        .boxed()
        .shared();
        peers.insert(id, connecting.clone());
        connecting
    }
}

/// Connects `endpoint` to `peer` on `alpn`, waiting no longer than [`CONNECT`].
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

/// The handler of [`ALPN`]: each message of a connection handed to the endpoint's inbox.
struct Messages(mpsc::UnboundedSender<Incoming>);

impl fmt::Debug for Messages {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Messages").finish_non_exhaustive()
    }
}

impl ProtocolHandler for Messages {
    async fn accept(&self, connection: Connection) -> std::result::Result<(), AcceptError> {
        let streams = Streams::accept(connection.clone());
        while let Ok((send, recv)) = connection.accept_bi().await {
            let (arrived, connection, streams) =
                (self.0.clone(), connection.clone(), streams.clone());
            tokio::spawn(answer(arrived, connection, streams, send, recv));
        }
        Ok(())
    }
}

/// The handler of another protocol: each stream of a connection handed to the endpoint's inbox.
struct Protocol {
    alpn: &'static [u8],
    arrived: mpsc::UnboundedSender<Incoming>,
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
        while let Ok((send, recv)) = connection.accept_bi().await {
            let incoming = Incoming::BiStream {
                peer,
                alpn: self.alpn,
                stream: stream(send, recv),
            };
            if self.arrived.send(incoming).is_err() {
                break;
            }
        }
        Ok(())
    }
}

/// Hands `arrived` the message `recv` reads, and writes the answer it is given to `send`,
/// opening its streams on `connection`. A head that is no frame is answered with none, and a
/// message not answered resets `send`.
async fn answer(
    arrived: mpsc::UnboundedSender<Incoming>,
    connection: Connection,
    streams: Arc<Streams>,
    mut send: SendStream,
    mut recv: RecvStream,
) {
    let Ok(head) = recv.read_to_end(LIMIT).await else {
        return;
    };
    let Ok(head) = postcard::from_bytes::<Head>(&head) else {
        return;
    };
    let pipes = (0..head.streams)
        .map(|index| streams.expect(head.id, index))
        .collect();
    let message = Message {
        value: head.value,
        streams: pipes,
    };
    let (answer, answered) = oneshot::channel();
    let incoming = Incoming::Message {
        peer: connection.remote_id(),
        message,
        answer,
    };
    let answered = match arrived.send(incoming) {
        Ok(()) => answered.await.ok(),
        Err(_) => None,
    };
    let Some(answered) = answered else {
        drop(send.reset(VarInt::from_u32(0)));
        return;
    };
    let Ok(count) = count(&answered.streams) else {
        drop(send.reset(VarInt::from_u32(0)));
        return;
    };
    let answer = Answer {
        value: answered.value,
        streams: count,
    };
    if send.write_all(&encode(&answer)).await.is_err() || send.finish().is_err() {
        return;
    }
    for (index, pipe) in (0..).zip(answered.streams) {
        tokio::spawn(send_stream(connection.clone(), head.id, index, pipe));
    }
}

/// Returns the number of `streams`.
fn count(streams: &[BoxStream<'static, schema::Result<Bytes>>]) -> Result<u32> {
    u32::try_from(streams.len()).map_err(|_| Error::Limit {
        limit: u32::MAX as usize,
    })
}

/// Returns the postcard of `value`.
fn encode<T: Serialize>(value: &T) -> Vec<u8> {
    postcard::to_stdvec(value).expect("postcard encodes bytes, integers and results of them")
}

/// Opens a stream on `connection` named by the message `id` and `index`, and writes `pipe` to it
/// as frames: each chunk as its length and its bytes, then a length of zero and the postcard of
/// how the pipe ended, to the stream's end.
async fn send_stream(
    connection: Connection,
    id: u64,
    index: u32,
    mut pipe: BoxStream<'static, schema::Result<Bytes>>,
) {
    let Ok(mut send) = connection.open_uni().await else {
        return;
    };
    let mut name = [0; NAME];
    name[..8].copy_from_slice(&id.to_le_bytes());
    name[8..].copy_from_slice(&index.to_le_bytes());
    if send.write_all(&name).await.is_err() {
        return;
    }
    let ended: schema::Result<()> = loop {
        match pipe.next().await {
            Some(Ok(chunk)) if chunk.is_empty() => {}
            Some(Ok(chunk)) => {
                let Ok(length) = u32::try_from(chunk.len()) else {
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
        send.write_all(&encode(&ended)).await
    };
    if written.await.is_ok() {
        drop(send.finish());
    }
}

/// Returns the pipe of the frames `recv` reads, which [`send_stream`] wrote: it ends with the
/// error its writer ended it with, or with [`Error::Cut`] where the stream is cut before its end.
fn frames(recv: RecvStream) -> BoxStream<'static, schema::Result<Bytes>> {
    let chunks = stream::unfold(Some(recv), |recv| async move {
        let mut recv = recv?;
        let mut length = [0; 4];
        if let Err(error) = recv.read_exact(&mut length).await {
            return Some((Err(Error::cut(error).into()), None));
        }
        let length = u32::from_le_bytes(length) as usize;
        if length > LIMIT {
            return Some((Err(Error::Limit { limit: LIMIT }.into()), None));
        }
        if length == 0 {
            let ended = match recv.read_to_end(LIMIT).await {
                Ok(ended) => postcard::from_bytes::<schema::Result<()>>(&ended)
                    .unwrap_or_else(|error| Err(Error::Decode(error).into())),
                Err(error) => Err(Error::cut(error).into()),
            };
            return ended.err().map(|error| (Err(error), None));
        }
        let mut chunk = vec![0; length];
        match recv.read_exact(&mut chunk).await {
            Ok(()) => Some((Ok(Bytes::from(chunk)), Some(recv))),
            Err(error) => Some((Err(Error::cut(error).into()), None)),
        }
    });
    Box::pin(chunks)
}

/// The streams that arrive on a connection, each held until its message expects it.
struct Streams {
    /// Each stream by its message's id and its index; `None` once the connection is closed.
    slots: Mutex<Option<HashMap<(u64, u32), Slot>>>,
}

/// A stream expected, or arrived.
enum Slot {
    Expected(oneshot::Sender<RecvStream>),
    Arrived(RecvStream),
}

impl Streams {
    /// Returns the streams of `connection`, accepting each as it arrives until the connection
    /// closes, which ends each expected stream with an error.
    fn accept(connection: Connection) -> Arc<Streams> {
        let streams = Arc::new(Streams {
            slots: Mutex::new(Some(HashMap::new())),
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
            *lock(&accepting.slots) = None;
        });
        streams
    }

    /// Hands `recv`, the stream `index` of the message `id`, to the pipe that expects it, or
    /// holds it until one does.
    fn arrive(&self, id: u64, index: u32, recv: RecvStream) {
        let mut slots = lock(&self.slots);
        let Some(slots) = slots.as_mut() else {
            return;
        };
        match slots.remove(&(id, index)) {
            Some(Slot::Expected(sender)) => drop(sender.send(recv)),
            _ => {
                slots.insert((id, index), Slot::Arrived(recv));
            }
        }
    }

    /// Returns the pipe of the stream `index` of the message `id`, which reads it once it
    /// arrives, and ends with an error where the connection closes first.
    fn expect(&self, id: u64, index: u32) -> BoxStream<'static, schema::Result<Bytes>> {
        let (sender, receiver) = oneshot::channel();
        if let Some(slots) = lock(&self.slots).as_mut() {
            match slots.remove(&(id, index)) {
                Some(Slot::Arrived(recv)) => drop(sender.send(recv)),
                _ => {
                    slots.insert((id, index), Slot::Expected(sender));
                }
            }
        }
        let chunks = stream::once(receiver).flat_map(|received| match received {
            Ok(recv) => frames(recv).left_stream(),
            Err(_) => {
                let closed = io::Error::new(io::ErrorKind::ConnectionAborted, "closed");
                stream::iter([Err(Error::cut(closed).into())]).right_stream()
            }
        });
        Box::pin(chunks)
    }
}

/// Returns the stream of one QUIC stream's halves.
fn stream(send: SendStream, recv: RecvStream) -> BiStream {
    BiStream {
        send: Box::pin(send),
        recv: Box::pin(recv),
    }
}

/// Returns iroh's relays, as its preset `N0` sets them, and `relay` beside them.
fn relays(relay: Option<&RelayUrl>) -> RelayMap {
    let relays = iroh::endpoint::default_relay_mode().relay_map();
    if let Some(relay) = relay {
        relays.insert(relay.clone(), Arc::new(RelayConfig::from(relay.clone())));
    }
    relays
}

/// The address lookup of an endpoint's relays: a peer homes on one of them, and iroh sends a
/// connection's first packets through each of a peer's relays until one answers.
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

/// Endpoints on loopback that find each other in process, with no relay. Clones are the same
/// endpoints.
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

/// Returns the guard of `mutex`, whose state every holder leaves whole.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
