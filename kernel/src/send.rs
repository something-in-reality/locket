//! An outgoing request of a component's `wasi:http/client`, sent to the internet over HTTP/1.1,
//! and over TLS with rustls's default provider, aws-lc-rs, verifying the host by the Mozilla roots
//! `webpki-roots` carries.
//!
//! `connect_timeout` covers the TCP connect, the TLS handshake and the HTTP handshake;
//! `first_byte_timeout` the wait for the response's head; `between_bytes_timeout` each wait for
//! the next of the response's frames. Each is ten minutes where the request states none.

use std::future::{Future, poll_fn};
use std::pin::{Pin, pin};
use std::sync::{Arc, LazyLock};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::Bytes;
use http::uri::Scheme;
use http::{Request, Response, Uri};
use http_body::{Body, Frame, SizeHint};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use wasmtime_wasi_http::{Error, RequestOptions};

/// The longest a request waits at each step where its options state no timeout.
const TIMEOUT: Duration = Duration::from_secs(600);

/// The TLS configuration of every request: the Mozilla roots, no client certificate.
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

/// A connection's stream: TCP, or TLS over it.
trait Stream: AsyncRead + AsyncWrite + Send + Sync + Unpin + 'static {}
impl<T> Stream for T where T: AsyncRead + AsyncWrite + Send + Sync + Unpin + 'static {}

/// Sends `request` with `options`; returns the response, and the future of the connection's I/O,
/// which ends with the error the connection failed with, if any.
///
/// # Errors
///
/// The [`Error`] of the step that failed: the URI, the connection, TLS, HTTP or a timeout.
pub(crate) async fn send(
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
    let authority = uri.authority().ok_or(Error::HttpRequestUriInvalid)?;
    let tls = uri.scheme() == Some(&Scheme::HTTPS);
    let host = authority.host().to_owned();
    let authority = match authority.port() {
        Some(_) => authority.to_string(),
        None => format!("{authority}:{}", if tls { 443 } else { 80 }),
    };
    let timeout = |of: fn(&RequestOptions) -> Option<Duration>| {
        options.as_ref().and_then(of).unwrap_or(TIMEOUT)
    };
    let connect_timeout = timeout(|options| options.connect_timeout);
    let first_byte_timeout = timeout(|options| options.first_byte_timeout);
    let between_bytes_timeout = timeout(|options| options.between_bytes_timeout);
    let connect = async {
        let stream = TcpStream::connect(&authority)
            .await
            .map_err(Error::Connect)?;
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
    // The request's head names its path alone: the scheme and the authority are a proxy's.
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
        // tokio refuses an interval of zero.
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

/// Returns the name `host` is verified as: an IP address, or a DNS name.
///
/// # Errors
///
/// [`Error::HttpRequestUriInvalid`] where it is neither.
fn server_name(host: &str) -> Result<ServerName<'static>, Error> {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(address) = host.parse::<std::net::IpAddr>() {
        return Ok(ServerName::from(address));
    }
    ServerName::try_from(host.to_owned()).map_err(|_| Error::HttpRequestUriInvalid)
}

/// A response's body, which fails where no frame arrives within its timer's period.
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
