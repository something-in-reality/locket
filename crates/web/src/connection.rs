//! Connections, which carry HTTP/1.1, or a WebSocket after it.

use std::{convert::Infallible, error::Error, sync::OnceLock, time::Duration};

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
use tokio::io::{AsyncRead, AsyncWrite, copy_bidirectional};

/// A response, or the status of one without a body.
pub(crate) type Answer = Result<Response<Contents>, StatusCode>;

/// Why a connection has ended before its sides have ended it.
pub(crate) type Ended = Box<dyn Error + Send + Sync>;

/// What this host has in memory, or a body that is passed on while it arrives.
pub(crate) type Contents = Either<Full<Bytes>, Incoming>;

/// The time for the TLS handshake, and the time for the head of a request, which is also the time
/// until the next request on a connection begins. It is the default of hyper.
pub(crate) const HEAD: Duration = Duration::from_secs(30);

/// The size of the buffer of a connection, which the head of a request has to fit in. The buffers
/// of all visitors have 64 MiB.
const BUFFER: usize = 64 * 1024;

/// Serves HTTP/1.1 on a stream until a side ends it.
///
/// After a response with the status 101, the two sides of the upgrade receive the bytes of each other.
pub(crate) async fn serve<F: Future<Output = Answer>>(
    stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    answer: impl Fn(Request<Incoming>) -> F,
) -> Result<(), Ended> {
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
        io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex},
        time::{Instant, sleep, timeout},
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
                let _ = serve(from, answer).await;
            });
        }
        (visitor, service)
    }

    const REQUEST: &[u8] =
        b"GET / HTTP/1.1\r\nhost: a\r\nupgrade: websocket\r\nconnection: upgrade\r\n\r\n";
    const ACCEPTED: &[u8] =
        b"HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: upgrade\r\n\r\n";

    // r[proxy.upgrade]
    #[tokio::test(start_paused = true)]
    async fn a_websocket_remains_open_while_nothing_is_sent() {
        let (mut visitor, mut service) = connect();
        let mut received = vec![0; 1024];
        visitor.write_all(REQUEST).await.unwrap();
        let _ = service.read(&mut received).await.unwrap();
        service.write_all(ACCEPTED).await.unwrap();
        let length = visitor.read(&mut received).await.unwrap();
        assert!(received[..length].starts_with(b"HTTP/1.1 101 "));
        sleep(Duration::from_hours(24)).await;
        service.write_u8(1).await.unwrap();
        assert_eq!(visitor.read_u8().await.unwrap(), 1);
        visitor.write_u8(2).await.unwrap();
        assert_eq!(service.read_u8().await.unwrap(), 2);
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
