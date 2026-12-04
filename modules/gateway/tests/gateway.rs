//! The edge and a forwarder in a locket in process: HTTPS for an ingress name to a unit on
//! `locket/http/1`, TCP by name or by port through the forwarder to a loopback port behind a
//! PROXY header, and the locket's relay, which admits its principals alone. Each certificate is from a test CA ACME's state loads from its cache, which
//! stands in for an ACME directory.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use client::control::Grant;
use client::control::admission::{self, Admission, Handshake};
use client::identity::{EndpointId, RelayUrl, SecretKey};
use client::net::{Alpn, Localhost, Loopback, Open};
use client::test_utils::Locket;
use client::{AcceptError, Client, Connection, ProtocolHandler};
use gateway::{Backend, Certificates, Config, Gateway, HTTP, Relay, TCP, Tcp};
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt as _, Empty, Full};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use iroh::dns::DnsResolver;
use iroh_relay::client::{ClientBuilder, ConnectError};
use iroh_relay::protos::handshake;
use iroh_relay::tls::CaTlsConfig;
use proxy_header::io::ProxiedStream;
use proxy_header::{ParseConfig, ProxyHeader};
use rustls::RootCertStore;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_rustls::TlsConnector;

/// The HTTP ingress name, answered by the unit `site`.
const SITE: &str = "example.org";

/// The name of the TCP ingress the forwarder delivers.
const MAIL: &str = "mail.example.org";

/// The name of a TCP ingress on 443 of the edge's own host.
const JMAP: &str = "jmap.example.org";

/// The name of the locket's relay.
const RELAY: &str = "relay.example.org";

/// The ALPN the relay test's host serves.
const BYTE: Alpn = Alpn::from_static("test/byte/1");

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

/// Writes one byte on a stream of each connection.
#[derive(Debug, Clone)]
struct Byte;

impl ProtocolHandler for Byte {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let mut send = connection.open_uni().await?;
        send.write_all(b"x").await.map_err(AcceptError::from_err)?;
        send.finish()?;
        connection.closed().await;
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
fn tls(roots: RootCertStore) -> rustls::ClientConfig {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs supports rustls's default protocol versions")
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

/// The TCP ingress `name` on `port` to `service`, behind a PROXY header, delivered by the unit
/// `forwarder` or else here.
fn tcp(name: &str, port: u16, service: &TcpListener, tls: bool, forwarder: Option<&str>) -> Tcp {
    Tcp {
        name: name.parse().expect("a DNS name"),
        port,
        local: service.local_addr().expect("an address").port(),
        implicit_tls: tls,
        forwarder: forwarder.map(backend),
    }
}

/// Returns the builder of the client of the unit `name` of `locket`, each time it is called.
fn unit(
    locket: &Arc<Locket>,
    name: &'static str,
) -> impl FnMut() -> client::Result<client::Builder> + Send + 'static {
    let locket = Arc::clone(locket);
    move || {
        let (_, credential) = locket.unit(name, Grant::default());
        Ok(Client::builder(credential).loopback(locket.network()))
    }
}

// An HTTPS request for an ingress name reaches its unit on `locket/http/1` naming the client in
// `Forwarded`; one naming another host is answered 421, a name with no ingress gets no TLS, and
// port 80 redirects. A connection by ClientHello's name or by port alone reaches its loopback
// port behind a PROXY header naming the client, the edge's port and the name, through the
// forwarder or on the edge's own host. The forwarder closes a connection from any other unit.
#[tokio::test(flavor = "multi_thread")]
async fn the_edge_reaches_units_and_loopback_ports() {
    let locket = Arc::new(Locket::new().await);
    let (edge, _) = locket.unit("edge", Grant::default());
    let (forwarder, _) = locket.unit("forwarder", serves(TCP));
    let (site, site_credential) = locket.unit("site", serves(HTTP));
    let forwarder_id = EndpointId::from(forwarder.id);
    locket.declare([edge, forwarder, site]).await;
    let site = Client::builder(site_credential).loopback(locket.network());
    let site = site.accept(HTTP, Site).connect().await;
    let site = site.expect("the site's client");

    let (smtp, imaps, jmap) = (bind().await, bind().await, bind().await);
    let forwarding = Gateway::new(Config {
        edge: Some(backend("edge")),
        http: BTreeMap::new(),
        tcp: vec![
            tcp(MAIL, 25, &smtp, false, None),
            tcp(MAIL, 993, &imaps, true, None),
        ],
        relay: None,
    });
    assert!(forwarding.ports().is_empty());
    let (none, _) = Certificates::test(forwarding.names());
    let serving = forwarding.serve(unit(&locket, "forwarder"), BTreeMap::new(), none);
    tokio::spawn(serving);

    let edge = Gateway::new(Config {
        edge: None,
        http: BTreeMap::from([(SITE.parse().expect("a DNS name"), backend("site"))]),
        tcp: vec![
            tcp(MAIL, 25, &smtp, false, Some("forwarder")),
            tcp(MAIL, 993, &imaps, true, Some("forwarder")),
            tcp(JMAP, 443, &jmap, true, None),
        ],
        relay: None,
    });
    let (certificates, roots) = Certificates::test(edge.names());
    let (mut listeners, mut at) = (BTreeMap::new(), BTreeMap::new());
    for port in edge.ports() {
        let socket = bind().await;
        at.insert(port, socket.local_addr().expect("an address"));
        listeners.insert(port, socket);
    }
    assert_eq!(at.keys().copied().collect::<Vec<_>>(), [25, 80, 443, 993]);
    tokio::spawn(edge.serve(unit(&locket, "edge"), listeners, certificates));

    let config = Arc::new(tls(roots));
    let connector = TlsConnector::from(Arc::clone(&config));
    // The certificate is the test cache's once its state has loaded it; until then the
    // handshake fails. Until the edge's client connects, a request is answered 503.
    let served = async {
        loop {
            let answered = get(&connector, at[&443], SITE, SITE, "/page").await;
            if let Some(answered) =
                answered.filter(|(status, ..)| *status != StatusCode::SERVICE_UNAVAILABLE)
            {
                break answered;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let served = tokio::time::timeout(WAIT, served).await;
    let (status, body, from) = served.expect("the edge serves the site once its state loads");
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

/// Connects to the relay at `url` as `key`, carrying `token`, and returns whether it admits it.
async fn admits(url: &RelayUrl, key: SecretKey, token: Option<String>) -> bool {
    let provider = iroh_relay::tls::default_provider();
    let tls = CaTlsConfig::insecure_skip_verify().client_config(provider);
    let client = ClientBuilder::new(url.clone(), key, DnsResolver::custom(Localhost));
    let client = client.tls_client_config(tls.expect("a TLS configuration"));
    let client = match token {
        Some(token) => client.auth_token(token),
        None => client,
    };
    match tokio::time::timeout(WAIT, client.connect()).await {
        Ok(Ok(_)) => true,
        Ok(Err(ConnectError::Handshake {
            source: handshake::Error::ServerDeniedAuth { .. },
            ..
        })) => false,
        Ok(Err(error)) => panic!("the relay answers: {error:?}"),
        Err(_) => panic!("the relay answers in time"),
    }
}

/// Binds the endpoint of `builder` on its relay alone and returns it once the relay holds it.
async fn online(builder: client::net::Builder) -> client::net::Endpoint {
    let network = Loopback::relayed([]);
    let endpoint = builder.loopback(&network).admit(Open).bind().await;
    let endpoint = endpoint.expect("an endpoint");
    tokio::time::timeout(WAIT, endpoint.get_ref().online())
        .await
        .expect("the relay admits the endpoint");
    endpoint
}

/// Reads the byte `host` writes on a connection from `from` on [`BYTE`] through the relay.
async fn exchange(from: &client::net::Endpoint, host: EndpointId) {
    let connection = tokio::time::timeout(WAIT, from.connect(host, &BYTE)).await;
    let connection = connection.expect("a dial in time").expect("a connection");
    let mut receive = connection.accept_uni().await.expect("a stream");
    let read = receive.read_to_end(1).await.expect("the byte");
    assert_eq!(read, b"x");
}

// The relay, reached through the edge by its name, admits the store host and an operator whose
// token is the locket key's signature over its id before any `Declaration` is read, the operator
// presenting its signature to the host as `locket` does; a declared
// unit once the edge's client has read it; and none of an unknown id, an operator's token carried
// by another id, or a declared unit before. Its admitted endpoints reach each other through it,
// and the edge answers iroh's captive portal probe for its name on 80.
#[tokio::test(flavor = "multi_thread")]
async fn the_relay_admits_the_lockets_principals_alone() {
    let locket = Arc::new(Locket::new().await);
    let (edge, _) = locket.unit("edge", Grant::default());
    let (site, site_credential) = locket.unit("site", Grant::default());
    let gateway = Gateway::new(Config {
        edge: None,
        http: BTreeMap::new(),
        tcp: Vec::new(),
        relay: Some(Relay {
            name: RELAY.parse().expect("a DNS name"),
            quic: 0,
        }),
    });
    let (certificates, _) = Certificates::test(gateway.names());
    let (mut listeners, mut at) = (BTreeMap::new(), BTreeMap::new());
    for port in gateway.ports() {
        let socket = bind().await;
        at.insert(port, socket.local_addr().expect("an address"));
        listeners.insert(port, socket);
    }
    assert_eq!(at.keys().copied().collect::<Vec<_>>(), [80, 443]);
    tokio::spawn(gateway.serve(unit(&locket, "edge"), listeners, certificates));
    let url: RelayUrl = format!("https://{RELAY}:{}/", at[&443].port())
        .parse()
        .expect("a relay URL");

    let host = locket.key().child(&Locket::HOST.parse().expect("a name"));
    let host = online(client::net::Builder::new(
        host.endpoint_key(),
        Some(url.clone()),
    ))
    .await;
    let (presented, _) = watch::channel(Admission::new(locket.key().id()));
    let router = host.router().accept(&BYTE, Byte);
    let _router = router
        .accept(admission::ALPN, Handshake::new(presented))
        .spawn();
    let operator = online(admission::operator(locket.key(), Some(url.clone()))).await;
    exchange(&operator, host.id()).await;

    let stranger = SecretKey::generate();
    assert!(!admits(&url, stranger.clone(), None).await);
    let signature = locket.key().sign(&stranger.public());
    let token = hex::encode(signature.to_bytes());
    assert!(admits(&url, stranger, Some(token.clone())).await);
    assert!(!admits(&url, SecretKey::generate(), Some(token)).await);
    let site_key = site_credential.seed().endpoint_key();
    assert!(!admits(&url, site_key.clone(), None).await);

    locket.declare([edge, site]).await;
    let admitted = async {
        while !admits(&url, site_key.clone(), None).await {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let admitted = tokio::time::timeout(WAIT, admitted).await;
    admitted.expect("the relay admits the unit once the edge reads its declaration");
    let site = online(client::net::Builder::new(site_key, Some(url))).await;
    exchange(&site, host.id()).await;

    let tcp = TcpStream::connect(at[&80]).await.expect("a connection");
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tcp))
        .await
        .expect("an HTTP connection");
    tokio::spawn(connection);
    let request = Request::get("/generate_204")
        .header(http::header::HOST, RELAY)
        .header("x-iroh-challenge", format!("ts_{RELAY}"));
    let request = request.body(Empty::<Bytes>::new()).expect("a request");
    let response = sender.send_request(request).await.expect("a response");
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let answer = &response.headers()["x-iroh-response"];
    assert_eq!(answer, &format!("response ts_{RELAY}"));
}
