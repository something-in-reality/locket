//! A gateway as a component. It listens through `wasi:sockets`, reads each connection's
//! ClientHello, and either splices the connection to the loopback port its name is passed
//! through to, or terminates TLS (rustls on ring) and serves HTTP/1.1 or HTTP/2 (hyper) by the
//! ALPN negotiated, forwarding each request through the imported `wasi:http/handler`. A
//! ClientHello offering `acme-tls/1` is answered with the TLS-ALPN-01 certificate of an order in
//! flight.

mod acme;
mod tcp;
mod tls;

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};

use bytes::Bytes;
use http_body::Frame;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt as _, StreamBody};
use hyper::body::Incoming;
use hyper::server::conn::{http1, http2};
use hyper::service::service_fn;
use rustls::ServerConfig;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio_rustls::TlsAcceptor;
use wasip3::http_compat::{http_from_wasi_response, http_into_wasi_request};
use wasip3::sockets::types::{IpAddressFamily, IpSocketAddress, Ipv4SocketAddress, TcpSocket};

use tcp::{Io, Replayed, Tcp};
use tls::Certificates;

wit_bindgen::generate!({
    path: "wit",
    world: "edge:gateway/guest",
    with: {
        "wasi:http/types@0.3.2": wasip3::http::types,
        "wasi:clocks/types@0.3.2": wasip3::clocks::types,
        "wasi:http/handler@0.3.2": generate,
    },
});

/// The certificates every connection's TLS resolves from.
static CERTIFICATES: LazyLock<Arc<Certificates>> = LazyLock::new(Arc::default);

/// The headers of one connection, which a forwarded request does not carry.
const HOP_BY_HOP: [&str; 7] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "transfer-encoding",
    "upgrade",
    "te",
    "http2-settings",
];

/// The body of a response the gateway sends.
type Body = UnsyncBoxBody<Bytes, String>;

struct Gateway;

export!(Gateway);

impl Guest for Gateway {
    async fn serve(
        port: u16,
        certificate: String,
        key: String,
        passthrough: Vec<(String, u16)>,
    ) -> Result<(), String> {
        *CERTIFICATES.default.lock().unwrap() = Some(tls::certified(&certificate, &key)?);
        let config = tls::config(Arc::clone(&CERTIFICATES))?;
        let passthrough = Rc::new(passthrough.into_iter().collect::<BTreeMap<_, _>>());
        let code = |code: wasip3::sockets::types::ErrorCode| format!("{code:?}");
        let socket = TcpSocket::create(IpAddressFamily::Ipv4).map_err(code)?;
        let address = Ipv4SocketAddress {
            port,
            address: (127, 0, 0, 1),
        };
        socket.bind(IpSocketAddress::Ipv4(address)).map_err(code)?;
        let mut accepted = socket.listen().map_err(code)?;
        while let Some(socket) = accepted.next().await {
            let (config, passthrough) = (Arc::clone(&config), Rc::clone(&passthrough));
            wit_bindgen::spawn_local(async move {
                if let Err(error) = connection(socket, config, &passthrough).await {
                    eprintln!("connection: {error}");
                }
            });
        }
        Err("the listener ended".into())
    }

    async fn order(directory: String, domain: String) -> Result<String, String> {
        acme::order(directory, domain, &CERTIFICATES).await
    }
}

/// Serves one accepted connection.
async fn connection(
    socket: TcpSocket,
    config: Arc<ServerConfig>,
    passthrough: &BTreeMap<String, u16>,
) -> Result<(), String> {
    let error = |error: std::io::Error| error.to_string();
    let mut tcp = Tcp::new(socket);

    // The ClientHello, read without terminating: its bytes are kept to be replayed.
    let mut acceptor = rustls::server::Acceptor::default();
    let mut read = Vec::new();
    let hello = loop {
        let mut chunk = [0; 4096];
        let length = tcp.read(&mut chunk).await.map_err(error)?;
        if length == 0 {
            return Ok(());
        }
        read.extend_from_slice(&chunk[..length]);
        let mut rest = &chunk[..length];
        while !rest.is_empty() {
            if acceptor.read_tls(&mut rest).map_err(error)? == 0 {
                return Err("the ClientHello is too large".into());
            }
        }
        match acceptor.accept() {
            Ok(Some(accepted)) => break accepted,
            Ok(None) => {}
            Err((refused, _)) => return Err(refused.to_string()),
        }
    };
    let name = hello.client_hello().server_name().map(str::to_owned);
    if let Some(&port) = name.and_then(|name| passthrough.get(&name)) {
        return splice(tcp, read, port).await;
    }

    let replayed = Replayed {
        read,
        position: 0,
        inner: tcp,
    };
    let mut tls = TlsAcceptor::from(config)
        .accept(replayed)
        .await
        .map_err(error)?;
    let alpn = tls.get_ref().1.alpn_protocol().map(<[u8]>::to_vec);
    match alpn.as_deref() {
        // The handshake is the challenge's answer.
        Some(tls::ACME_TLS) => tls.shutdown().await.map_err(error),
        Some(b"h2") => http2::Builder::new(Spawn)
            .serve_connection(Io(tls), service_fn(forward))
            .await
            .map_err(|error| error.to_string()),
        _ => http1::Builder::new()
            .serve_connection(Io(tls), service_fn(forward))
            .await
            .map_err(|error| error.to_string()),
    }
}

/// Splices `client`, whose first bytes were `read`, to `127.0.0.1:port`, both ways.
async fn splice(mut client: Tcp, read: Vec<u8>, port: u16) -> Result<(), String> {
    let code = |code: wasip3::sockets::types::ErrorCode| format!("{code:?}");
    let socket = TcpSocket::create(IpAddressFamily::Ipv4).map_err(code)?;
    let address = Ipv4SocketAddress {
        port,
        address: (127, 0, 0, 1),
    };
    socket
        .connect(IpSocketAddress::Ipv4(address))
        .await
        .map_err(code)?;
    let mut upstream = Tcp::new(socket);
    upstream
        .write_all(&read)
        .await
        .map_err(|error| error.to_string())?;
    upstream.flush().await.map_err(|error| error.to_string())?;
    tokio::io::copy_bidirectional(&mut client, &mut upstream)
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}

/// Forwards `request` through the imported `wasi:http/handler`, its body streamed both ways;
/// `/gateway/big?<n>` is answered by the gateway itself with `n` bytes.
async fn forward(request: http::Request<Incoming>) -> Result<http::Response<Body>, String> {
    if request.uri().path() == "/gateway/big" {
        let size = request
            .uri()
            .query()
            .and_then(|query| query.parse().ok())
            .unwrap_or(0);
        return Ok(http::Response::new(generated(size)));
    }
    let (mut parts, body) = request.into_parts();
    for name in HOP_BY_HOP {
        parts.headers.remove(name);
    }
    let debug = |code: wasip3::http::types::ErrorCode| format!("{code:?}");
    let request = http_into_wasi_request(http::Request::from_parts(parts, body)).map_err(debug)?;
    let response = wasi::http::handler::handle(request).await.map_err(debug)?;
    let response = http_from_wasi_response(response).map_err(debug)?;
    Ok(response.map(|body| body.map_err(debug).boxed_unsync()))
}

/// A body of `size` zero bytes, in frames of 64 KiB.
fn generated(size: u64) -> Body {
    static ZEROS: [u8; 64 * 1024] = [0; 64 * 1024];
    let frames = (0..size).step_by(ZEROS.len()).map(move |sent| {
        let length = (size - sent).min(ZEROS.len() as u64) as usize;
        Ok(Frame::data(Bytes::from_static(&ZEROS[..length])))
    });
    StreamBody::new(futures::stream::iter(frames)).boxed_unsync()
}

/// hyper's executor for HTTP/2's streams: tasks of the guest's export.
#[derive(Clone, Copy)]
struct Spawn;

impl<F> hyper::rt::Executor<F> for Spawn
where
    F: Future + 'static,
    F::Output: 'static,
{
    fn execute(&self, future: F) {
        wit_bindgen::spawn_local(future);
    }
}
