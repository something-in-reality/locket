//! [`Wire`]: requests between kernels on iroh endpoints, on [`ALPN`].
//!
//! A request is one bidirectional QUIC stream: the requester writes its [`Head`] (the request's
//! id, the target component, the interface, the function and the values) and finishes; the
//! responder writes its [`Answer`] or [`Error`] and finishes. Each stream among a message's
//! values is a unidirectional QUIC stream of its own, opened by the side that writes it, whose
//! first bytes name the request's id and the stream's index among the message's streams; then
//! come its bytes in frames, and last how it ended. A cut connection ends every stream on it
//! with [`Error::Retry`], and every request in flight on it.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use futures::future::BoxFuture;
use futures::{StreamExt as _, stream};
use iroh::endpoint::{Connection, RecvStream};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, EndpointId};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::link::{Error, Message, Pipe, Target};

/// The ALPN of requests between kernels.
pub const ALPN: &[u8] = b"locket/link/0";

/// The bytes of a head or an answer at most.
const LIMIT: usize = 64 << 20;

/// The bytes that name a stream: its request's id and its index, little-endian.
const NAME: usize = 12;

/// The wire of a kernel: the targets it serves to others, and its connections to them.
pub struct Wire {
    endpoint: Endpoint,
    served: Arc<Served>,
    peers: tokio::sync::Mutex<HashMap<EndpointId, Arc<Peer>>>,
    next: AtomicU64,
    _router: Router,
}

impl fmt::Debug for Wire {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Wire").field(&self.endpoint.id()).finish()
    }
}

impl Wire {
    /// Returns the wire on `endpoint`, answering requests on [`ALPN`].
    pub fn new(endpoint: Endpoint) -> Arc<Wire> {
        let served = Arc::new(Served::default());
        let accept = Accept {
            served: served.clone(),
        };
        let router = Router::builder(endpoint.clone()).accept(ALPN, accept).spawn();
        Arc::new(Wire {
            endpoint,
            served,
            peers: tokio::sync::Mutex::default(),
            next: AtomicU64::new(0),
            _router: router,
        })
    }

    /// Answers the requests of other kernels to `interface` of `component` with `target`.
    pub fn serve(&self, component: &str, interface: &str, target: Arc<dyn Target>) {
        let key = (component.to_owned(), interface.to_owned());
        lock(&self.served.0).insert(key, target);
    }

    /// Returns the target of `interface` of `component` on the kernel `peer`.
    pub fn target(self: &Arc<Self>, peer: EndpointId, component: &str, interface: &str) -> Arc<dyn Target> {
        Arc::new(Remote {
            wire: self.clone(),
            peer,
            component: component.to_owned(),
            interface: interface.to_owned(),
        })
    }

    /// Returns the connection to `id`, connecting where there is none open.
    async fn peer(&self, id: EndpointId) -> Result<Arc<Peer>, Error> {
        let mut peers = self.peers.lock().await;
        if let Some(peer) = peers.get(&id)
            && peer.connection.close_reason().is_none()
        {
            return Ok(peer.clone());
        }
        let connection = self.endpoint.connect(id, ALPN).await;
        let connection = connection.map_err(|error| unreachable(id, &error))?;
        let streams = Streams::accept(connection.clone());
        let peer = Arc::new(Peer {
            connection,
            streams,
        });
        peers.insert(id, peer.clone());
        Ok(peer)
    }
}

/// The targets a kernel serves, by component and interface.
#[derive(Default)]
struct Served(Mutex<HashMap<(String, String), Arc<dyn Target>>>);

/// A connection to another kernel, and the streams that arrive on it.
struct Peer {
    connection: Connection,
    streams: Arc<Streams>,
}

/// The head of a request.
#[derive(Debug, Serialize, Deserialize)]
struct Head {
    /// Unique among the requests on its connection.
    id: u64,
    component: String,
    interface: String,
    function: String,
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

/// The target of an interface on another kernel.
struct Remote {
    wire: Arc<Wire>,
    peer: EndpointId,
    component: String,
    interface: String,
}

impl Target for Remote {
    fn call(&self, function: &str, request: Message) -> BoxFuture<'static, Result<Message, Error>> {
        let (wire, id) = (self.wire.clone(), self.peer);
        let (component, interface) = (self.component.clone(), self.interface.clone());
        let function = function.to_owned();
        Box::pin(async move {
            let peer = wire.peer(id).await?;
            let cut = |error: &dyn fmt::Display| unreachable(id, error);
            let (mut send, mut recv) = peer.connection.open_bi().await.map_err(|e| cut(&e))?;
            let request_id = wire.next.fetch_add(1, Ordering::Relaxed);
            let head = Head {
                id: request_id,
                component,
                interface,
                function,
                bytes: request.bytes,
                streams: count(&request.streams)?,
            };
            let head = postcard::to_allocvec(&head).map_err(|e| Error::Reject(e.to_string()))?;
            send.write_all(&head).await.map_err(|e| cut(&e))?;
            send.finish().map_err(|e| cut(&e))?;
            for (index, pipe) in (0..).zip(request.streams) {
                tokio::spawn(send_stream(peer.connection.clone(), request_id, index, pipe));
            }
            let answer = recv.read_to_end(LIMIT).await.map_err(|e| cut(&e))?;
            let answer: Result<Answer, Error> = postcard::from_bytes(&answer)
                .map_err(|e| Error::Reject(format!("the answer does not decode: {e}")))?;
            let answer = answer?;
            let streams = (0..answer.streams)
                .map(|index| peer.streams.expect(request_id, index))
                .collect();
            Ok(Message {
                bytes: answer.bytes,
                streams,
            })
        })
    }
}

/// The handler of [`ALPN`]: each request of a connection answered by the target it names.
struct Accept {
    served: Arc<Served>,
}

impl fmt::Debug for Accept {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Accept").finish_non_exhaustive()
    }
}

impl ProtocolHandler for Accept {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let streams = Streams::accept(connection.clone());
        while let Ok((send, recv)) = connection.accept_bi().await {
            let (served, connection, streams) =
                (self.served.clone(), connection.clone(), streams.clone());
            tokio::spawn(answer(served, connection, streams, send, recv));
        }
        Ok(())
    }
}

/// Answers the request `recv` reads, writing its answer to `send` and opening its streams on
/// `connection`.
async fn answer(
    served: Arc<Served>,
    connection: Connection,
    streams: Arc<Streams>,
    mut send: iroh::endpoint::SendStream,
    mut recv: RecvStream,
) {
    let Ok(head) = recv.read_to_end(LIMIT).await else {
        return;
    };
    let head: Head = match postcard::from_bytes(&head) {
        Ok(head) => head,
        Err(error) => {
            let refused = Err::<Answer, _>(Error::Reject(format!("the head does not decode: {error}")));
            if let Ok(bytes) = postcard::to_allocvec(&refused) {
                drop(send.write_all(&bytes).await);
                drop(send.finish());
            }
            return;
        }
    };
    let id = head.id;
    let pipes = (0..head.streams).map(|index| streams.expect(id, index)).collect();
    let target = lock(&served.0)
        .get(&(head.component.clone(), head.interface.clone()))
        .cloned();
    let answered = match target {
        Some(target) => {
            let request = Message {
                bytes: head.bytes,
                streams: pipes,
            };
            target.call(&head.function, request).await
        }
        None => Err(Error::Reject(format!(
            "`{}` does not serve `{}`",
            head.component, head.interface
        ))),
    };
    let (answer, pipes) = match answered {
        Ok(message) => match count(&message.streams) {
            Ok(streams) => {
                let answer = Answer {
                    bytes: message.bytes,
                    streams,
                };
                (Ok(answer), message.streams)
            }
            Err(error) => (Err(error), Vec::new()),
        },
        Err(error) => (Err(error), Vec::new()),
    };
    let Ok(bytes) = postcard::to_allocvec(&answer) else {
        return;
    };
    if send.write_all(&bytes).await.is_err() || send.finish().is_err() {
        return;
    }
    for (index, pipe) in (0..).zip(pipes) {
        tokio::spawn(send_stream(connection.clone(), id, index, pipe));
    }
}

/// Returns the number of `streams`.
fn count(streams: &[Pipe]) -> Result<u32, Error> {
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
    let Ok(ended) = postcard::to_allocvec(&ended) else {
        return;
    };
    if send.write_all(&0u32.to_le_bytes()).await.is_ok() && send.write_all(&ended).await.is_ok() {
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
                Ok(ended) => postcard::from_bytes::<Result<(), Error>>(&ended)
                    .unwrap_or_else(|error| Err(Error::Reject(format!("the end does not decode: {error}")))),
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

/// Returns the guard of `mutex`, whose state every holder leaves whole.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Returns the error of a request `peer` did not answer.
fn unreachable(peer: EndpointId, error: &dyn fmt::Display) -> Error {
    Error::Retry(format!("`{}` is unreachable: {error}", peer.fmt_short()))
}
