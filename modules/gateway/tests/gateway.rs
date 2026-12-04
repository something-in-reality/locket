//! The edge and a forwarder in a locket in process: HTTPS for an ingress name to a unit on
//! `locket/http/1`, and TCP by name or by port through the forwarder to a loopback port behind a
//! PROXY header. Each certificate is from a test CA ACME's state loads from its cache, which
//! stands in for an ACME directory.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use client::control::Grant;
use client::identity::EndpointId;
use client::net::Alpn;
use client::test_utils::Locket;
use client::{AcceptError, Client, Connection, ProtocolHandler};
use gateway::{Backend, Certificates, Config, Gateway, HTTP, TCP, Tcp};
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt as _, Empty, Full};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use proxy_header::io::ProxiedStream;
use proxy_header::{ParseConfig, ProxyHeader};
use rustls::RootCertStore;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;

/// The HTTP ingress name, answered by the unit `site`.
const SITE: &str = "example.org";

/// The name of the TCP ingress the forwarder delivers.
const MAIL: &str = "mail.example.org";

/// The name of a TCP ingress on 443 of the edge's own host.
const JMAP: &str = "jmap.example.org";

/// The longest a test waits for the locket to reach a state.
const WAIT: Duration = Duration::from_secs(30);

/// Answers each request of each stream with its target and its `Forwarded` header.
#[derive(Debug, Clone)]
struct Site;

impl ProtocolHandler for Site {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        while let Ok((send, receive)) = connection.accept_bi().await {
            let service = hyper::service::service_fn(|request: Request<Incoming>| {
                let forwarded = request.headers().get(http::header::FORWARDED);
                let forwarded = forwarded.and_then(|value| value.to_str().ok());
                let body = format!("{} {}", request.uri(), forwarded.unwrap_or_default());
                std::future::ready(Ok::<_, Infallible>(Response::new(Full::new(Bytes::from(
                    body,
                )))))
            });
            let stream = TokioIo::new(tokio::io::join(receive, send));
            tokio::spawn(
                hyper::server::conn::http1::Builder::new().serve_connection(stream, service),
            );
        }
        Ok(())
    }
}

/// A grant serving `alpn`.
fn serves(alpn: Alpn) -> Grant {
    Grant {
        serves: vec![alpn],
        ..Grant::default()
    }
}

/// The unit `unit` of the locket's one host.
fn backend(unit: &str) -> Backend {
    Backend {
        host: Locket::HOST.parse().expect("a host's name"),
        unit: unit.parse().expect("a unit's name"),
    }
}

/// Binds a TCP socket on loopback.
async fn bind() -> TcpListener {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("a socket")
}

/// Returns the TLS client configuration trusting `roots`.
#[allow(
    clippy::disallowed_methods,
    reason = "a client on rustls's default provider, as a browser's"
)]
fn tls(roots: RootCertStore) -> rustls::ClientConfig {
    rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth()
}

/// Sends `GET path` with `Host: host` to `at` over TLS for `name`, and returns the status, the
/// body and the client's address; `None` if the handshake fails.
async fn get(
    tls: &TlsConnector,
    at: SocketAddr,
    name: &str,
    host: &str,
    path: &str,
) -> Option<(StatusCode, String, SocketAddr)> {
    let tcp = TcpStream::connect(at).await.expect("a connection");
    let from = tcp.local_addr().expect("an address");
    let server = ServerName::try_from(name.to_owned()).expect("a name");
    let tls = tls.connect(server, tcp).await.ok()?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .expect("an HTTP connection");
    tokio::spawn(connection);
    let request = Request::get(path)
        .header(http::header::HOST, host)
        .body(Empty::<Bytes>::new())
        .expect("a request");
    let response = sender.send_request(request).await.expect("a response");
    let status = response.status();
    let body = response.into_body().collect().await.expect("a body");
    let body = String::from_utf8_lossy(&body.to_bytes()).into_owned();
    Some((status, body, from))
}

/// Sends `first` to the edge at `at` and returns the PROXY header `service` reads before it,
/// with the client's address, once `service` has answered and the client read the answer.
async fn through(
    at: SocketAddr,
    service: &TcpListener,
    first: &[u8],
) -> (ProxyHeader<'static>, SocketAddr) {
    let mut client = TcpStream::connect(at).await.expect("a connection");
    let from = client.local_addr().expect("an address");
    client.write_all(first).await.expect("the first bytes");
    let accepted = tokio::time::timeout(WAIT, service.accept()).await;
    let (tcp, _) = accepted
        .expect("a connection in time")
        .expect("the delivered connection");
    let mut proxied = ProxiedStream::create_from_tokio(tcp, ParseConfig::default())
        .await
        .expect("a PROXY header");
    let mut read = vec![0; first.len()];
    proxied
        .read_exact(&mut read)
        .await
        .expect("the first bytes");
    assert_eq!(read, first);
    proxied.write_all(b"ok").await.expect("an answer");
    let mut answer = [0; 2];
    client.read_exact(&mut answer).await.expect("the answer");
    assert_eq!(&answer, b"ok");
    (proxied.proxy_header().clone().into_owned(), from)
}

/// The TCP ingress `name` on `port` to `service`, delivered by the unit `forwarder`.
fn tcp(name: &str, port: u16, service: &TcpListener, implicit_tls: bool, forwarder: &str) -> Tcp {
    Tcp {
        name: name.parse().expect("a DNS name"),
        port,
        local: service.local_addr().expect("an address").port(),
        implicit_tls,
        forwarder: backend(forwarder),
    }
}

// An HTTPS request for an ingress name reaches its unit on `locket/http/1` naming the client in
// `Forwarded`; one naming another host is answered 421, a name with no ingress gets no TLS, and
// port 80 redirects. A connection by ClientHello's name or by port alone reaches its loopback
// port behind a PROXY header naming the client, the edge's port and the name, through the
// forwarder or on the edge's own host. The forwarder closes a connection from any other unit.
#[tokio::test(flavor = "multi_thread")]
async fn the_edge_reaches_units_and_loopback_ports() {
    let locket = Locket::new().await;
    let (edge, edge_credential) = locket.unit("edge", Grant::default());
    let (forwarder, forwarder_credential) = locket.unit("forwarder", serves(TCP));
    let (site, site_credential) = locket.unit("site", serves(HTTP));
    let forwarder_id = EndpointId::from(forwarder.id);
    locket.declare([edge, forwarder, site]).await;
    let connect = |credential| Client::builder(credential).loopback(locket.network());
    let site = connect(site_credential).accept(HTTP, Site).connect().await;
    let site = site.expect("the site's client");

    let (smtp, imaps, jmap) = (bind().await, bind().await, bind().await);
    let config = Config {
        edge: backend("edge"),
        http: BTreeMap::from([(SITE.parse().expect("a DNS name"), backend("site"))]),
        tcp: vec![
            tcp(MAIL, 25, &smtp, false, "forwarder"),
            tcp(MAIL, 993, &imaps, true, "forwarder"),
            tcp(JMAP, 443, &jmap, true, "edge"),
        ],
    };
    let forwarding = Gateway::connect(connect(forwarder_credential), config.clone()).await;
    let forwarding = forwarding.expect("the forwarder");
    assert!(forwarding.ports().is_empty());
    let (none, _) = Certificates::test(forwarding.names());
    tokio::spawn(forwarding.serve(BTreeMap::new(), none));

    let edge = Gateway::connect(connect(edge_credential), config).await;
    let edge = edge.expect("the edge");
    let (certificates, roots) = Certificates::test(edge.names());
    let (mut listeners, mut at) = (BTreeMap::new(), BTreeMap::new());
    for port in edge.ports() {
        let socket = bind().await;
        at.insert(port, socket.local_addr().expect("an address"));
        listeners.insert(port, socket);
    }
    assert_eq!(at.keys().copied().collect::<Vec<_>>(), [25, 80, 443, 993]);
    tokio::spawn(edge.serve(listeners, certificates));

    let config = Arc::new(tls(roots));
    let connector = TlsConnector::from(Arc::clone(&config));
    // The certificate is the test cache's once its state has loaded it; until then the
    // handshake fails.
    let (status, body, from) = loop {
        if let Some(answered) = get(&connector, at[&443], SITE, SITE, "/page").await {
            break answered;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        format!("/page for=\"{from}\";host={SITE};proto=https")
    );
    let answered = get(&connector, at[&443], SITE, JMAP, "/").await;
    let (status, _, _) = answered.expect("a handshake");
    assert_eq!(status, StatusCode::MISDIRECTED_REQUEST);
    let unknown = "other.example.org";
    assert!(
        get(&connector, at[&443], unknown, unknown, "/")
            .await
            .is_none()
    );

    let tcp = TcpStream::connect(at[&80]).await.expect("a connection");
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tcp))
        .await
        .expect("an HTTP connection");
    tokio::spawn(connection);
    let request = Request::get("/a?b").header(http::header::HOST, SITE);
    let request = request.body(Empty::<Bytes>::new()).expect("a request");
    let response = sender.send_request(request).await.expect("a response");
    assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
    let location = &response.headers()[http::header::LOCATION];
    assert_eq!(location, "https://example.org/a?b");

    let hello = |name: &str| {
        let server = ServerName::try_from(name.to_owned()).expect("a name");
        let client = rustls::ClientConnection::new(Arc::clone(&config), server);
        let mut hello = Vec::new();
        client
            .expect("a client")
            .write_tls(&mut hello)
            .expect("a ClientHello");
        hello
    };
    for (port, service, first, name) in [
        (25, &smtp, b"EHLO client\r\n".to_vec(), MAIL),
        (993, &imaps, hello(MAIL), MAIL),
        (443, &jmap, hello(JMAP), JMAP),
    ] {
        let (header, from) = through(at[&port], service, &first).await;
        let address = header.proxied_address().expect("an address");
        assert_eq!(address.source, from);
        assert_eq!(address.destination.port(), port);
        assert_eq!(header.authority(), Some(name));
    }

    let connection = site.endpoint().connect(forwarder_id, &TCP).await;
    let connection = connection.expect("a connection the forwarder's grant admits");
    let closed = tokio::time::timeout(WAIT, connection.closed()).await;
    closed.expect("the forwarder closes it");
    let delivered = tokio::time::timeout(Duration::from_millis(100), smtp.accept()).await;
    assert!(delivered.is_err());
}
