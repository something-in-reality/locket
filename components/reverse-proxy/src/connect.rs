//! Forwarding a connection for a module's name between two hosts. The edge sends one request,
//! `CONNECT <name>:<port>` (RFC 9110 §9.3.6), through its imported `wasi:http/handler`. The
//! request body carries the connection's incoming bytes and the response body carries its
//! outgoing bytes. The `reverse-proxy` of the host that serves the name responds through its
//! exported handler, and forwards the connection behind a PROXY header to the port on its host
//! that the name's public port maps to.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};

use bytes::Bytes;
use futures::Stream;
use http::header::FORWARDED;
use http::{Method, Response, StatusCode};
use http_body_util::{BodyExt as _, Empty, StreamBody};
use hyper::body::Frame;
use locket::schema::Name;
use locket::schema::declaration::Declaration;
use locket::tcp::Tcp;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use wasip3::http::types::{ErrorCode, Request as WasiRequest, Response as WasiResponse};
use wasip3::http_compat::{
    http_from_wasi_request, http_from_wasi_response, http_into_wasi_request,
    http_into_wasi_response,
};

use crate::Error;
use crate::bindings::wasi::http::handler;
use crate::proxy;

/// The buffer size of each read from a forwarded connection.
const READ: usize = 64 * 1024;

/// Forwards `tcp`, a connection from `peer` that reached the edge at `reached`, for the module's
/// name `name` on the public port `port` of another host. Sends the `CONNECT` and copies bytes in
/// both directions until both directions end.
///
/// # Errors
///
/// Returns [`Error::Connection`] if the request receives no response or a status other than
/// `200`, and [`Error::Client`] if either end fails after the response, because data sent by a
/// client can close the module's end as well as its own.
pub(crate) async fn carry(
    tcp: Tcp,
    name: &str,
    port: u16,
    peer: SocketAddr,
    reached: SocketAddr,
) -> Result<(), Error> {
    let (read, mut write) = tokio::io::split(tcp);
    let request = http::Request::builder()
        .method(Method::CONNECT)
        .uri(format!("https://{name}:{port}/"))
        .header(FORWARDED, proxy::forwarded(peer, reached))
        .body(StreamBody::new(frames(read)))
        .map_err(Error::connection)?;
    let request = http_into_wasi_request(request).map_err(carried)?;
    let response = handler::handle(request).await.map_err(carried)?;
    let response = http_from_wasi_response(response).map_err(carried)?;
    if response.status() != StatusCode::OK {
        let status = response.status();
        return Err(Error::connection(format!(
            "carrying refused with status {status}"
        )));
    }
    let mut body = response.into_body();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|code| Error::client(format!("carrying ended: {code:?}")))?;
        if let Ok(data) = frame.into_data() {
            write.write_all(&data).await.map_err(Error::client)?;
            write.flush().await.map_err(Error::client)?;
        }
    }
    write.shutdown().await.map_err(Error::client)
}

/// Responds to `request`, a `CONNECT` sent by the edge for a hostname of this host, `host`,
/// according to the `hostnames` configured in `declaration`. Connects to the loopback port that
/// the hostname's public port maps to, sends a PROXY header with the peer and reached addresses
/// from the request's `Forwarded` field, then copies the request body to the port and the bytes
/// it returns into the response body.
///
/// Responds with `405` for any other method, `400` for a request without a hostname, port or
/// addresses, `404` for a hostname and port this host does not serve, and `502` if the port
/// rejects the connection.
pub(crate) async fn answer(
    request: WasiRequest,
    host: &Name,
    declaration: Option<&Declaration>,
) -> Result<WasiResponse, ErrorCode> {
    let request = http_from_wasi_request(request)?;
    if request.method() != Method::CONNECT {
        return status(StatusCode::METHOD_NOT_ALLOWED);
    }
    let authority = request.uri().authority().cloned();
    let forwarded = request.headers().get(FORWARDED);
    let addresses = forwarded
        .and_then(|value| value.to_str().ok())
        .and_then(proxy::addresses);
    let (Some(authority), Some((peer, reached))) = (authority, addresses) else {
        return status(StatusCode::BAD_REQUEST);
    };
    let (name, Some(public)) = (authority.host().to_ascii_lowercase(), authority.port_u16()) else {
        return status(StatusCode::BAD_REQUEST);
    };
    let reaches = declaration
        .and_then(|declaration| declaration.hosts.get(host))
        .and_then(|stated| stated.hostnames.get(name.as_str()))
        .and_then(|ports| ports.get(&public))
        .copied();
    let Some(port) = reaches else {
        return status(StatusCode::NOT_FOUND);
    };
    let Ok(header) = proxy::header(peer, reached, &name) else {
        return status(StatusCode::BAD_REQUEST);
    };
    let service = async {
        let mut tcp = Tcp::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
            .await
            .map_err(|error| io::Error::other(error.to_string()))?;
        tcp.write_all(&header).await?;
        tcp.flush().await?;
        Ok::<_, io::Error>(tcp)
    };
    let Ok(tcp) = service.await else {
        return status(StatusCode::BAD_GATEWAY);
    };
    let (read, write) = tokio::io::split(tcp);
    let mut body = request.into_body();
    wit_bindgen::spawn_local(async move {
        let mut write = write;
        while let Some(Ok(frame)) = body.frame().await {
            let Ok(data) = frame.into_data() else {
                continue;
            };
            if write.write_all(&data).await.is_err() || write.flush().await.is_err() {
                return;
            }
        }
        drop(write.shutdown().await);
    });
    http_into_wasi_response(Response::new(StreamBody::new(frames(read))))
}

/// Returns a response of `status` with no body.
fn status(status: StatusCode) -> Result<WasiResponse, ErrorCode> {
    let mut response = Response::new(Empty::<Bytes>::new());
    *response.status_mut() = status;
    http_into_wasi_response(response)
}

/// Returns the bytes read from `read`, as body frames, until it ends.
fn frames<R>(read: R) -> impl Stream<Item = Result<Frame<Bytes>, io::Error>> + 'static
where
    R: AsyncRead + Unpin + 'static,
{
    futures::stream::unfold(Some(read), |read| async move {
        let mut read = read?;
        let mut buffer = vec![0; READ];
        match read.read(&mut buffer).await {
            Ok(0) => None,
            Ok(length) => {
                buffer.truncate(length);
                Some((Ok(Frame::data(Bytes::from(buffer))), Some(read)))
            }
            Err(error) => Some((Err(error), None)),
        }
    })
}

/// Returns an [`Error::Connection`] for `code`, a failure of the request that forwards a
/// connection.
fn carried(code: impl std::fmt::Debug) -> Error {
    Error::connection(format!("carrying failed: {code:?}"))
}
