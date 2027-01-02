//! The guarantees of RFC 0003, between two hosts on this machine.

use std::{
    collections::BTreeMap,
    fs,
    future::{Ready, ready},
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::Path,
    process::Stdio,
    sync::Mutex,
    time::Duration,
};

use http::{Uri, header::HOST};
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use iroh::{
    EndpointAddr, RelayConfig, RelayMap, RelayMode, RelayUrl, TransportAddr,
    address_lookup::MemoryLookup,
    endpoint::{
        Builder, PortmapperConfig,
        presets::{self, Preset},
    },
    protocol::Router,
    test_utils::run_relay_server,
};
use iroh_relay::tls::CaTlsConfig;
use locket_core::{
    Author, Batch, Configuration, Connected, Declared, Encoded, HostName, PublicKey, Record, Route,
    SecretKey, Signed, System, Target, derive_key, relay_token,
};
use locket_log::{Store, storage};
use locket_net::{Net, Protocol, RELAY, Stream};
use proxy_header::{ParseConfig, ProxiedAddress, ProxyHeader, io::ProxiedStream};
use rustls::{
    ClientConfig, ClientConnection, RootCertStore, ServerConfig,
    crypto::aws_lc_rs::default_provider,
};
use rustls_acme::{AcmeConfig, caches::DirCache};
use serde_json::json;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream},
    net::{TcpListener, TcpSocket, TcpStream},
    process::{Child, Command},
    runtime,
    sync::{
        mpsc::{UnboundedReceiver, unbounded_channel},
        oneshot,
    },
    task::spawn_blocking,
    time::{Instant, error::Elapsed, sleep, timeout},
};
use tokio_rustls::{TlsAcceptor, TlsConnector, client};
use tokio_util::task::AbortOnDropHandle;

use super::*;
use crate::{connection::HEAD, proxy::Visitor};

/// The log of a host that is not the log host.
const NO_LOG: Option<fn(Author) -> Ready<locket_log::Local>> = None;

/// A locket with the public host `server` and the host `workstation`. Its log is in memory.
struct Locket {
    key: SecretKey,
    store: Store,
    addresses: MemoryLookup,
    /// The relays by which hosts learn their addresses.
    relays: Option<RelayMap>,
}

/// A host whose web requests are answered.
struct Host {
    web: Arc<Web>,
    net: Net,
    _router: Router,
    _task: AbortOnDropHandle<()>,
}

impl Locket {
    /// Returns a locket without a configuration.
    async fn empty() -> Self {
        let store = Store::open(storage("memory:///", None).unwrap()).await.unwrap();
        let (key, addresses) = (SecretKey::generate(), MemoryLookup::new());
        Self { key, store, addresses, relays: None }
    }

    /// Publishes a configuration with apps, given by their names, hosts and addresses, and with
    /// services, given by their addresses, hosts and ports.
    async fn new(apps: &[(&str, &str, &str)], services: &[(&str, &str, Target)]) -> Self {
        let locket = Self::empty().await;
        let route = |host: &str, target| Route { hosts: [host.parse().unwrap()].into(), target };
        let apps = apps.iter().map(|(name, host, address)| {
            ((*address).to_owned(), route(host, Target::App(name.parse().unwrap())))
        });
        let services = services
            .iter()
            .map(|(address, host, target)| ((*address).to_owned(), route(host, target.clone())));
        let declared = Declared {
            public: ["server".parse().unwrap()].into(),
            routes: apps.chain(services).collect(),
            ..Declared::default()
        };
        locket.deploy(1, &declared).await;
        locket.publish("server", Some(&Connected::Connected)).await;
        locket.publish("workstation", Some(&Connected::Connected)).await;
        locket
    }

    /// Publishes a configuration with both hosts.
    async fn deploy(&self, number: u64, declared: &Declared) {
        let hosts = ["server", "workstation"].map(|name| {
            let system = System {
                id: derive_key(&self.key, name).public(),
                path: "/nix/store/system".into(),
                cached: Vec::new(),
                archives: Vec::new(),
                secrets: BTreeMap::new(),
            };
            (name.parse::<HostName>().unwrap(), system)
        });
        let configuration = Configuration {
            number,
            hosts: hosts.into(),
            declared: Encoded::new(declared),
            commit: String::new(),
        };
        self.publish("", Some(&Signed::new(&configuration, &self.key))).await;
    }

    fn log(&self) -> locket_log::Local {
        self.store.log(Author::Locket)
    }

    async fn publish<T: Record>(&self, id: &str, value: Option<&T>) {
        let mut batch = Batch::after(self.log().read(&[], None).await.position);
        batch.publish(id, value);
        self.log().append(batch).await.unwrap();
    }

    /// Runs a host, of which `server` is public. Its apps answer with the name of the host and what they receive.
    async fn host(&self, name: &'static str) -> Host {
        let key = derive_key(&self.key, name);
        let preset = Local(self.addresses.clone(), self.relays.clone());
        let net = Net::new(key.clone(), self.key.public(), preset).await.unwrap();
        let addresses = net.endpoint().bound_sockets().into_iter().map(TransportAddr::Ip);
        self.addresses.set_endpoint_info(EndpointAddr::from_parts(key.public(), addresses));
        let credential = Credential {
            name: name.parse().unwrap(),
            locket: self.key.public(),
            log_host: key.public(),
            storage: None,
            key,
        };
        let respond = move |app: AppName, request: Request<Bytes>| {
            let (head, body) = request.into_parts();
            let start = body.slice(..body.len().min(5));
            let text =
                format!("{name} {app} {} {} {:?} {start:?}", head.method, head.uri, head.headers);
            async move { Some(Response::new(text.into())) }
        };
        let (log, follower) = (self.log(), net.clone());
        let task = tokio::spawn(async move { follower.follow(&log).await });
        let web = Arc::new(Web::new(&net, credential, name == "server", respond).await);
        let to_web = web.clone();
        let router = net.serve(NO_LOG, move |_, protocol, stream| {
            let web = to_web.clone();
            async move { web.serve_host(protocol, stream).await }
        });
        Host { web, net, _router: router, _task: AbortOnDropHandle::new(task) }
    }
}

/// Returns a visitor from outside, or a program of the host.
fn visitor(is_outside: bool, is_secure: bool) -> Visitor {
    let address = if is_outside { [192, 0, 2, 7] } else { [127, 0, 0, 1] };
    let local = ([203, 0, 113, 9], if is_secure { 443 } else { 80 });
    Visitor { address: (address, 50000).into(), local: local.into(), is_secure }
}

impl Host {
    /// Returns a connection of a visitor, after TLS if it is secure.
    fn connect(&self, is_outside: bool, is_secure: bool) -> DuplexStream {
        let (stream, accepted) = tokio::io::duplex(1024);
        let (web, visitor) = (self.web.clone(), visitor(is_outside, is_secure));
        tokio::spawn(async move {
            let _ = connection::serve(accepted, |request| web.answer(request, visitor)).await;
        });
        stream
    }

    /// Begins TLS as a visitor that asks for a name and offers a protocol.
    async fn connect_tls(
        &self,
        name: &str,
        protocol: &[u8],
    ) -> io::Result<client::TlsStream<DuplexStream>> {
        let (stream, accepted) = tokio::io::duplex(1024);
        let web = self.web.clone();
        tokio::spawn(async move { web.serve_tls(accepted, Some(visitor(true, true))).await });
        let client = CaTlsConfig::insecure_skip_verify();
        let mut client = client.client_config(Arc::new(default_provider())).unwrap();
        client.alpn_protocols = vec![protocol.to_vec()];
        let name = name.to_owned().try_into().unwrap();
        let handshake = TlsConnector::from(Arc::new(client)).connect(name, stream);
        timeout(Duration::from_secs(10), handshake).await?
    }

    /// Sends a request with headers that identify a visitor, by the scheme of `url`, and returns the status and the body.
    async fn post(&self, is_outside: bool, url: &str) -> (u16, String) {
        let url = url.parse::<Uri>().unwrap();
        let request = Request::post(url.path_and_query().unwrap().as_str())
            .header(HOST, url.host().unwrap())
            .header("accept", "text/html")
            .header("cookie", "visitor=1")
            .header("forwarded", "for=192.0.2.1")
            .header("x-forwarded-for", "192.0.2.1")
            .header("x-forwarded-for", "192.0.2.2")
            .header("x-forwarded-proto", "ftp")
            .header("connection", "x-forwarded-for, upgrade")
            .header("upgrade", "h2c")
            .body(Full::new(Bytes::from_static(b"hello")))
            .unwrap();
        // Visitors from outside use HTTPS.
        self.send(is_outside, is_outside, request).await
    }

    /// Returns the status, and the header `Location` or the body.
    async fn send(
        &self,
        is_outside: bool,
        is_secure: bool,
        request: Request<Full<Bytes>>,
    ) -> (u16, String) {
        let stream = self.connect(is_outside, is_secure);
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.unwrap();
        tokio::spawn(connection);
        let (head, body) = sender.send_request(request).await.unwrap().into_parts();
        let body = body.collect().await.unwrap().to_bytes();
        let text = head.headers.get("location").map_or(&body[..], |location| location.as_bytes());
        (head.status.as_u16(), String::from_utf8(text.to_vec()).unwrap())
    }
}

/// Runs `web` at free ports. Returns each port that it asks for, and the address of the listener.
fn listen(web: Arc<Web>) -> (AbortOnDropHandle<()>, UnboundedReceiver<(u16, SocketAddr)>) {
    let (sender, listeners) = unbounded_channel();
    let bind = move |(address, port)| {
        let sender = sender.clone();
        async move {
            let listener = TcpListener::bind((address, 0)).await?;
            sender.send((port, listener.local_addr()?)).unwrap();
            Ok(listener)
        }
    };
    let task = async move { web.listen(bind, tls::lets_encrypt).await };
    (AbortOnDropHandle::new(tokio::spawn(task)), listeners)
}

// r[proxy.match] r[proxy.headers] r[proxy.private]
#[tokio::test(flavor = "multi_thread")]
async fn a_request_reaches_the_app_with_the_longest_address_on_its_host() {
    let apps = [
        ("blog", "workstation", "example.org"),
        ("charts", "server", "example.org/charts"),
        ("notes", "workstation", "notes.localhost"),
    ];
    let locket = Locket::new(&apps, &[]).await;
    let (server, _workstation) = (locket.host("server").await, locket.host("workstation").await);
    let answer = |app: &str, url: &str| {
        (200, format!("{app} POST {url} {{\"accept\": \"text/html\"}} b\"hello\""))
    };
    let status = |status| (status, String::new());

    for (url, app) in [
        ("https://example.org/charts?year=2026", "server charts"),
        ("https://example.org/charts/1", "server charts"),
        ("https://example.org/", "workstation blog"),
        ("https://EXAMPLE.org/chartsx", "workstation blog"),
    ] {
        assert_eq!(server.post(true, url).await, answer(app, url));
    }
    assert_eq!(server.post(true, "https://example.org.evil/").await, status(404));
    assert_eq!(server.post(true, "https://www.example.org/").await, status(404));

    let request = Request::get("/a?b=c").header(HOST, "example.org").body(Full::default());
    let answer_to_http = server.send(true, false, request.unwrap()).await;
    assert_eq!(answer_to_http, (308, "https://example.org/a?b=c".to_owned()));

    // Only the programs of the host reach a private address, wherever the app runs.
    let private = "http://notes.localhost/";
    assert_eq!(server.post(true, "https://notes.localhost/").await, status(404));
    assert_eq!(server.post(false, private).await, answer("workstation notes", private));

    locket.publish::<Connected>("workstation", None).await;
    let is_known = |state: &State| state.connected.len() == 1;
    server.web.state.clone().wait_for(is_known).await.unwrap();
    assert_eq!(server.post(true, "https://example.org/").await, status(503));
}

// r[proxy.limit]
#[tokio::test(flavor = "multi_thread")]
async fn a_body_is_limited_on_each_host() {
    let apps = [("blog", "workstation", "example.org"), ("charts", "server", "charts.org")];
    let locket = Locket::new(&apps, &[]).await;
    let (server, _workstation) = (locket.host("server").await, locket.host("workstation").await);
    for host in ["example.org", "charts.org"] {
        for (size, expected) in [(10 << 20, 200), ((10 << 20) + 1, 413)] {
            let body = Full::new(vec![0; size].into());
            let request = Request::post("/").header(HOST, host).body(body).unwrap();
            assert_eq!(server.send(true, true, request).await.0, expected, "{host} {size}");
        }
    }
}

// r[proxy.limit]
#[tokio::test(flavor = "multi_thread")]
async fn a_visitor_waits_while_there_are_too_many() {
    let locket = Locket::new(&[("notes", "workstation", "notes.localhost")], &[]).await;
    let web = locket.host("workstation").await.web;
    // All but one of the visitors are there.
    let others = u32::try_from(listen::VISITORS).unwrap() - 1;
    let _others = web.visitors.clone().acquire_many_owned(others).await.unwrap();
    let (_task, mut listeners) = listen(web);
    let (_, address) = listeners.recv().await.unwrap();
    let request = b"GET / HTTP/1.1\r\nHost: notes.localhost\r\n\r\n";
    let visit = async || {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream.write_all(request).await.unwrap();
        stream
    };

    let mut last = visit().await;
    assert_eq!(last.read_u8().await.unwrap(), b'H');
    let mut next = visit().await;
    assert!(timeout(Duration::from_millis(500), next.read_u8()).await.is_err());
    drop(last);
    assert_eq!(timeout(Duration::from_secs(10), next.read_u8()).await.unwrap().unwrap(), b'H');
}

// r[proxy.same-origin]
#[tokio::test(flavor = "multi_thread")]
async fn a_website_does_not_reach_a_private_address() {
    let apps = [("notes", "server", "notes.localhost"), ("blog", "server", "example.org")];
    let locket = Locket::new(&apps, &[]).await;
    let server = locket.host("server").await;
    let status = async |host: &str, header, value| {
        let request = Request::post("/").header(HOST, host).header(header, value);
        server.send(false, false, request.body(Full::default()).unwrap()).await.0
    };
    for (header, value, expected) in [
        ("accept", "text/html", 200),
        ("sec-fetch-site", "none", 200),
        ("sec-fetch-site", "same-origin", 200),
        ("sec-fetch-site", "same-site", 403),
        ("sec-fetch-site", "cross-site", 403),
        ("origin", "http://notes.localhost", 200),
        ("origin", "http://other.localhost", 403),
        ("origin", "https://example.org", 403),
        ("origin", "null", 403),
    ] {
        assert_eq!(status("notes.localhost", header, value).await, expected, "{header}: {value}");
    }
    assert_eq!(status("example.org", "origin", "https://example.net").await, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_reaches_the_service_of_a_module_unchanged() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    // Nothing listens at the port, and no other program can take it.
    let unused = TcpSocket::new_v4().unwrap();
    unused.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let unused_port = unused.local_addr().unwrap().port();
    let services = [
        ("mail.example.org", "workstation", Target::Port(port)),
        ("mail.example.org/admin", "workstation", Target::Port(unused_port)),
    ];
    let locket = Locket::new(&[("blog", "server", "example.org")], &services).await;
    let (server, _workstation) = (locket.host("server").await, locket.host("workstation").await);
    let service = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"hello") {
            stream.read_buf(&mut request).await.unwrap();
        }
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").await.unwrap();
        String::from_utf8(request).unwrap()
    };

    let url = "https://mail.example.org/login?next=1";
    let (answer, request) = tokio::join!(server.post(true, url), service);
    assert_eq!(answer, (200, "ok".to_owned()));
    assert!(request.starts_with("POST /login?next=1 HTTP/1.1\r\n"), "{request}");
    assert!(request.contains("cookie: visitor=1\r\n"), "{request}");
    // r[proxy.visitor]
    let forwarded = request.lines().filter(|line| line.starts_with("x-forwarded"));
    let expected = ["x-forwarded-for: 192.0.2.7", "x-forwarded-proto: https"];
    assert_eq!(forwarded.collect::<Vec<_>>(), expected);
    // Only the upgrade to a WebSocket is passed on.
    assert!(!request.contains("connection") && !request.contains("upgrade"), "{request}");

    let (status, _) = server.post(true, "https://mail.example.org/admin").await;
    assert_eq!(status, 502);
}

/// Runs a service that accepts each WebSocket and returns what it receives. It closes the connection
/// after the message `done`.
async fn echo() -> Target {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let request = head(&mut stream).await;
                assert!(request.contains("upgrade: websocket\r\n"), "{request}");
                assert!(request.contains("connection: upgrade\r\n"), "{request}");
                let accepted = "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\n\
                                Upgrade: websocket\r\nSec-WebSocket-Accept: key\r\n\r\nhello";
                stream.write_all(accepted.as_bytes()).await.unwrap();
                let mut message = [0; 4];
                while stream.read_exact(&mut message).await.is_ok() && message != *b"done" {
                    stream.write_all(&message).await.unwrap();
                }
            });
        }
    });
    Target::Port(port)
}

/// Reads the head of a request or a response.
async fn head(stream: &mut (impl AsyncRead + Unpin)) -> String {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.unwrap());
    }
    String::from_utf8(head).unwrap()
}

/// Opens a WebSocket, and reads the first message, which the service sends with its response.
async fn open(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), host: &str) {
    let request = format!(
        "GET /play HTTP/1.1\r\nHost: {host}\r\nConnection: keep-alive, Upgrade\r\n\
         Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: key\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let response = head(stream).await;
    assert!(response.starts_with("HTTP/1.1 101 "), "{response}");
    assert!(response.contains("sec-websocket-accept: key\r\n"), "{response}");
    let mut hello = [0; 5];
    stream.read_exact(&mut hello).await.unwrap();
    assert_eq!(hello, *b"hello");
}

/// Returns whether the other side ends the stream and sends nothing before.
async fn ends(stream: &mut (impl AsyncRead + Unpin)) -> bool {
    let end = timeout(Duration::from_secs(10), stream.read_u8()).await.unwrap();
    end.is_err_and(|error| error.kind() == io::ErrorKind::UnexpectedEof)
}

/// Sends a message, and returns the answer.
async fn echoed(stream: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> [u8; 4] {
    let mut message = *b"ping";
    stream.write_all(&message).await.unwrap();
    message.fill(0);
    stream.read_exact(&mut message).await.unwrap();
    message
}

// r[proxy.upgrade]
#[tokio::test(flavor = "multi_thread")]
async fn a_websocket_reaches_a_service_on_each_host_until_a_side_ends_it() {
    let (near, far) = (echo().await, echo().await);
    let services = [("near.example.org", "server", near), ("far.example.org", "workstation", far)];
    let locket = Locket::new(&[("blog", "server", "example.org")], &services).await;
    let (server, _workstation) = (locket.host("server").await, locket.host("workstation").await);
    for host in ["near.example.org", "far.example.org"] {
        // The service ends the first one.
        let mut stream = server.connect(true, true);
        open(&mut stream, host).await;
        assert_eq!(echoed(&mut stream).await, *b"ping");
        stream.write_all(b"done").await.unwrap();
        assert!(ends(&mut stream).await);
    }
    // An app answers like to any other request.
    let mut stream = server.connect(true, true);
    let request = b"GET / HTTP/1.1\r\nHost: example.org\r\nConnection: Upgrade\r\n\
                    Upgrade: websocket\r\n\r\n";
    stream.write_all(request).await.unwrap();
    assert!(head(&mut stream).await.starts_with("HTTP/1.1 200 "));
}

// r[proxy.upgrade]
#[tokio::test(flavor = "multi_thread")]
async fn a_service_learns_that_the_visitor_has_ended_a_websocket() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = Target::Port(listener.local_addr().unwrap().port());
    let services =
        [("near.example.org", "server", port.clone()), ("far.example.org", "workstation", port)];
    let locket = Locket::new(&[], &services).await;
    let (server, _workstation) = (locket.host("server").await, locket.host("workstation").await);
    for host in ["near.example.org", "far.example.org"] {
        let mut visitor = server.connect(true, true);
        let service = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            head(&mut stream).await;
            let accepted = "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\n\
                            Upgrade: websocket\r\nSec-WebSocket-Accept: key\r\n\r\nhello";
            stream.write_all(accepted.as_bytes()).await.unwrap();
            stream
        };
        let (mut service, ()) = tokio::join!(service, open(&mut visitor, host));
        drop(visitor);
        assert!(ends(&mut service).await);
    }
}

// r[proxy.upgrade]
#[tokio::test(flavor = "multi_thread")]
async fn a_websocket_ends_when_the_host_of_its_service_is_gone() {
    let locket = Locket::new(&[], &[("far.example.org", "workstation", echo().await)]).await;
    let server = locket.host("server").await;
    // While nothing drives its runtime, the host is as silent as one without power.
    let runtime = runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let start = move || (runtime.block_on(locket.host("workstation")), runtime);
    let (_host, runtime) = spawn_blocking(start).await.unwrap();
    let (leave, leaves) = oneshot::channel::<()>();
    let driven = spawn_blocking(move || {
        let _ = runtime.block_on(leaves);
        runtime
    });
    let mut visitor = server.connect(true, true);
    open(&mut visitor, "far.example.org").await;
    assert_eq!(echoed(&mut visitor).await, *b"ping");
    drop(leave);
    let runtime = driven.await.unwrap();
    // The connection between the hosts ends after 30 s.
    let end = timeout(Duration::from_secs(60), visitor.read_u8()).await.unwrap();
    assert_eq!(end.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    runtime.shutdown_background();
}

/// Returns the seconds until the kernel asks the visitor of an accepted connection whether it is
/// there, if it does.
#[cfg(target_os = "linux")]
fn next_probe(accepted: u16, visitor: u16) -> Option<u64> {
    let table = fs::read_to_string("/proc/net/tcp").unwrap();
    let port = |address: &str| u16::from_str_radix(address.split(':').nth(1)?, 16).ok();
    table.lines().find_map(|line| {
        let fields: Vec<_> = line.split_whitespace().collect();
        let is_it = port(fields[1]) == Some(accepted) && port(fields[2]) == Some(visitor);
        // The kind of the timer, and its time in hundredths of a second.
        let time = fields[5].strip_prefix("02:").filter(|_| is_it)?;
        Some(u64::from_str_radix(time, 16).unwrap() / 100)
    })
}

// r[proxy.limit]
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_visitor_that_sends_nothing_is_asked_whether_it_is_there() {
    let locket = Locket::new(&[], &[]).await;
    let (_task, mut listeners) = listen(locket.host("workstation").await.web);
    let (_, address) = listeners.recv().await.unwrap();
    let visitor = TcpStream::connect(address).await.unwrap();
    let port = visitor.local_addr().unwrap().port();
    let probe = async {
        loop {
            if let Some(time) = next_probe(address.port(), port) {
                return time;
            }
            sleep(Duration::from_millis(20)).await;
        }
    };
    let time = timeout(Duration::from_secs(10), probe).await.unwrap();
    assert!((50..=60).contains(&time), "{time}");
}

// r[proxy.tls]
#[tokio::test(flavor = "multi_thread")]
async fn a_service_with_its_own_certificate_receives_the_connection_unread() {
    let certified = rcgen::generate_simple_self_signed(["mail.example.org".to_owned()]).unwrap();
    let certificate = certified.cert.der().clone();
    let server = ServerConfig::builder_with_provider(Arc::new(default_provider()));
    let server = server.with_safe_default_protocol_versions().unwrap().with_no_client_auth();
    let key = certified.signing_key.serialize_der().try_into().unwrap();
    let mut server = server.with_single_cert(vec![certificate.clone()], key).unwrap();
    server.alpn_protocols = vec![b"acme-tls/1".to_vec(), b"h2".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(server));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = Target::Tls(listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let config = ParseConfig { allow_v1: false, ..ParseConfig::default() };
                let stream = ProxiedStream::create_from_tokio(stream, config).await.unwrap();
                let Visitor { address, local, .. } = visitor(true, true);
                let expected = ProxiedAddress::stream(address, local);
                assert_eq!(stream.proxy_header().proxied_address(), Some(&expected));
                let mut stream = acceptor.accept(stream).await.unwrap();
                let received = stream.read_u8().await.unwrap();
                stream.write_u8(received + 1).await.unwrap();
                stream.shutdown().await.unwrap();
            });
        }
    });

    let services =
        [("mail.example.org", "server", port.clone()), ("mx.example.org", "workstation", port)];
    let locket = Locket::new(&[], &services).await;
    let (server, _workstation) = (locket.host("server").await, locket.host("workstation").await);
    for name in ["mail.example.org", "MX.example.org"] {
        for protocol in [&b"acme-tls/1"[..], b"h2"] {
            let mut stream = server.connect_tls(name, protocol).await.unwrap();
            let session = stream.get_ref().1;
            assert_eq!(session.peer_certificates().unwrap()[0], certificate);
            assert_eq!(session.alpn_protocol(), Some(protocol));
            stream.write_u8(7).await.unwrap();
            assert_eq!(stream.read_u8().await.unwrap(), 8);
            assert_eq!(stream.read_to_end(&mut Vec::new()).await.unwrap(), 0);
        }
    }
    // No address has the first name, and the second is an IP address, which is not sent.
    for name in ["www.example.org", "192.0.2.7"] {
        assert!(server.connect_tls(name, b"http/1.1").await.is_err());
    }

    // By HTTP, its name is like the others. A connection for another name does not reach it.
    let request =
        || Request::get("/a").header(HOST, "mail.example.org").body(Full::default()).unwrap();
    for is_outside in [true, false] {
        let answer = server.send(is_outside, false, request()).await;
        assert_eq!(answer, (308, "https://mail.example.org/a".to_owned()));
    }
    assert_eq!(server.send(true, true, request()).await.0, 421);
}

/// Returns the first message of a visitor that asks for a name.
fn client_hello(name: &'static str) -> Vec<u8> {
    let client = CaTlsConfig::insecure_skip_verify();
    let client = client.client_config(Arc::new(default_provider())).unwrap();
    let mut client = ClientConnection::new(Arc::new(client), name.try_into().unwrap()).unwrap();
    let mut hello = Vec::new();
    client.write_tls(&mut hello).unwrap();
    hello
}

// r[proxy.tls]
#[tokio::test(flavor = "multi_thread")]
async fn a_service_with_its_own_certificate_receives_the_address_of_a_visitor() {
    let service = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = Target::Tls(service.local_addr().unwrap().port());
    let locket = Locket::new(&[], &[("mail.example.org", "server", port)]).await;
    let (_task, mut listeners) = listen(locket.host("server").await.web);
    let port = loop {
        if let (443, address) = listeners.recv().await.unwrap() {
            break address.port();
        }
    };
    for address in [IpAddr::from(Ipv4Addr::LOCALHOST), Ipv6Addr::LOCALHOST.into()] {
        let mut visitor = TcpStream::connect((address, port)).await.unwrap();
        let hello = client_hello("mail.example.org");
        visitor.write_all(&hello).await.unwrap();
        let accepted = timeout(Duration::from_secs(10), service.accept()).await;
        let (stream, _) = accepted.unwrap().unwrap();
        let config = ParseConfig::default();
        let mut stream = ProxiedStream::create_from_tokio(stream, config).await.unwrap();
        let (source, destination) = (visitor.local_addr(), visitor.peer_addr());
        let expected = ProxiedAddress::stream(source.unwrap(), destination.unwrap());
        assert_eq!(stream.proxy_header().proxied_address(), Some(&expected));
        let mut received = vec![0; hello.len()];
        stream.read_exact(&mut received).await.unwrap();
        assert_eq!(received, hello);
    }
}

// r[proxy.tls]
#[tokio::test]
async fn a_visitor_cannot_state_an_address() {
    let service = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = Target::Tls(service.local_addr().unwrap().port());
    let locket = Locket::new(&[], &[("mail.example.org", "server", port)]).await;
    let server = locket.host("server").await;
    let stated = ProxiedAddress::stream(([127, 0, 0, 1], 1).into(), ([127, 0, 0, 1], 443).into());
    let stated = ProxyHeader::with_address(stated);
    let (mut text, mut binary) = (Vec::new(), Vec::new());
    stated.encode_v1(&mut text).unwrap();
    stated.encode_v2(&mut binary).unwrap();
    for header in [text, binary] {
        let (mut stream, accepted) = tokio::io::duplex(4096);
        stream.write_all(&[header, client_hello("mail.example.org")].concat()).await.unwrap();
        let ended = server.web.serve_tls(accepted, Some(visitor(true, true))).await;
        assert!(ended.unwrap_err().to_string().contains("corrupt message"));
    }
    let accepted = timeout(Duration::from_millis(100), service.accept()).await;
    assert!(accepted.is_err(), "the service has a connection");
}

// r[proxy.limit]
#[tokio::test]
async fn a_visitor_that_does_not_begin_tls_is_disconnected() {
    let locket = Locket::new(&[], &[]).await;
    let server = locket.host("server").await;
    tokio::time::pause();
    let (_visitor, accepted) = tokio::io::duplex(1024);
    let start = Instant::now();
    let ended = server.web.serve_tls(accepted, Some(visitor(true, true))).await;
    assert!(ended.unwrap_err().is::<Elapsed>());
    assert!((HEAD..HEAD * 2).contains(&start.elapsed()));
}

// r[proxy.limit]
#[tokio::test(flavor = "multi_thread")]
async fn a_request_without_a_body_does_not_wait_for_the_memory_of_others() {
    let locket = Locket::new(&[("blog", "server", "example.org")], &[]).await;
    let server = locket.host("server").await;
    let others = server.web.bodies.acquire_many(proxy::BODIES.try_into().unwrap()).await.unwrap();
    let request = Request::get("/").header(HOST, "example.org").body(Full::default()).unwrap();
    assert_eq!(server.send(true, true, request).await.0, 200);
    let post = server.post(true, "https://example.org/");
    tokio::pin!(post);
    assert!(timeout(Duration::from_millis(500), &mut post).await.is_err());
    drop(others);
    assert_eq!(timeout(Duration::from_secs(10), post).await.unwrap().0, 200);
}

// r[address.public]
#[tokio::test(flavor = "multi_thread")]
async fn only_a_public_host_listens_at_all_addresses() {
    let locket = Locket::new(&[("notes", "workstation", "notes.localhost")], &[]).await;
    let (server, workstation) = (locket.host("server").await, locket.host("workstation").await);
    let all = Ipv6Addr::UNSPECIFIED.into();
    let [own, own_by_ipv6]: [IpAddr; 2] = [Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()];
    for (host, expected, addresses) in [
        (&server, &[(80, all), (443, all), (RELAY, all)][..], &[own, own_by_ipv6][..]),
        (&workstation, &[(80, own)], &[own]),
    ] {
        let (_task, mut listeners) = listen(host.web.clone());
        let mut ports = Vec::new();
        for expected in expected {
            let next = timeout(Duration::from_secs(10), listeners.recv());
            let (port, listener) = next.await.unwrap().unwrap();
            assert_eq!((port, listener.ip()), *expected);
            ports.push(listener.port());
        }
        assert!(timeout(Duration::from_millis(200), listeners.recv()).await.is_err());
        // The programs of the host reach a private address.
        for address in addresses {
            assert!(responds((*address, ports[0])).await, "{address}");
        }
    }
}

/// Returns whether a program of a host gets a response of the app at `notes.localhost`.
async fn responds(address: (IpAddr, u16)) -> bool {
    let Ok(mut stream) = TcpStream::connect(address).await else { return false };
    stream.write_all(b"GET / HTTP/1.1\r\nHost: notes.localhost\r\n\r\n").await.unwrap();
    head(&mut stream).await.starts_with("HTTP/1.1 200 ")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_port_of_another_program_is_used_once_it_is_free() {
    let locket = Locket::new(&[("notes", "server", "notes.localhost")], &[]).await;
    let web = locket.host("server").await.web;
    let free = async || TcpListener::bind("[::]:0").await.unwrap().local_addr().unwrap().port();
    let ports = BTreeMap::from([(80, free().await), (443, free().await), (RELAY, free().await)]);
    let (http, others) = (ports[&80], [ports[&443], ports[&RELAY]]);
    let other = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, http)).unwrap();
    let bind = move |(address, port): (IpAddr, _)| TcpListener::bind((address, ports[&port]));
    let task = async move { web.listen(bind, tls::lets_encrypt).await };
    let _task = AbortOnDropHandle::new(tokio::spawn(task));
    sleep(Duration::from_secs(1)).await;
    // The other ports do not depend on it.
    for port in others {
        TcpStream::connect((Ipv6Addr::LOCALHOST, port)).await.unwrap();
    }
    drop(other);
    let answers = async {
        while !responds((Ipv4Addr::LOCALHOST.into(), http)).await {
            sleep(Duration::from_millis(20)).await;
        }
    };
    timeout(Duration::from_secs(10), answers).await.unwrap();
}

// r[proxy.private]
#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_has_no_connection_to_the_apps() {
    let locket = Locket::new(&[("notes", "server", "notes.localhost")], &[]).await;
    let (server, stranger) = (locket.host("server").await, locket.host("stranger").await);
    let id = server.net.endpoint().id();
    let mut received = Vec::new();
    // The host can reject the connection before or after each of these calls.
    if let Ok(mut stream) = stranger.net.stream(id, Protocol::Web).await {
        let _ = stream.write_all(b"GET http://notes.localhost/ HTTP/1.1\r\n\r\n").await;
        let _ = stream.read_to_end(&mut received).await;
    }
    assert_eq!(received, b"");
}

/// Connects a host at a free port of this machine to those at the addresses, and to the relays.
struct Local(MemoryLookup, Option<RelayMap>);

impl Preset for Local {
    fn apply(self, builder: Builder) -> Builder {
        presets::Minimal
            .apply(builder)
            .relay_mode(self.1.map_or(RelayMode::Disabled, RelayMode::Custom))
            .ca_tls_config(CaTlsConfig::insecure_skip_verify())
            .portmapper_config(PortmapperConfig::Disabled)
            .address_lookup(self.0)
            .clear_ip_transports()
            .bind_addr((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
    }
}

/// A machine that reaches others by the relay at its first URL only, and finds them there.
struct Outside(RelayUrl, Option<String>, PublicKey);

impl Preset for Outside {
    fn apply(self, builder: Builder) -> Builder {
        let Self(url, token, host) = self;
        let relay = token.map(|token| RelayConfig::new(url.clone(), None).with_auth_token(token));
        let addresses = EndpointAddr::from_parts(host, [TransportAddr::Relay(url)]);
        presets::Minimal
            .apply(builder)
            .relay_mode(RelayMode::Custom(relay.into_iter().collect()))
            .portmapper_config(PortmapperConfig::Disabled)
            .address_lookup(MemoryLookup::from_endpoint_info([addresses]))
            .clear_ip_transports()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_public_host_publishes_its_addresses() {
    let (relays, _, _relay) = run_relay_server().await.unwrap();
    let address = Address { ipv4: Some("127.0.0.1".into()), ipv6: None };
    // Before there is a configuration, every host publishes them.
    for (is_configured, expected) in [(true, &["server"][..]), (false, &["server", "workstation"])]
    {
        let locket =
            if is_configured { Locket::new(&[], &[]).await } else { Locket::empty().await };
        let locket = Locket { relays: Some(relays.clone()), ..locket };
        let mut hosts = Vec::new();
        for name in ["workstation", "server"] {
            let (host, log) = (locket.host(name).await, locket.log());
            let (web, mut reports) = (host.web.clone(), host.net.endpoint().net_report());
            let task = tokio::spawn(async move { web.publish_address(&log).await });
            hosts.push((host, AbortOnDropHandle::new(task)));
            while !reports.get().is_some_and(|report| report.has_udp()) {
                timeout(Duration::from_secs(20), reports.updated()).await.unwrap().unwrap();
            }
        }
        sleep(Duration::from_millis(500)).await;
        let events = locket.log().read(&[Address::key("")], None).await.events;
        let mut published = events.iter().map(|event| event.key.id()).collect::<Vec<_>>();
        published.sort_unstable();
        assert_eq!(published, expected);
        assert!(events.iter().all(|event| event.decode().unwrap() == Some(address.clone())));
    }
}

#[test]
fn a_public_name_has_a_certificate() {
    let route = |(address, target): (&str, _)| {
        (address.to_owned(), Route { hosts: ["server".parse().unwrap()].into(), target })
    };
    let routes = [
        ("Example.org", Target::Port(80)),
        ("example.org/charts", Target::Port(80)),
        ("mail.example.org", Target::Tls(443)),
        ("notes.localhost", Target::Port(80)),
        ("localhost/a", Target::Port(80)),
    ];
    let routes = routes.map(route).into();
    let state = State { declared: Declared { routes, ..Declared::default() }, ..State::default() };
    assert_eq!(Web::names(&state), ["example.org".to_owned()].into());
}

// r[relay.members]
#[tokio::test(flavor = "multi_thread")]
async fn a_command_reaches_a_host_by_a_relay_of_the_locket() {
    let locket = Locket::new(&[], &[]).await;
    let server = locket.host("server").await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let _relay = server.web.relay(listener).await.unwrap();
    let url = url.parse::<RelayUrl>().unwrap();
    let key = derive_key(&locket.key, "workstation");
    let (id, token) = (key.public(), relay_token(&locket.key.public()));

    // The host has the relay as its home relay.
    let outside = Outside(url.clone(), Some(token), id);
    let host = Net::new(key, locket.key.public(), outside).await.unwrap();
    let echo = async |mut stream: Stream| {
        let received = stream.read_u8().await.unwrap();
        stream.write_u8(received).await.unwrap();
    };
    let login = move |_, _, stream| echo(stream);
    let _router = host.serve(NO_LOG, login);
    host.endpoint().online().await;

    // The command knows only the address of the host.
    let limit = Duration::from_secs(10);
    let command = Net::new(locket.key.clone(), locket.key.public(), Outside(url.clone(), None, id))
        .await
        .unwrap();
    let mut stream = timeout(limit, command.stream(id, Protocol::Login)).await.unwrap().unwrap();
    stream.write_u8(7).await.unwrap();
    assert_eq!(stream.read_u8().await.unwrap(), 7);

    // Another locket has another token.
    let other = SecretKey::generate();
    let stranger = Net::new(other.clone(), other.public(), Outside(url, None, id)).await.unwrap();
    assert!(!matches!(timeout(limit, stranger.stream(id, Protocol::Login)).await, Ok(Ok(_))));
}

// r[certificate.renewed]
#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_is_obtained_and_renewed() {
    let directory = tempfile::tempdir().unwrap();
    let service = [("example.org/play", "server", echo().await)];
    let locket = Locket::new(&[("blog", "server", "example.org")], &service).await;
    let web = locket.host("server").await.web;
    let bind = async || TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (http, https, relay) = (bind().await, bind().await, bind().await);
    let [to_http, to_https] = [&http, &https].map(|it| it.local_addr().unwrap());
    let (order, _pebble) = pebble(directory.path(), to_http.port(), to_https.port()).await;
    // The host asks for them in this order, from the last to the first.
    let listeners = Mutex::new(vec![relay, https, http]);
    let bind = move |_| ready(Ok(listeners.lock().unwrap().pop().unwrap()));
    let _task = AbortOnDropHandle::new(tokio::spawn(async move { web.listen(bind, order).await }));

    // The certificate is new if it differs, so its issuer does not matter.
    let client = CaTlsConfig::insecure_skip_verify().client_config(Arc::new(default_provider()));
    let client = TlsConnector::from(Arc::new(client.unwrap()));
    // Returns the certificate that the host presents, once there is one.
    let certificate = async || {
        loop {
            let stream = TcpStream::connect(to_https).await;
            let name = "example.org".try_into().unwrap();
            if let Ok(stream) = stream
                && let Ok(stream) = client.connect(name, stream).await
            {
                return stream.get_ref().1.peer_certificates().unwrap()[0].clone();
            }
            sleep(Duration::from_millis(50)).await;
        }
    };
    let limit = Duration::from_secs(60);
    let first = timeout(limit, certificate()).await.unwrap();
    let stream = TcpStream::connect(to_https).await.unwrap();
    let name = "example.org".try_into().unwrap();
    let mut stream = client.connect(name, stream).await.unwrap();
    open(&mut stream, "example.org").await;
    let renewed = async {
        while certificate().await == first {
            sleep(Duration::from_millis(500)).await;
        }
    };
    timeout(limit, renewed).await.unwrap();
    // A connection that began with the first certificate continues.
    assert_eq!(echoed(&mut stream).await, *b"ping");
}

/// Starts Pebble, a small ACME server, which finds every name at the loopback address. Returns how
/// to order from it, and its process and its resolver.
async fn pebble(
    directory: &Path,
    http: u16,
    https: u16,
) -> (impl Fn(&str) -> AcmeConfig<io::Error> + use<>, (Child, AbortOnDropHandle<()>)) {
    let resolver = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dns = resolver.local_addr().unwrap().to_string();
    let resolver = AbortOnDropHandle::new(tokio::spawn(resolve(resolver)));
    let root = rcgen::generate_simple_self_signed(["localhost".to_owned()]).unwrap();
    let file = |name| directory.join(name);
    fs::write(file("root.pem"), root.cert.pem()).unwrap();
    fs::write(file("root.key"), root.signing_key.serialize_pem()).unwrap();
    let config = json!({ "pebble": {
        "listenAddress": "127.0.0.1:0",
        "managementListenAddress": "",
        "certificate": file("root.pem"),
        "privateKey": file("root.key"),
        "httpPort": http,
        "tlsPort": https,
        "profiles": { "default": { "description": "short", "validityPeriod": 20 } },
    }});
    fs::write(file("pebble.json"), config.to_string()).unwrap();
    let pebble = Command::new("pebble")
        .args(["-dnsserver", &dns, "-config"])
        .arg(file("pebble.json"))
        // By default, it waits at random, and rejects some valid requests.
        .envs([("PEBBLE_VA_NOSLEEP", "1"), ("PEBBLE_WFE_NONCEREJECT", "0")])
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("Pebble is in the shell of the flake");
    // Pebble does not print the port that it has received.
    let process = pebble.id().unwrap().to_string();
    let acme = loop {
        let listeners = ["-anP", "-iTCP", "-sTCP:LISTEN", "-Fn", "-p", &process];
        let listeners = Command::new("lsof").args(listeners).output().await.unwrap().stdout;
        let listeners = String::from_utf8(listeners).unwrap();
        if let Some(port) = listeners.lines().find_map(|line| line.strip_prefix("n127.0.0.1:")) {
            break port.to_owned();
        }
        sleep(Duration::from_millis(50)).await;
    };
    let mut roots = RootCertStore::empty();
    roots.add(root.cert.der().clone()).unwrap();
    let client = ClientConfig::builder_with_provider(Arc::new(default_provider()));
    let client = client.with_safe_default_protocol_versions().unwrap();
    let client = Arc::new(client.with_root_certificates(roots).with_no_client_auth());
    let cache = directory.join("cache");
    let order = move |name: &str| {
        let order = AcmeConfig::new_with_client_config([name], client.clone());
        order.cache(DirCache::new(cache.clone())).directory(format!("https://localhost:{acme}/dir"))
    };
    (order, (pebble, resolver))
}

/// Answers DNS queries, one for each connection: every name has the address 127.0.0.1.
async fn resolve(listener: TcpListener) {
    while let Ok((mut stream, _)) = listener.accept().await {
        // The question follows a header of 12 bytes, and ends with the type and the class.
        let mut message = vec![0; stream.read_u16().await.unwrap().into()];
        stream.read_exact(&mut message).await.unwrap();
        let is_ipv4 = message.ends_with(&[0, 1, 0, 1]);
        // The flags of an answer without an error, and the number of questions and answers.
        message[2..12].copy_from_slice(&[0x81, 0x80, 0, 1, 0, is_ipv4.into(), 0, 0, 0, 0]);
        if is_ipv4 {
            // The name in the question, the type, the class, 1 s, and the address with its length.
            message.extend([0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 1, 0, 4, 127, 0, 0, 1]);
        }
        stream.write_u16(message.len().try_into().unwrap()).await.unwrap();
        stream.write_all(&message).await.unwrap();
    }
}
