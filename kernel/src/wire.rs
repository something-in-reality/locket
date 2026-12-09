//! [`Wire`]: what joins a kernel to the others, and [`Iroh`], its iroh endpoint.
//!
//! The wire carries two things, each admitted from the declaration by the kernel it reaches: a
//! [`Request`] with its [`Message`], whose response is a message; and a [`Stream`] of iroh-blobs'
//! protocol, which the blob store pulls on. It names the peer each arrives from.

use std::collections::HashMap;
use std::fmt;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use bytes::Bytes;
use futures::future::{BoxFuture, Shared};
use futures::{FutureExt as _, StreamExt as _, stream};
use identity::{Credential, EndpointId, Host};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{RelayConfig, RelayMode};
use locket::{Error, Name, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::oneshot;

use crate::inner::Inner;
use crate::{Message, Pipe};

/// Joins a kernel to the others.
pub trait Wire: Send + Sync + 'static {
    /// Returns this kernel's endpoint id.
    fn id(&self) -> EndpointId;

    /// Hands each request and each stream of iroh-blobs' protocol that arrives to `inbound`.
    fn listen(&self, inbound: Inbound);

    /// Sends `request`, whose values and streams are `message`, to the kernel `peer`, and returns
    /// the response.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the peer is unreachable or the connection is cut, and the
    /// peer's error otherwise.
    fn call(
        &self,
        peer: EndpointId,
        request: Request,
        message: Message<Vec<u8>>,
    ) -> BoxFuture<'static, Result<Message<Vec<u8>>>>;

    /// Opens a stream of iroh-blobs' protocol to the kernel `peer`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the peer is unreachable.
    fn blobs(&self, peer: EndpointId) -> BoxFuture<'static, Result<Stream>>;
}

/// The head of a request between kernels: who sends it, and what of the target it reaches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// The component that sends it, on the sending kernel's host.
    pub sender: Name,
    /// The component it is for.
    pub target: Name,
    /// The interface of the target's it calls, as a world names it.
    pub interface: String,
    /// The function of the interface it calls.
    pub function: String,
}

/// A stream of bytes each way between two kernels.
pub struct Stream {
    /// What this side writes. Dropping it ends what the peer reads.
    pub send: Pin<Box<dyn AsyncWrite + Send + Sync>>,
    /// What the peer writes.
    pub recv: Pin<Box<dyn AsyncRead + Send + Sync>>,
}

impl fmt::Debug for Stream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stream").finish_non_exhaustive()
    }
}

impl Stream {
    /// Returns two streams joined in memory: what one writes the other reads, `capacity` bytes
    /// at most in flight each way.
    pub fn pair(capacity: usize) -> (Stream, Stream) {
        let (one_send, two_recv) = tokio::io::duplex(capacity);
        let (two_send, one_recv) = tokio::io::duplex(capacity);
        let one = Stream {
            send: Box::pin(one_send),
            recv: Box::pin(one_recv),
        };
        let two = Stream {
            send: Box::pin(two_send),
            recv: Box::pin(two_recv),
        };
        (one, two)
    }
}

/// Where a wire hands what arrives: the kernel that listens.
#[derive(Clone)]
pub struct Inbound(pub(crate) Weak<Inner>);

impl fmt::Debug for Inbound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Inbound").finish_non_exhaustive()
    }
}

impl Inbound {
    /// Delivers `request` from `peer`, and returns its response.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] where the declaration does not admit it, and the target's error
    /// otherwise.
    pub async fn request(
        &self,
        peer: EndpointId,
        request: Request,
        message: Message<Vec<u8>>,
    ) -> Result<Message<Vec<u8>>> {
        match self.0.upgrade() {
            Some(inner) => inner.inbound(peer, request, message).await,
            None => Err(Error::Retry("kernel stopped".into())),
        }
    }

    /// Serves `stream` of iroh-blobs' protocol, which `peer` opened, where the declaration lists
    /// the peer's host; drops it otherwise.
    pub async fn blobs(&self, peer: EndpointId, stream: Stream) {
        if let Some(inner) = self.0.upgrade() {
            inner.inbound_blobs(peer, stream).await;
        }
    }
}

/// The ALPN of requests between kernels.
pub const ALPN: &[u8] = b"locket/kernel/2";

/// The bytes of a head or an answer at most.
const LIMIT: usize = 64 << 20;

/// The bytes that name a stream: its request's id and its index, little-endian.
const NAME: usize = 12;

/// The wire on an iroh endpoint.
///
/// A request is one bidirectional QUIC stream on [`ALPN`]: the requester writes its head (the
/// request's id, its [`Request`] and its values) and finishes; the responder writes its answer
/// or [`Error`] and finishes. Each stream among a message's values is a unidirectional QUIC stream
/// of its own, opened by the side that writes it, whose first bytes name the request's id and the
/// stream's index; then come its bytes, each chunk after its length, then a length of zero and
/// how it ended. A cut connection ends every stream on it, and every request in flight on it,
/// with [`Error::Retry`]. iroh-blobs' protocol is a bidirectional QUIC stream on its own ALPN.
pub struct Iroh {
    endpoint: iroh::Endpoint,
    router: Mutex<Option<Router>>,
    /// The connection to each peer, or its connecting, which the requests to the peer share.
    peers: Mutex<HashMap<EndpointId, Connecting>>,
    blobs: Arc<Mutex<HashMap<EndpointId, Connection>>>,
    next: Arc<AtomicU64>,
}

impl fmt::Debug for Iroh {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Iroh").field(&self.endpoint.id()).finish()
    }
}

impl Iroh {
    /// Binds the endpoint of the host of `credential`: under its endpoint key, on iroh's default
    /// relays and the relay it carries, if any.
    ///
    /// # Errors
    ///
    /// Returns iroh's error where the endpoint does not bind.
    pub async fn bind(credential: &Credential<Host>) -> Result<Iroh, iroh::endpoint::BindError> {
        let endpoint = iroh::Endpoint::builder(iroh::endpoint::presets::N0)
            .secret_key(credential.seed().endpoint_key())
            .relay_mode(relays(credential))
            .bind()
            .await?;
        Ok(Iroh::new(endpoint))
    }

    /// Returns the wire on `endpoint`.
    pub fn new(endpoint: iroh::Endpoint) -> Iroh {
        Iroh {
            endpoint,
            router: Mutex::default(),
            peers: Mutex::default(),
            blobs: Arc::default(),
            next: Arc::default(),
        }
    }

    /// Returns the wire's endpoint.
    pub fn endpoint(&self) -> &iroh::Endpoint {
        &self.endpoint
    }
}

impl Wire for Iroh {
    fn id(&self) -> EndpointId {
        self.endpoint.id()
    }

    fn listen(&self, inbound: Inbound) {
        let router = Router::builder(self.endpoint.clone())
            .accept(ALPN, Accept(inbound.clone()))
            .accept(iroh_blobs::ALPN, Blobs(inbound))
            .spawn();
        *lock(&self.router) = Some(router);
    }

    fn call(
        &self,
        peer: EndpointId,
        request: Request,
        message: Message<Vec<u8>>,
    ) -> BoxFuture<'static, Result<Message<Vec<u8>>>> {
        let connecting = self.peer(peer);
        let next = self.next.clone();
        Box::pin(async move {
            let connection = connecting.await?;
            let cut = |error: &dyn fmt::Display| unreachable(peer, error);
            let (mut send, mut recv) =
                connection.connection.open_bi().await.map_err(|e| cut(&e))?;
            let id = next.fetch_add(1, Ordering::Relaxed);
            let head = Head {
                id,
                request,
                bytes: message.value,
                streams: count(&message.streams)?,
            };
            send.write_all(&locket::encode(&head))
                .await
                .map_err(|e| cut(&e))?;
            send.finish().map_err(|e| cut(&e))?;
            for (index, pipe) in (0..).zip(message.streams) {
                tokio::spawn(send_stream(connection.connection.clone(), id, index, pipe));
            }
            let answer = recv.read_to_end(LIMIT).await.map_err(|e| cut(&e))?;
            let answer: Result<Answer> = locket::decode(&answer)?;
            let answer = answer?;
            let streams = (0..answer.streams)
                .map(|index| connection.streams.expect(id, index))
                .collect();
            Ok(Message {
                value: answer.bytes,
                streams,
            })
        })
    }

    fn blobs(&self, peer: EndpointId) -> BoxFuture<'static, Result<Stream>> {
        let (endpoint, connections) = (self.endpoint.clone(), self.blobs.clone());
        Box::pin(async move {
            let held = lock(&connections).get(&peer).cloned();
            if let Some(connection) = held
                && let Ok((send, recv)) = connection.open_bi().await
            {
                return Ok(stream(send, recv));
            }
            let connection = endpoint.connect(peer, iroh_blobs::ALPN).await;
            let connection = connection.map_err(|error| unreachable(peer, &error))?;
            let opened = connection.open_bi().await;
            let (send, recv) = opened.map_err(|error| unreachable(peer, &error))?;
            lock(&connections).insert(peer, connection);
            Ok(stream(send, recv))
        })
    }
}

/// A connection to a peer, as the requests to it share it: connecting, connected, or failed.
type Connecting = Shared<BoxFuture<'static, Result<Arc<Peer>>>>;

impl Iroh {
    /// Returns the connection to `id`: the one open or connecting, or a new one where none is
    /// open and the last failed.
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
            let connection = endpoint.connect(id, ALPN).await;
            let connection = connection.map_err(|error| unreachable(id, &error))?;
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

/// A connection to another kernel, and the streams that arrive on it.
struct Peer {
    connection: Connection,
    streams: Arc<Streams>,
}

/// A request as the wire carries it.
#[derive(Debug, Serialize, Deserialize)]
struct Head {
    /// Unique among the requests on its connection.
    id: u64,
    request: Request,
    /// The postcard of the values.
    bytes: Vec<u8>,
    /// The number of streams among them.
    streams: u32,
}

/// A request's answer.
#[derive(Debug, Serialize, Deserialize)]
struct Answer {
    /// The postcard of the values.
    bytes: Vec<u8>,
    /// The number of streams among them.
    streams: u32,
}

/// The handler of [`ALPN`]: each request of a connection handed to the kernel.
#[derive(Debug, Clone)]
struct Accept(Inbound);

impl ProtocolHandler for Accept {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let streams = Streams::accept(connection.clone());
        while let Ok((send, recv)) = connection.accept_bi().await {
            let (inbound, connection, streams) =
                (self.0.clone(), connection.clone(), streams.clone());
            tokio::spawn(answer(inbound, connection, streams, send, recv));
        }
        Ok(())
    }
}

/// The handler of iroh-blobs' protocol: each stream of a connection handed to the kernel.
#[derive(Debug, Clone)]
struct Blobs(Inbound);

impl ProtocolHandler for Blobs {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let peer = connection.remote_id();
        while let Ok((send, recv)) = connection.accept_bi().await {
            let inbound = self.0.clone();
            tokio::spawn(async move { inbound.blobs(peer, stream(send, recv)).await });
        }
        Ok(())
    }
}

/// Answers the request `recv` reads, writing its answer to `send` and opening its streams on
/// `connection`.
async fn answer(
    inbound: Inbound,
    connection: Connection,
    streams: Arc<Streams>,
    mut send: SendStream,
    mut recv: RecvStream,
) {
    let Ok(head) = recv.read_to_end(LIMIT).await else {
        return;
    };
    let (answer, pipes) = match locket::decode::<Head>(&head) {
        Ok(head) => {
            let id = head.id;
            let pipes = (0..head.streams)
                .map(|index| streams.expect(id, index))
                .collect();
            let message = Message {
                value: head.bytes,
                streams: pipes,
            };
            let answered = inbound
                .request(connection.remote_id(), head.request, message)
                .await;
            match answered.and_then(|message| Ok((count(&message.streams)?, message))) {
                Ok((count, message)) => {
                    let answer = Answer {
                        bytes: message.value,
                        streams: count,
                    };
                    (Ok(answer), Some((id, message.streams)))
                }
                Err(error) => (Err(error), None),
            }
        }
        Err(error) => (Err(error), None),
    };
    if send.write_all(&locket::encode(&answer)).await.is_err() || send.finish().is_err() {
        return;
    }
    if let Some((id, pipes)) = pipes {
        for (index, pipe) in (0..).zip(pipes) {
            tokio::spawn(send_stream(connection.clone(), id, index, pipe));
        }
    }
}

/// Returns the number of `streams`.
fn count(streams: &[Pipe]) -> Result<u32> {
    u32::try_from(streams.len()).map_err(|_| Error::Reject("too many streams".into()))
}

/// Opens a stream on `connection` named by the request `id` and `index`, and writes `pipe` to it
/// as frames: each chunk of bytes as its length and the bytes, then a length of zero and the
/// postcard of how the pipe ended, to the stream's end.
async fn send_stream(connection: Connection, id: u64, index: u32, mut pipe: Pipe) {
    let Ok(mut send) = connection.open_uni().await else {
        return;
    };
    let mut name = [0; NAME];
    name[..8].copy_from_slice(&id.to_le_bytes());
    name[8..].copy_from_slice(&index.to_le_bytes());
    if send.write_all(&name).await.is_err() {
        return;
    }
    let ended = loop {
        match pipe.next().await {
            Some(Ok(chunk)) if chunk.is_empty() => {}
            Some(Ok(chunk)) => {
                let Ok(length) = u32::try_from(chunk.len()) else {
                    break Err(Error::Reject("a chunk past 4 GiB".into()));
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
        send.write_all(&locket::encode(&ended)).await
    };
    if written.await.is_ok() {
        drop(send.finish());
    }
}

/// Returns the pipe of the frames `recv` reads, which [`send_stream`] wrote: it ends with
/// [`Error::Retry`] where the stream is cut before its end.
fn frames(recv: RecvStream) -> Pipe {
    let chunks = stream::unfold(Some(recv), |recv| async move {
        let mut recv = recv?;
        let cut = |error: &dyn fmt::Display| Error::Retry(format!("the stream was cut: {error}"));
        let mut length = [0; 4];
        if let Err(error) = recv.read_exact(&mut length).await {
            return Some((Err(cut(&error)), None));
        }
        let length = u32::from_le_bytes(length) as usize;
        if length > LIMIT {
            return Some((Err(Error::Reject("a frame past the limit".into())), None));
        }
        if length == 0 {
            let ended = match recv.read_to_end(LIMIT).await {
                Ok(ended) => locket::decode::<Result<()>>(&ended).and_then(|ended| ended),
                Err(error) => Err(cut(&error)),
            };
            return ended.err().map(|error| (Err(error), None));
        }
        let mut chunk = vec![0; length];
        match recv.read_exact(&mut chunk).await {
            Ok(()) => Some((Ok(Bytes::from(chunk)), Some(recv))),
            Err(error) => Some((Err(cut(&error)), None)),
        }
    });
    Box::pin(chunks)
}

/// The streams that arrive on a connection, each held until its request expects it.
struct Streams {
    /// Each stream by its request's id and its index; `None` once the connection is closed.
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

    /// Hands `recv`, the stream `index` of the request `id`, to the pipe that expects it, or holds
    /// it until one does.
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

    /// Returns the pipe of the stream `index` of the request `id`, which reads it once it arrives,
    /// and ends with an error where the connection closes first.
    fn expect(&self, id: u64, index: u32) -> Pipe {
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
                let lost = Error::Retry("the connection closed".into());
                stream::iter([Err(lost)]).right_stream()
            }
        });
        Box::pin(chunks)
    }
}

/// Returns the stream of one QUIC stream's halves.
fn stream(send: SendStream, recv: RecvStream) -> Stream {
    Stream {
        send: Box::pin(send),
        recv: Box::pin(recv),
    }
}

/// Returns the guard of `mutex`, whose state every holder leaves whole.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Returns the error of a request `peer` did not answer.
fn unreachable(peer: EndpointId, error: &dyn fmt::Display) -> Error {
    Error::Retry(format!("`{}` is unreachable: {error}", peer.fmt_short()))
}

/// Returns the relays of the endpoint of the host of `credential`: iroh's default relays, and the
/// relay it carries beside them.
fn relays(credential: &Credential<Host>) -> RelayMode {
    let default = iroh::endpoint::default_relay_mode();
    let Some(relay) = credential.relay() else {
        return default;
    };
    let relays = default.relay_map();
    relays.insert(relay.clone(), Arc::new(RelayConfig::from(relay.clone())));
    RelayMode::Custom(relays)
}

#[cfg(test)]
mod tests {
    use identity::{Names, Root, Seed};

    use super::*;

    // A credential that carries the locket's relay binds on it and iroh's default relays; one
    // that carries none, on iroh's default relays alone.
    #[test]
    fn an_endpoint_uses_iroh_s_default_relays_and_the_relay_its_credential_carries() {
        let root = Seed::<Root>::generate();
        let names = Names {
            locket: Name::from_static("home"),
            host: Name::from_static("exeter"),
        };
        let relay: iroh::RelayUrl = "https://relay.example.org".parse().expect("a relay's URL");
        let carried = Credential::new(&root, names.clone(), Some(relay.clone()));
        let default = iroh::endpoint::default_relay_mode().relay_map();
        let mut expected: Vec<iroh::RelayUrl> = default.urls();
        expected.push(relay);
        expected.sort();
        let mut urls: Vec<iroh::RelayUrl> = relays(&carried).relay_map().urls();
        urls.sort();
        assert_eq!(urls, expected);
        assert!(!default.is_empty());
        let none = Credential::new(&root, names, None);
        assert_eq!(relays(&none), iroh::endpoint::default_relay_mode());
    }
}
