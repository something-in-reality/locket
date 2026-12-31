//! The guarantees of RFC 0003, between two hosts on this machine.

use std::{
    collections::BTreeMap,
    fs,
    future::Ready,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::fd::AsFd,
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
use rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs::default_provider};
use rustls_acme::{AcmeConfig, caches::DirCache};
use serde_json::json;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpSocket, TcpStream},
    process::{Child, Command},
    sync::mpsc::{UnboundedReceiver, unbounded_channel},
    time::{sleep, timeout},
};
use tokio_rustls::TlsConnector;
use tokio_util::task::AbortOnDropHandle;

use super::*;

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
    async fn new(apps: &[(&str, &str, &str)], services: &[(&str, &str, u16)]) -> Self {
        let locket = Self::empty().await;
        let route = |host: &str, target| Route { hosts: [host.parse().unwrap()].into(), target };
        let apps = apps.iter().map(|(name, host, address)| {
            ((*address).to_owned(), route(host, Target::App(name.parse().unwrap())))
        });
        let services = services
            .iter()
            .map(|(address, host, port)| ((*address).to_owned(), route(host, Target::Port(*port))));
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

    /// Runs a host, whose apps answer with the name of the host and what they receive.
    async fn host(&self, name: &'static str) -> Host {
        let key = derive_key(&self.key, name);
        let preset = Local(self.addresses.clone(), self.relays.clone());
        let net = Net::host(key.clone(), self.key.public(), preset).await.unwrap();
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
        let web = Arc::new(Web::new(&net, credential, respond).await);
        let to_web = web.clone();
        let router = net.serve(NO_LOG, move |_, _, stream| {
            let web = to_web.clone();
            async move { web.answer_host(stream).await }
        });
        Host { web, net, _router: router, _task: AbortOnDropHandle::new(task) }
    }
}

impl Host {
    /// Sends a request with headers that identify a visitor, by the scheme of `url`, and returns the status and the body.
    async fn post(&self, is_outside: bool, url: &str) -> (u16, String) {
        let url = url.parse::<Uri>().unwrap();
        let request = Request::post(url.path_and_query().unwrap().as_str())
            .header(HOST, url.host().unwrap())
            .header("accept", "text/html")
            .header("cookie", "visitor=1")
            .header("forwarded", "for=192.0.2.1")
            .header("x-forwarded-for", "192.0.2.1")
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
        let (stream, accepted) = tokio::io::duplex(1024);
        let web = self.web.clone();
        tokio::spawn(async move {
            proxy::serve(accepted, |request| web.answer(request, is_outside, is_secure)).await;
        });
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
    let task = async move { web.listen(bind, certificates::lets_encrypt).await };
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
    let others = u32::try_from(proxy::VISITORS).unwrap() - 1;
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
        ("mail.example.org", "workstation", port),
        ("mail.example.org/admin", "workstation", unused_port),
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

    let (status, _) = server.post(true, "https://mail.example.org/admin").await;
    assert_eq!(status, 502);
}

// r[address.public]
#[tokio::test(flavor = "multi_thread")]
async fn only_a_public_host_listens_at_all_addresses() {
    let locket = Locket::new(&[], &[]).await;
    let server = locket.host("server").await;
    let (_task, mut listeners) = listen(server.web.clone());
    let mut next =
        async || timeout(Duration::from_secs(10), listeners.recv()).await.unwrap().unwrap();
    let (_, own) = next().await;
    assert_eq!(own.ip(), Ipv4Addr::LOCALHOST);
    let mut public = async || {
        let ports = [next().await, next().await, next().await];
        assert!(ports.iter().all(|(_, address)| address.ip() == Ipv6Addr::UNSPECIFIED));
        assert_eq!(ports.map(|(asked, _)| asked), [80, 443, RELAY]);
        ports.map(|(_, address)| address.port())
    };
    let is_open = async |port| TcpStream::connect((Ipv6Addr::LOCALHOST, port)).await.is_ok();
    // The host becomes private, and then public again.
    let first = public().await;
    locket.deploy(2, &Declared::default()).await;
    for port in first {
        let closes = async { while is_open(port).await {} };
        timeout(Duration::from_secs(10), closes).await.unwrap();
    }
    TcpStream::connect(own).await.unwrap();
    let declared = Declared { public: ["server".parse().unwrap()].into(), ..Declared::default() };
    locket.deploy(3, &declared).await;
    for port in public().await {
        assert!(is_open(port).await);
    }
    TcpStream::connect(own).await.unwrap();
    assert!(timeout(Duration::from_millis(200), next()).await.is_err());
}

/// Returns free ports in place of 80, 443 and that of the relay.
async fn free_ports() -> BTreeMap<u16, u16> {
    let free = async || TcpListener::bind("[::]:0").await.unwrap().local_addr().unwrap().port();
    [(80, free().await), (443, free().await), (RELAY, free().await)].into()
}

/// Runs `web` as a host does, at these ports. `keep` receives each listener.
fn listen_at(
    web: Arc<Web>,
    ports: BTreeMap<u16, u16>,
    keep: impl Fn(&TcpListener) + Send + Sync + 'static,
) -> AbortOnDropHandle<()> {
    let keep = Arc::new(keep);
    let bind = move |(address, port)| {
        let (port, keep) = (ports[&port], keep.clone());
        async move { proxy::bind((address, port)).await.inspect(|listener| keep(listener)) }
    };
    let task = async move { web.listen(bind, certificates::lets_encrypt).await };
    AbortOnDropHandle::new(tokio::spawn(task))
}

/// Returns whether a visitor gets a response within `limit`, by HTTP.
async fn responds(address: (IpAddr, u16), limit: u64) -> bool {
    let visit = async {
        loop {
            if let Ok(mut stream) = TcpStream::connect(address).await
                && stream.write_all(b"GET / HTTP/1.1\r\nHost: none\r\n\r\n").await.is_ok()
                && stream.read_u8().await.is_ok()
            {
                return;
            }
            sleep(Duration::from_millis(20)).await;
        }
    };
    timeout(Duration::from_secs(limit), visit).await.is_ok()
}

// r[address.public]
#[tokio::test(flavor = "multi_thread")]
async fn a_host_answers_at_once_whenever_it_becomes_public_or_private() {
    let locket = Locket::new(&[], &[]).await;
    let server = locket.host("server").await;
    // A program that the daemon starts has a copy of each listener until it begins.
    let copies = Arc::new(Mutex::new(Vec::new()));
    let of_program = copies.clone();
    let copy = move |listener: &TcpListener| {
        of_program.lock().unwrap().push(listener.as_fd().try_clone_to_owned().unwrap());
    };
    let ports = free_ports().await;
    let _task = listen_at(server.web.clone(), ports.clone(), copy);
    for number in 2..8 {
        let is_public = number % 2 == 1;
        let public = is_public.then(|| "server".parse().unwrap()).into_iter().collect();
        locket.deploy(number, &Declared { public, ..Declared::default() }).await;
        sleep(Duration::from_millis(200)).await;
        copies.lock().unwrap().clear();
        assert!(responds((Ipv4Addr::LOCALHOST.into(), ports[&80]), 2).await, "{number}");
        let visitor = (Ipv6Addr::LOCALHOST.into(), ports[&80]);
        assert_eq!(responds(visitor, 2).await, is_public, "{number}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_port_of_another_program_is_used_once_it_is_free() {
    let locket = Locket::new(&[], &[]).await;
    let server = locket.host("server").await;
    let ports = free_ports().await;
    let other = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, ports[&80])).unwrap();
    let _task = listen_at(server.web.clone(), ports.clone(), |_| {});
    sleep(Duration::from_secs(1)).await;
    // The other ports do not depend on it.
    for port in [ports[&443], ports[&RELAY]] {
        TcpStream::connect((Ipv6Addr::LOCALHOST, port)).await.unwrap();
    }
    drop(other);
    for address in [Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()] {
        assert!(responds((address, ports[&80]), 10).await, "{address}");
    }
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
    let target = Target::Port(80);
    let route = |address: &str| {
        (
            address.to_owned(),
            Route { hosts: ["server".parse().unwrap()].into(), target: target.clone() },
        )
    };
    let addresses = ["Example.org", "example.org/charts", "notes.localhost", "localhost/a"];
    let declared = Declared { routes: addresses.map(route).into(), ..Declared::default() };
    assert_eq!(routes::names(&declared), ["example.org".to_owned()].into());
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
    let host = Net::host(key, locket.key.public(), outside).await.unwrap();
    let echo = async |mut stream: Stream| {
        let received = stream.read_u8().await.unwrap();
        stream.write_u8(received).await.unwrap();
    };
    let login = move |_, _, stream| echo(stream);
    let _router = host.serve(NO_LOG, login);
    host.endpoint().online().await;

    // The command knows only the address of the host.
    let limit = Duration::from_secs(10);
    let command = Net::locket(locket.key.clone(), Outside(url.clone(), None, id)).await.unwrap();
    let mut stream = timeout(limit, command.stream(id, Protocol::Login)).await.unwrap().unwrap();
    stream.write_u8(7).await.unwrap();
    assert_eq!(stream.read_u8().await.unwrap(), 7);

    // Another locket has another token.
    let stranger = Net::locket(SecretKey::generate(), Outside(url, None, id)).await.unwrap();
    assert!(!matches!(timeout(limit, stranger.stream(id, Protocol::Login)).await, Ok(Ok(_))));
}

// r[certificate.renewed]
#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_is_obtained_and_renewed() {
    let directory = tempfile::tempdir().unwrap();
    let locket = Locket::new(&[("blog", "server", "example.org")], &[]).await;
    let web = locket.host("server").await.web;
    let bind = async || TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (http, https, relay) = (bind().await, bind().await, bind().await);
    let [to_http, to_https] = [&http, &https].map(|it| it.local_addr().unwrap());
    let (order, _pebble) = pebble(directory.path(), to_http.port(), to_https.port()).await;
    // The host asks for them in this order, from the last to the first.
    let listeners = Mutex::new(vec![relay, https, http]);
    let bind = move |(address, _): (IpAddr, u16)| {
        let of_visitors = address.is_unspecified();
        let listener = of_visitors.then(|| listeners.lock().unwrap().pop().unwrap());
        async move {
            match listener {
                Some(listener) => Ok(listener),
                None => TcpListener::bind((address, 0)).await,
            }
        }
    };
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
    let renewed = async {
        while certificate().await == first {
            sleep(Duration::from_millis(500)).await;
        }
    };
    timeout(limit, renewed).await.unwrap();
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
