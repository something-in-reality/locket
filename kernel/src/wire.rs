//! [`Wire`]: what carries requests between kernels, and [`Iroh`], irpc over iroh.
//!
//! The wire carries two things: a [`Request`], bytes in and bytes or an [`Error`] out, and an
//! [`Http`] request, its head and then its body's frames each way. It names the peer each
//! arrives from; the receiving kernel names the principal from the peer and the [`Sender`] it
//! states.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use bytes::Bytes;
use futures::future::BoxFuture;
use http::{HeaderMap, HeaderName, HeaderValue};
use http_body_util::{BodyExt as _, StreamBody};
use identity::{EndpointId, SecretKey};
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use irpc::WithChannels;
use irpc::channel::mpsc;
use locket::{Error, Interface, Result};
use serde::{Deserialize, Serialize};

use crate::inner::Inner;

pub use wasmtime_wasi_http::WasiBody as Body;

/// A `wasi:http` request as the kernel hands it on.
pub type HttpRequest = http::Request<Body>;

/// A `wasi:http` response as the kernel hands it back.
pub type HttpResponse = http::Response<Body>;

/// Carries requests between kernels.
pub trait Wire: Send + Sync + 'static {
    /// Returns this kernel's endpoint id.
    fn id(&self) -> EndpointId;

    /// Hands each request that arrives to `inbound`.
    fn listen(&self, inbound: Inbound);

    /// Sends `request` to the kernel `peer`, and returns its response.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the peer is unreachable, and the peer's error otherwise.
    fn send(&self, peer: EndpointId, request: Request) -> BoxFuture<'static, Result<Vec<u8>>>;

    /// Sends `request` to the kernel `peer`, and returns its response.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the peer is unreachable.
    fn http(&self, peer: EndpointId, request: Http) -> BoxFuture<'static, Result<HttpResponse>>;
}

/// A request between kernels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// Who sends it, as the sending kernel states it.
    pub sender: Sender,
    /// The component it is for.
    pub target: String,
    /// The package, by name and major version.
    pub package: String,
    /// The import it was sent on.
    pub interface: Interface,
    /// The request's bytes.
    pub bytes: Vec<u8>,
}

/// A `wasi:http` request between kernels.
#[derive(Debug)]
pub struct Http {
    /// Who sends it, as the sending kernel states it.
    pub sender: Sender,
    /// The component whose `wasi:http/handler` it is for.
    pub target: String,
    /// The request, its principal in [`locket::PRINCIPAL`].
    pub request: HttpRequest,
}

/// Who sends a request, as the sending kernel states it. The receiving kernel names the
/// principal from it and from the peer.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Sender {
    /// The component that sends it; `None` for the kernel itself.
    pub component: Option<String>,
    /// An operator's token for its endpoint, signed by the locket's key.
    pub token: Option<String>,
}

/// Where a wire hands the requests that arrive: the kernel that listens.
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
    /// Returns [`Error::Reject`] where the kernel does not admit the principal, and the
    /// handler's error otherwise.
    pub async fn request(&self, peer: EndpointId, request: Request) -> Result<Vec<u8>> {
        match self.0.upgrade() {
            Some(inner) => inner.inbound(peer, request).await,
            None => Err(Error::Retry("kernel stopped".into())),
        }
    }

    /// Delivers `request` from `peer`, and returns its response: one of the kernel's own where
    /// it does not deliver it.
    pub async fn http(&self, peer: EndpointId, request: Http) -> HttpResponse {
        match self.0.upgrade() {
            Some(inner) => inner.inbound_http(peer, request).await,
            None => crate::web::status(http::StatusCode::SERVICE_UNAVAILABLE),
        }
    }
}

/// The ALPN of the wire between kernels.
pub const ALPN: &[u8] = b"locket/kernel/1";

/// The wire as irpc over an iroh endpoint, on [`ALPN`].
pub struct Iroh {
    endpoint: iroh::Endpoint,
    router: Mutex<Option<iroh::protocol::Router>>,
    clients: Mutex<HashMap<EndpointId, irpc::Client<protocol::Protocol>>>,
}

impl fmt::Debug for Iroh {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Iroh").field(&self.endpoint.id()).finish()
    }
}

impl Iroh {
    /// Binds an endpoint under `key`, on n0's relays.
    ///
    /// # Errors
    ///
    /// Returns iroh's error where the endpoint does not bind.
    pub async fn bind(key: SecretKey) -> Result<Iroh, iroh::endpoint::BindError> {
        let endpoint = iroh::Endpoint::builder(iroh::endpoint::presets::N0)
            .secret_key(key)
            .bind()
            .await?;
        Ok(Iroh::new(endpoint))
    }

    /// Returns the wire on `endpoint`.
    pub fn new(endpoint: iroh::Endpoint) -> Iroh {
        Iroh {
            endpoint,
            router: Mutex::default(),
            clients: Mutex::default(),
        }
    }

    /// Returns the client of `peer`'s kernel, connected on its first request.
    fn client(&self, peer: EndpointId) -> irpc::Client<protocol::Protocol> {
        let mut clients = self.clients.lock().unwrap_or_else(PoisonError::into_inner);
        clients
            .entry(peer)
            .or_insert_with(|| irpc::Client::iroh(self.endpoint.clone(), peer, ALPN))
            .clone()
    }
}

impl Wire for Iroh {
    fn id(&self) -> EndpointId {
        self.endpoint.id()
    }

    fn listen(&self, inbound: Inbound) {
        let router = iroh::protocol::Router::builder(self.endpoint.clone())
            .accept(ALPN, Accept(inbound))
            .spawn();
        *self.router.lock().unwrap_or_else(PoisonError::into_inner) = Some(router);
    }

    fn send(&self, peer: EndpointId, request: Request) -> BoxFuture<'static, Result<Vec<u8>>> {
        let client = self.client(peer);
        Box::pin(async move {
            client
                .rpc(protocol::Deliver { request })
                .await
                .unwrap_or_else(|error| Err(unreachable(peer, &error)))
        })
    }

    fn http(&self, peer: EndpointId, request: Http) -> BoxFuture<'static, Result<HttpResponse>> {
        let client = self.client(peer);
        Box::pin(async move {
            let (parts, body) = request.request.into_parts();
            let head = protocol::Head {
                sender: request.sender,
                target: request.target,
                method: parts.method.to_string(),
                uri: parts.uri.to_string(),
                headers: fields(&parts.headers),
            };
            let exchange = client
                .bidi_streaming(protocol::Exchange { head }, 16, 16)
                .await;
            let (frames, mut replies) = exchange.map_err(|error| unreachable(peer, &error))?;
            tokio::spawn(forward(body, frames, |frame| frame));
            let (status, headers) = match replies.recv().await {
                Ok(Some(protocol::Reply::Head(status, headers))) => (status, headers),
                Ok(_) => return Err(Error::Retry(format!("`{peer}` answered no response"))),
                Err(error) => return Err(unreachable(peer, &error)),
            };
            let body = body_of(replies, |reply| match reply {
                protocol::Reply::Frame(frame) => frame,
                protocol::Reply::Head(..) => protocol::Frame::Error("second response head".into()),
            });
            let mut response = http::Response::new(body);
            *response.status_mut() =
                http::StatusCode::from_u16(status).unwrap_or(http::StatusCode::BAD_GATEWAY);
            *response.headers_mut() = header_map(headers);
            Ok(response)
        })
    }
}

/// Returns the error of a request `peer` did not answer.
fn unreachable(peer: EndpointId, error: &dyn std::error::Error) -> Error {
    Error::Retry(format!("`{peer}` is unreachable: {error}"))
}

/// The handler of [`ALPN`]: each request handed to the kernel, from the peer the connection is
/// from.
#[derive(Debug, Clone)]
struct Accept(Inbound);

impl ProtocolHandler for Accept {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let peer = connection.remote_id();
        loop {
            let message = match irpc::rpc::read_request::<protocol::Protocol>(&connection).await {
                Ok(Some(message)) => message,
                Ok(None) => return Ok(()),
                Err(error) => return Err(AcceptError::from_err(error)),
            };
            let inbound = self.0.clone();
            tokio::spawn(async move {
                match message {
                    protocol::Message::Deliver(WithChannels { inner, tx, .. }) => {
                        let response = inbound.request(peer, inner.request).await;
                        drop(tx.send(response).await);
                    }
                    protocol::Message::Exchange(WithChannels { inner, tx, rx, .. }) => {
                        exchange(&inbound, peer, inner.head, rx, tx).await;
                    }
                }
            });
        }
    }
}

/// Answers the `wasi:http` request of `head` and the frames of `rx` from `peer`, replying on
/// `tx`.
async fn exchange(
    inbound: &Inbound,
    peer: EndpointId,
    head: protocol::Head,
    rx: mpsc::Receiver<protocol::Frame>,
    tx: mpsc::Sender<protocol::Reply>,
) {
    let mut request = http::Request::new(body_of(rx, |frame| frame));
    *request.method_mut() = head.method.parse().unwrap_or_default();
    *request.uri_mut() = head.uri.parse().unwrap_or_default();
    *request.headers_mut() = header_map(head.headers);
    let http = Http {
        sender: head.sender,
        target: head.target,
        request,
    };
    let response = inbound.http(peer, http).await;
    let (parts, body) = response.into_parts();
    let head = protocol::Reply::Head(parts.status.as_u16(), fields(&parts.headers));
    if tx.send(head).await.is_ok() {
        forward(body, tx, protocol::Reply::Frame).await;
    }
}

/// Sends each frame of `body` on `tx`, as `wrap` makes it a message.
async fn forward<T: irpc::RpcMessage>(
    mut body: Body,
    tx: mpsc::Sender<T>,
    wrap: fn(protocol::Frame) -> T,
) {
    while let Some(frame) = body.frame().await {
        let frame = match frame {
            Ok(frame) => match frame.into_data() {
                Ok(data) => protocol::Frame::Data(data.to_vec()),
                Err(frame) => match frame.into_trailers() {
                    Ok(trailers) => protocol::Frame::Trailers(fields(&trailers)),
                    Err(_) => continue,
                },
            },
            Err(error) => protocol::Frame::Error(error.to_string()),
        };
        let last = matches!(frame, protocol::Frame::Error(_));
        if tx.send(wrap(frame)).await.is_err() || last {
            return;
        }
    }
}

/// Returns the body of the frames `rx` receives, as `unwrap` reads each message.
fn body_of<T: irpc::RpcMessage>(rx: mpsc::Receiver<T>, unwrap: fn(T) -> protocol::Frame) -> Body {
    let frames = futures::stream::unfold(Some(rx), move |rx| async move {
        let mut rx = rx?;
        let frame = match rx.recv().await {
            Ok(Some(message)) => unwrap(message),
            Ok(None) => return None,
            Err(error) => protocol::Frame::Error(error.to_string()),
        };
        Some(match frame {
            protocol::Frame::Data(data) => {
                (Ok(http_body::Frame::data(Bytes::from(data))), Some(rx))
            }
            protocol::Frame::Trailers(trailers) => (
                Ok(http_body::Frame::trailers(header_map(trailers))),
                Some(rx),
            ),
            protocol::Frame::Error(error) => (
                Err(wasmtime_wasi_http::Error::InternalError(Some(error))),
                None,
            ),
        })
    });
    StreamBody::new(frames).boxed_unsync()
}

/// Returns the fields of `headers`, in order.
fn fields(headers: &HeaderMap) -> Vec<(String, Vec<u8>)> {
    headers
        .iter()
        .map(|(name, value)| (name.as_str().to_owned(), value.as_bytes().to_vec()))
        .collect()
}

/// Returns the headers of `fields`, without those that are no header.
fn header_map(fields: Vec<(String, Vec<u8>)>) -> HeaderMap {
    fields
        .into_iter()
        .filter_map(|(name, value)| {
            Some((
                HeaderName::try_from(name).ok()?,
                HeaderValue::try_from(value).ok()?,
            ))
        })
        .collect()
}

/// The messages of the wire.
#[allow(
    unreachable_pub,
    missing_debug_implementations,
    reason = "generated by irpc"
)]
mod protocol {
    use irpc::channel::{mpsc, oneshot};
    use irpc::rpc_requests;
    use serde::{Deserialize, Serialize};

    use super::{Request, Sender};

    /// The requests a kernel answers another.
    #[rpc_requests(message = Message)]
    #[derive(Debug, Serialize, Deserialize)]
    pub(super) enum Protocol {
        /// Delivers a request.
        #[rpc(tx = oneshot::Sender<locket::Result<Vec<u8>>>)]
        #[wrap(Deliver)]
        Deliver {
            /// The request.
            request: Request,
        },
        /// Exchanges a `wasi:http` request's frames for its response's.
        #[rpc(rx = mpsc::Receiver<Frame>, tx = mpsc::Sender<Reply>)]
        #[wrap(Exchange)]
        Exchange {
            /// The request's head.
            head: Head,
        },
    }

    /// The head of a `wasi:http` request.
    #[derive(Debug, Serialize, Deserialize)]
    pub(super) struct Head {
        pub(super) sender: Sender,
        pub(super) target: String,
        pub(super) method: String,
        pub(super) uri: String,
        pub(super) headers: Vec<(String, Vec<u8>)>,
    }

    /// A frame of a body.
    #[derive(Debug, Serialize, Deserialize)]
    pub(super) enum Frame {
        /// Bytes of the body.
        Data(Vec<u8>),
        /// The trailers, which end it.
        Trailers(Vec<(String, Vec<u8>)>),
        /// Why the body ends short.
        Error(String),
    }

    /// What a kernel replies to a `wasi:http` request: the response's head, then its frames.
    #[derive(Debug, Serialize, Deserialize)]
    pub(super) enum Reply {
        /// The status and the headers.
        Head(u16, Vec<(String, Vec<u8>)>),
        /// A frame of the body.
        Frame(Frame),
    }
}

/// Returns the wire's handle of `inner`.
pub(crate) fn inbound(inner: &Arc<Inner>) -> Inbound {
    Inbound(Arc::downgrade(inner))
}
