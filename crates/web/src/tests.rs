//! The guarantees of RFC 0003, between two hosts on this machine.

use std::{
    collections::BTreeMap,
    future::Ready,
    net::{TcpListener, UdpSocket},
    time::Duration,
};

use http::{Uri, header::HOST};
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use iroh::{
    EndpointAddr, RelayConfig, RelayMode, RelayUrl, TransportAddr,
    address_lookup::MemoryLookup,
    endpoint::{
        Builder, PortmapperConfig,
        presets::{self, Preset},
    },
    protocol::Router,
};
use locket_core::{
    App, Argument, Author, Configuration, Connected, Declared, Encoded, HostName, PublicKey,
    Record, SecretKey, Service, Signed, System, derive_key, relay_token,
};
use locket_log::{Durable, Store, storage};
use locket_net::{Net, Stream};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::{sleep, timeout},
};
use tokio_util::task::AbortOnDropHandle;

use super::*;

/// A locket with the public host `server` and the host `workstation`. Its log is in memory.
struct Locket {
    key: SecretKey,
    store: Store,
    addresses: MemoryLookup,
}

/// A host whose web requests are answered.
struct Host {
    site: Arc<Site>,
    endpoint: Endpoint,
    _router: Router,
    _task: AbortOnDropHandle<()>,
}

impl Locket {
    /// Publishes a configuration with apps, given by their names, hosts and addresses, and with
    /// services, given by their addresses, hosts and ports.
    async fn new(apps: &[(&str, &str, &str)], services: &[(&str, &str, u16)]) -> Self {
        let store = Store::open(storage("memory:///", None).unwrap()).await.unwrap();
        let locket = Self { key: SecretKey::generate(), store, addresses: MemoryLookup::new() };
        let component = locket.log().store(&b"component"[..]).await.unwrap();
        let app = |(name, host, address): &(&str, &str, &str)| {
            let address = Argument::Setting((*address).to_owned());
            let app = App {
                hosts: [host.parse().unwrap()].into(),
                component,
                arguments: [("address".to_owned(), address)].into(),
            };
            (name.parse().unwrap(), app)
        };
        let service = |(address, host, port): &(&str, &str, u16)| {
            ((*address).to_owned(), Service { host: host.parse().unwrap(), port: *port })
        };
        let declared = Declared {
            apps: apps.iter().map(app).collect(),
            public: ["server".parse().unwrap()].into(),
            services: services.iter().map(service).collect(),
        };
        let hosts = ["server", "workstation"].map(|name| {
            let system = System {
                id: derive_key(&locket.key, name).public(),
                path: "/nix/store/system".into(),
                cached: Vec::new(),
                archives: Vec::new(),
                secrets: BTreeMap::new(),
            };
            (name.parse::<HostName>().unwrap(), system)
        });
        let configuration = Configuration {
            number: 1,
            hosts: hosts.into(),
            declared: Encoded::new(&declared),
            commit: String::new(),
        };
        locket.publish("", Some(&Signed::new(&configuration, &locket.key))).await;
        locket.publish("server", Some(&Connected::Connected)).await;
        locket.publish("workstation", Some(&Connected::Connected)).await;
        locket
    }

    fn log(&self) -> Durable {
        self.store.durable(Author::Locket)
    }

    async fn publish<T: Record>(&self, id: &str, value: Option<&T>) {
        let mut batch = Batch::after(self.log().read(&[], None).await.position);
        batch.publish(id, value);
        self.log().append(batch).await.unwrap();
    }

    /// Runs a host, whose apps answer with the name of the host and what they receive.
    async fn host(&self, name: &'static str) -> Host {
        let key = derive_key(&self.key, name);
        let address = UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let addresses = EndpointAddr::from_parts(key.public(), [TransportAddr::Ip(address)]);
        self.addresses.set_endpoint_info(addresses);
        let endpoint = Endpoint::builder(presets::Minimal)
            .secret_key(key.clone())
            .relay_mode(RelayMode::Disabled)
            .portmapper_config(PortmapperConfig::Disabled)
            .address_lookup(self.addresses.clone())
            .clear_ip_transports()
            .bind_addr(address)
            .unwrap()
            .bind()
            .await
            .unwrap();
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
            async move { Some(Response::new(text.into())) }.boxed()
        };
        let site = Arc::new(Site {
            state: watch::Sender::new(State::read(&credential, &self.log()).await),
            credential,
            pool: ConnectionPool::new(endpoint.clone(), ALPN, proxy::pool()),
            memory: Semaphore::new(proxy::MEMORY),
            respond: Box::new(respond),
        });
        let web = Web::default();
        web.0.set(site.clone()).ok().unwrap();
        let router = Router::builder(endpoint.clone()).accept(ALPN, web).spawn();
        let (log, running) = (self.log(), site.clone());
        let task = tokio::spawn(async move { running.follow(&log).await });
        Host { site, endpoint, _router: router, _task: AbortOnDropHandle::new(task) }
    }
}

impl Host {
    /// Sends a request with headers that identify a visitor, and returns the status and the body.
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
        self.send(is_outside, request).await
    }

    async fn send(&self, is_outside: bool, request: Request<Full<Bytes>>) -> (u16, String) {
        let (stream, accepted) = tokio::io::duplex(1024);
        tokio::spawn(self.site.clone().serve_visitor(accepted, is_outside));
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.unwrap();
        tokio::spawn(connection);
        let (head, body) = sender.send_request(request).await.unwrap().into_parts();
        let body = body.collect().await.unwrap().to_bytes();
        (head.status.as_u16(), String::from_utf8(body.to_vec()).unwrap())
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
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
        ("http://example.org/charts?year=2026", "server charts"),
        ("http://example.org/charts/1", "server charts"),
        ("http://example.org/", "workstation blog"),
        ("http://EXAMPLE.org/chartsx", "workstation blog"),
    ] {
        assert_eq!(server.post(true, url).await, answer(app, url));
    }
    assert_eq!(server.post(true, "http://example.org.evil/").await, status(404));
    assert_eq!(server.post(true, "http://www.example.org/").await, status(404));

    // Only the programs of the host reach a private address, wherever the app runs.
    let private = "http://notes.localhost/";
    assert_eq!(server.post(true, private).await, status(404));
    assert_eq!(server.post(false, private).await, answer("workstation notes", private));

    locket.publish::<Connected>("workstation", None).await;
    let is_known = |state: &State| state.connected.len() == 1;
    server.site.state.subscribe().wait_for(is_known).await.unwrap();
    assert_eq!(server.post(true, "http://example.org/").await, status(503));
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
            assert_eq!(server.send(true, request).await.0, expected, "{host} {size}");
        }
    }
}

// r[proxy.same-origin]
#[tokio::test(flavor = "multi_thread")]
async fn a_website_does_not_reach_a_private_address() {
    let apps = [("notes", "server", "notes.localhost"), ("blog", "server", "example.org")];
    let locket = Locket::new(&apps, &[]).await;
    let server = locket.host("server").await;
    let status = async |host: &str, header, value| {
        let request = Request::post("/").header(HOST, host).header(header, value);
        server.send(false, request.body(Full::default()).unwrap()).await.0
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
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let unused = free_port();
    let services = [
        ("mail.example.org", "workstation", port),
        ("mail.example.org/admin", "workstation", unused),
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

    let url = "http://mail.example.org/login?next=1";
    let (answer, request) = tokio::join!(server.post(true, url), service);
    assert_eq!(answer, (200, "ok".to_owned()));
    assert!(request.starts_with("POST /login?next=1 HTTP/1.1\r\n"), "{request}");
    assert!(request.contains("cookie: visitor=1\r\n"), "{request}");

    let (status, _) = server.post(true, "http://mail.example.org/admin").await;
    assert_eq!(status, 502);
}

// r[address.public]
#[tokio::test(flavor = "multi_thread")]
async fn only_a_public_host_listens_at_all_addresses() {
    let locket = Locket::new(&[], &[]).await;
    for (name, is_public) in [("workstation", false), ("server", true)] {
        let site = locket.host(name).await.site;
        let (port, relay) = (free_port(), free_port());
        let _task =
            AbortOnDropHandle::new(tokio::spawn(async move { site.listen(port, relay).await }));
        while TcpStream::connect(("127.0.0.1", port)).await.is_err() {
            sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(TcpStream::connect(("::1", port)).await.is_ok(), is_public);
    }
}

// r[proxy.private]
#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_has_no_connection_to_the_apps() {
    let locket = Locket::new(&[("notes", "server", "notes.localhost")], &[]).await;
    let (server, stranger) = (locket.host("server").await, locket.host("stranger").await);
    let connection = stranger.endpoint.connect(server.endpoint.id(), ALPN).await.unwrap();
    let (mut to, mut from) = connection.open_bi().await.unwrap();
    to.write_all(b"GET http://notes.localhost/ HTTP/1.1\r\n\r\n").await.unwrap();
    assert!(from.read_to_end(1000).await.is_err());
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

// r[relay.members]
#[tokio::test(flavor = "multi_thread")]
async fn a_command_reaches_a_host_by_a_relay_of_the_locket() {
    let locket = Locket::new(&[], &[]).await;
    let (server, port) = (locket.host("server").await, free_port());
    let _relay = server.site.relay(port).await.unwrap();
    let url = format!("http://127.0.0.1:{port}").parse::<RelayUrl>().unwrap();
    let key = derive_key(&locket.key, "workstation");
    let (id, token) = (key.public(), relay_token(&locket.key.public()));

    // The host has the relay as its home relay.
    let outside = Outside(url.clone(), Some(token), id);
    let host = Net::host(key, locket.key.public(), outside).await.unwrap();
    let echo = async |mut stream: Stream| {
        let received = stream.read_u8().await.unwrap();
        stream.write_u8(received).await.unwrap();
    };
    let login = move |stream| echo(stream);
    let _router = host.serve(None::<fn(Author) -> Ready<Durable>>, login).spawn();
    host.online().await;

    // The command knows only the address of the host.
    let limit = Duration::from_secs(10);
    let command = Net::locket(locket.key.clone(), Outside(url.clone(), None, id)).await.unwrap();
    let mut stream = timeout(limit, command.login(id)).await.unwrap().unwrap();
    stream.write_u8(7).await.unwrap();
    assert_eq!(stream.read_u8().await.unwrap(), 7);

    // Another locket has another token.
    let stranger = Net::locket(SecretKey::generate(), Outside(url, None, id)).await.unwrap();
    assert!(!matches!(timeout(limit, stranger.login(id)).await, Ok(Ok(_))));
}
