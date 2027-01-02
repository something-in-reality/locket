//! Connections, which carry HTTP/1.1, a WebSocket after it, or the TLS of a service.

use std::{convert::Infallible, error::Error, io, sync::OnceLock, time::Duration};

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Request, Response, StatusCode, header};
use http_body_util::{Either, Full};
use hyper::{
    body::Incoming,
    client,
    server::conn::http1,
    service::service_fn,
    upgrade::{self, OnUpgrade},
};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, copy_bidirectional},
    sync::watch,
    time::{Instant, sleep_until},
};
use tokio_util::io::{InspectReader, InspectWriter};

/// A response, or the status of one without a body.
pub(crate) type Answer = Result<Response<Contents>, StatusCode>;

/// What this host has in memory, or a body that is passed on while it arrives.
pub(crate) type Contents = Either<Full<Bytes>, Incoming>;

/// The time for the TLS handshake, and the time for the head of a request, which is also the time
/// until the next request on a connection begins. It is the default of hyper.
pub(crate) const HEAD: Duration = Duration::from_secs(30);

/// The time after which a connection on which nothing is sent ends. Programs that use WebSockets
/// usually send a ping every 20 to 60 s.
pub(crate) const IDLE: Duration = Duration::from_mins(5);

/// The size of the buffer of a connection, which the head of a request has to fit in. The buffers
/// of all visitors have 64 MiB.
const BUFFER: usize = 64 * 1024;

/// Serves HTTP/1.1 on a stream until a side ends it, or neither has sent anything for [`IDLE`].
///
/// After a response with the status 101, the two sides of the upgrade receive the bytes of each other.
pub(crate) async fn serve<F: Future<Output = Answer>>(
    stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    answer: impl Fn(Request<Incoming>) -> F,
) {
    let (stream, idle) = observed(stream);
    tokio::select! {
        result = exchange(stream, answer) => if let Err(error) = result {
            tracing::debug!("a connection ended: {error}");
        },
        () = idle => {}
    }
}

/// Connects a visitor, from whom this host has read the bytes `received`, to a service, until both
/// sides end or neither has sent anything for [`IDLE`].
pub(crate) async fn tunnel(
    visitor: impl AsyncRead + AsyncWrite + Unpin,
    received: &[u8],
    mut service: impl AsyncRead + AsyncWrite + Unpin,
) -> io::Result<()> {
    let (mut visitor, idle) = observed(visitor);
    let copy = async {
        service.write_all(received).await?;
        copy_bidirectional(&mut visitor, &mut service).await.map(drop)
    };
    tokio::select! {
        result = copy => result,
        () = idle => Ok(()),
    }
}

/// Returns the stream, and a future that waits until nothing has been read from it or written to it
/// for [`IDLE`].
fn observed<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
) -> (impl AsyncRead + AsyncWrite + Unpin + use<S>, impl Future<Output = ()> + use<S>) {
    let (read, last) = watch::channel(Instant::now());
    let written = read.clone();
    let note = |to: watch::Sender<_>| {
        move |_: &[u8]| {
            to.send_replace(Instant::now());
        }
    };
    let stream = InspectReader::new(InspectWriter::new(stream, note(written)), note(read));
    let idle = async move {
        loop {
            let end = *last.borrow() + IDLE;
            if end <= Instant::now() {
                return;
            }
            sleep_until(end).await;
        }
    };
    (stream, idle)
}

async fn exchange<F: Future<Output = Answer>>(
    stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    answer: impl Fn(Request<Incoming>) -> F,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let upgraded = OnceLock::<(OnUpgrade, OnUpgrade)>::new();
    let service = service_fn(|mut request| {
        let (visitor, answer) = (upgrade::on(&mut request), answer(request));
        let upgraded = &upgraded;
        async move {
            let mut response = answer.await.unwrap_or_else(|status| {
                let mut response = Response::new(full(""));
                *response.status_mut() = status;
                response
            });
            if response.status() == StatusCode::SWITCHING_PROTOCOLS {
                let _ = upgraded.set((visitor, upgrade::on(&mut response)));
            }
            Ok::<_, Infallible>(response)
        }
    });
    let mut server = http1::Builder::new();
    server.timer(TokioTimer::new()).header_read_timeout(HEAD).max_buf_size(BUFFER);
    server.serve_connection(TokioIo::new(stream), service).with_upgrades().await?;
    if let Some((visitor, service)) = upgraded.into_inner() {
        let (visitor, service) = tokio::try_join!(visitor, service)?;
        copy_bidirectional(&mut TokioIo::new(visitor), &mut TokioIo::new(service)).await?;
    }
    Ok(())
}

/// Passes a request on by a new stream, and returns the response, whose body can still arrive.
pub(crate) async fn pass(
    stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    mut request: Request<Incoming>,
) -> hyper::Result<Response<Contents>> {
    let (mut sender, connection) = client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(connection.with_upgrades());
    remove_connection(request.headers_mut());
    let mut response = sender.send_request(request).await?;
    remove_connection(response.headers_mut());
    Ok(response.map(Either::Right))
}

/// Removes the headers that concern one connection only, except for the upgrade to a WebSocket.
///
/// A server would ignore the headers that `Connection` names, and by another upgrade, a visitor
/// could send it requests that the proxy does not see.
fn remove_connection(headers: &mut HeaderMap) {
    let protocol = headers.get(header::UPGRADE);
    if protocol.is_some_and(|it| it.as_bytes().eq_ignore_ascii_case(b"websocket")) {
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
    } else {
        headers.remove(header::CONNECTION);
        headers.remove(header::UPGRADE);
    }
}

pub(crate) fn full(body: impl Into<Bytes>) -> Contents {
    Either::Left(Full::new(body.into()))
}

#[cfg(test)]
mod tests {
    use tokio::{
        io::{AsyncReadExt, DuplexStream, duplex},
        time::{sleep, timeout},
    };

    use super::*;

    /// Returns a connection of a visitor to a service by way of two hosts, and that of the service.
    fn connect() -> (DuplexStream, DuplexStream) {
        let (visitor, first) = duplex(1024);
        let (to_second, second) = duplex(1024);
        let (to_service, service) = duplex(1024);
        for (from, to) in [(first, to_second), (second, to_service)] {
            tokio::spawn(async move {
                let to = std::sync::Mutex::new(Some(to));
                let answer = |request| {
                    let to = to.lock().unwrap().take().unwrap();
                    async { pass(to, request).await.map_err(|_| StatusCode::BAD_GATEWAY) }
                };
                serve(from, answer).await;
            });
        }
        (visitor, service)
    }

    const REQUEST: &[u8] =
        b"GET / HTTP/1.1\r\nhost: a\r\nupgrade: websocket\r\nconnection: upgrade\r\n\r\n";
    const ACCEPTED: &[u8] =
        b"HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: upgrade\r\n\r\n";

    // r[proxy.upgrade] r[proxy.limit]
    #[tokio::test(start_paused = true)]
    async fn a_websocket_lives_while_a_side_sends() {
        let (mut visitor, mut service) = connect();
        let mut received = vec![0; 1024];
        visitor.write_all(REQUEST).await.unwrap();
        let _ = service.read(&mut received).await.unwrap();
        service.write_all(ACCEPTED).await.unwrap();
        let length = visitor.read(&mut received).await.unwrap();
        assert!(received[..length].starts_with(b"HTTP/1.1 101 "));
        // For half a day, only the service sends, and then only the visitor.
        let quiet = IDLE.mul_f32(0.99);
        for _ in 0..144 {
            sleep(quiet).await;
            service.write_u8(1).await.unwrap();
            assert_eq!(visitor.read_u8().await.unwrap(), 1);
        }
        for _ in 0..144 {
            sleep(quiet).await;
            visitor.write_u8(2).await.unwrap();
            assert_eq!(service.read_u8().await.unwrap(), 2);
        }
        let start = Instant::now();
        assert_eq!(visitor.read(&mut received).await.unwrap(), 0);
        assert_eq!(service.read(&mut received).await.unwrap(), 0);
        assert!((quiet..IDLE * 2).contains(&start.elapsed()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_service_learns_that_the_visitor_has_left_before_the_response() {
        let (mut visitor, mut service) = connect();
        visitor.write_all(b"GET / HTTP/1.1\r\nhost: a\r\n\r\n").await.unwrap();
        let _ = service.read(&mut [0; 1024]).await.unwrap();
        drop(visitor);
        let start = Instant::now();
        assert_eq!(service.read(&mut [0; 1024]).await.unwrap(), 0);
        assert!(start.elapsed() < HEAD);
    }

    // r[proxy.limit]
    #[tokio::test(start_paused = true)]
    async fn a_visitor_that_sends_its_head_slowly_is_disconnected() {
        let (mut visitor, _service) = connect();
        let start = Instant::now();
        let slowly = async {
            for byte in REQUEST {
                sleep(Duration::from_secs(1)).await;
                if visitor.write_u8(*byte).await.is_err() {
                    return;
                }
            }
        };
        timeout(HEAD * 2, slowly).await.unwrap();
        assert!((HEAD..HEAD + Duration::from_secs(5)).contains(&start.elapsed()));
    }
}
