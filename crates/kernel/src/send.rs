//! [`SystemInternet`]: resolves names with the system's resolver, and sends a request to the
//! address the kernel checked, over HTTP/1.1. Over TLS it uses rustls's default provider,
//! aws-lc-rs, and verifies the request's host against the Mozilla roots in `webpki-roots`.
//!
//! `connect_timeout` covers the TCP connect, the TLS handshake and the HTTP handshake.
//! `first_byte_timeout` covers the wait for the response's head, and `between_bytes_timeout`
//! each wait for the response's next frame. Each defaults to ten minutes if the request does not
//! specify it.

use std::future::{Future, poll_fn};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::{Pin, pin};
use std::sync::{Arc, LazyLock};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::Bytes;
use futures::future::BoxFuture;
use http::uri::Scheme;
use http::{Request, Response, Uri};
use http_body::{Body, Frame, SizeHint};
use http_body_util::BodyExt as _;
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use wasmtime_wasi_http::{Error, RequestOptions};

use crate::web::{HttpRequest, HttpResponse, Internet, Io};

/// The maximum time a request waits at each step if its options specify no timeout.
const TIMEOUT: Duration = Duration::from_secs(600);

/// The TLS configuration of every request: the Mozilla roots and no client certificate.
static TLS: LazyLock<Arc<rustls::ClientConfig>> = LazyLock::new(|| {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.into(),
    };
    Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
});

/// A connection's stream: TCP, or TLS over TCP.
trait Stream: AsyncRead + AsyncWrite + Send + Sync + Unpin + 'static {}
impl<T> Stream for T where T: AsyncRead + AsyncWrite + Send + Sync + Unpin + 'static {}

/// The kernel's own [`Internet`]: the system's resolver and connections over TCP.
pub(crate) struct SystemInternet;

impl Internet for SystemInternet {
    fn resolve(&self, name: &str) -> BoxFuture<'static, io::Result<Vec<IpAddr>>> {
        let name = name.to_owned();
        Box::pin(async move {
            let resolved = tokio::net::lookup_host((name.as_str(), 0)).await?;
            Ok(resolved
                .map(|address| address.ip().to_canonical())
                .collect())
        })
    }

    fn send(
        &self,
        address: SocketAddr,
        request: HttpRequest,
        options: Option<RequestOptions>,
    ) -> BoxFuture<'static, Result<(HttpResponse, Io), Error>> {
        Box::pin(async move {
            let (response, io) = send(address, request, options).await?;
            let io: Io = Box::pin(io);
            Ok((response.map(|body| body.boxed_unsync()), io))
        })
    }
}

/// Sends `request` with `options` over a connection to `address`. Returns the response and a
/// future that drives the connection's I/O and completes with the connection's error, if any.
///
/// # Errors
///
/// The [`Error`] of the step that failed: the URI, the connection, TLS, HTTP or a timeout.
async fn send(
    address: SocketAddr,
    mut request: Request<impl Body<Data = Bytes, Error = Error> + Send + 'static>,
    options: Option<RequestOptions>,
) -> Result<
    (
        Response<impl Body<Data = Bytes, Error = Error>>,
        impl Future<Output = Result<(), Error>> + Send,
    ),
    Error,
> {
    let uri = request.uri();
    let host = uri.host().ok_or(Error::HttpRequestUriInvalid)?.to_owned();
    let tls = uri.scheme() == Some(&Scheme::HTTPS);
    let timeout = |of: fn(&RequestOptions) -> Option<Duration>| {
        options.as_ref().and_then(of).unwrap_or(TIMEOUT)
    };
    let connect_timeout = timeout(|options| options.connect_timeout);
    let first_byte_timeout = timeout(|options| options.first_byte_timeout);
    let between_bytes_timeout = timeout(|options| options.between_bytes_timeout);
    let connect = async {
        let stream = TcpStream::connect(address).await.map_err(Error::Connect)?;
        let stream: Box<dyn Stream> = if tls {
            let name = server_name(&host)?;
            let connector = tokio_rustls::TlsConnector::from(Arc::clone(&TLS));
            Box::new(connector.connect(name, stream).await.map_err(Error::Tls)?)
        } else {
            Box::new(stream)
        };
        hyper::client::conn::http1::Builder::new()
            .handshake(TokioIo::new(stream))
            .await
            .map_err(Error::from)
    };
    let (mut sender, connection) = tokio::time::timeout(connect_timeout, connect)
        .await
        .map_err(|_| Error::ConnectionTimeout)??;
    // The request's head contains only the path. The scheme and authority are only sent to a
    // proxy.
    *request.uri_mut() = Uri::builder()
        .path_and_query(
            request
                .uri()
                .path_and_query()
                .map_or("/", |path| path.as_str()),
        )
        .build()
        .map_err(|_| Error::HttpRequestUriInvalid)?;
    let sent = async move {
        let response = tokio::time::timeout(first_byte_timeout, sender.send_request(request))
            .await
            .map_err(|_| Error::ConnectionReadTimeout)?
            .map_err(Error::from)?;
        // tokio rejects an interval of zero.
        let between = between_bytes_timeout.max(Duration::from_nanos(1));
        let mut timer = tokio::time::interval(between);
        timer.reset();
        Ok(response.map(|incoming| Incoming { incoming, timer }))
    };
    let mut sent = pin!(sent);
    let mut connection = Some(connection);
    let response = poll_fn(|cx| match sent.as_mut().poll(cx) {
        Poll::Ready(answered) => Poll::Ready(answered),
        Poll::Pending => {
            let Some(driving) = connection.as_mut() else {
                return Poll::Pending;
            };
            let ended = ready!(Pin::new(driving).poll(cx));
            connection = None;
            match ended {
                Ok(()) => sent.as_mut().poll(cx),
                Err(error) => Poll::Ready(Err(Error::from(error))),
            }
        }
    })
    .await?;
    let io = async move {
        let Some(connection) = connection else {
            return Ok(());
        };
        connection.await.map_err(|error| {
            if error.is_timeout() {
                Error::HttpResponseTimeout
            } else {
                Error::from(error)
            }
        })
    };
    Ok((response, io))
}

/// Returns the server name to verify `host` against: an IP address or a DNS name.
///
/// # Errors
///
/// [`Error::HttpRequestUriInvalid`] if `host` is neither.
fn server_name(host: &str) -> Result<ServerName<'static>, Error> {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(address) = host.parse::<IpAddr>() {
        return Ok(ServerName::from(address));
    }
    ServerName::try_from(host.to_owned()).map_err(|_| Error::HttpRequestUriInvalid)
}

/// A response's body, which fails if no frame arrives within its timer's period.
struct Incoming {
    incoming: hyper::body::Incoming,
    timer: tokio::time::Interval,
}

impl Body for Incoming {
    type Data = Bytes;
    type Error = Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Error>>> {
        match Pin::new(&mut self.incoming).poll_frame(cx) {
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some(Err(error))) => Poll::Ready(Some(Err(if error.is_timeout() {
                Error::HttpResponseTimeout
            } else {
                Error::from(error)
            }))),
            Poll::Ready(Some(Ok(frame))) => {
                self.timer.reset();
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Pending => {
                ready!(self.timer.poll_tick(cx));
                Poll::Ready(Some(Err(Error::ConnectionReadTimeout)))
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.incoming.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.incoming.size_hint()
    }
}
