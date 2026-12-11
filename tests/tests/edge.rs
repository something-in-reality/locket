//! The edge: `reverse-proxy` terminates TLS for an app's hostname under a certificate it orders
//! by ACME, one order of a name in flight across the edges, redirects HTTP to HTTPS, carries a
//! module's hostname to its port behind a PROXY header built from the connection alone, and
//! passes the relay's hostname to the relay.

use std::assert_matches;
use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use http::header::{FORWARDED, HOST, LOCATION};
use http::{Method, Request, StatusCode};
use http_body_util::Empty;
use hyper_util::rt::TokioIo;
use identity::EndpointId;
use locket_test::acme::{self, First, Trusted};
use locket_test::{Exit, LOCKET, Sim, Verb, seeds};
use manifest::HostnameOption;
use proxy_header::{ProxiedAddress, ProxyHeader, Tlv};
use schema::certificate::{Certificate, Key, Order, OrderStage};
use schema::declaration::Setting;
use schema::log::{Item, Start};
use schema::test::{CLOUD, GUEST, HOSTNAME};
use schema::{Hostname, Name, Principal};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

/// The canonical locket with the relay [`RELAY`].
const RELAYED: &str = r#"
[locket]
name = "test"
relay = "relay.example.org"

[hosts.laptop]
platform = "aarch64-darwin"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.guest]
platform = "aarch64-linux"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.cloud]
platform = "aarch64-linux"
roles = ["log", "object", "edge"]
modules = ["base"]
users = []

[apps.site]
source = "github:example/site"
hosts = ["cloud"]
hostnames = ["example.org"]
"#;

/// The relay's hostname, as [`RELAYED`] states it.
const RELAY: Hostname = Hostname::from_static("relay.example.org");

/// The canonical locket with `guest` a second edge.
const EDGES: &str = r#"
[locket]
name = "test"

[hosts.laptop]
platform = "aarch64-darwin"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.guest]
platform = "aarch64-linux"
roles = ["builder", "edge"]
modules = ["base"]
users = []

[hosts.cloud]
platform = "aarch64-linux"
roles = ["log", "object", "edge"]
modules = ["base"]
users = []

[apps.site]
source = "github:example/site"
hosts = ["cloud"]
hostnames = ["example.org"]
"#;

/// The component that serves the edge.
const REVERSE_PROXY: Name = Name::from_static("reverse-proxy");

/// A module's hostname, as `mail/server` states its own.
const MAIL: &str = "mail.example.org";

/// A second hostname of the module, on the public port of [`MAIL`].
const IMAP: &str = "imap.example.org";

/// The header the relay names the endpoint it asks to admit by.
const ENDPOINT_ID: &str = "x-iroh-endpoint-id";

/// Starts the locket `locket`, each of `modules` stated by the modules of its host: the host, the hostname, its public port and the port of its host it
/// reaches. Each test's ports are its own, as the tests run at once.
async fn edge(locket: &str, modules: &[(Name, &'static str, u16, u16)]) -> Sim {
    let mut builder = Sim::builder(locket);
    for (host, name, public, port) in modules.iter().cloned() {
        builder = builder.evaluate(&host, move |evaluation| {
            let ports = BTreeMap::from([(public, port)]);
            let hostname = HostnameOption {
                ports,
                records: Vec::new(),
            };
            evaluation
                .hostnames
                .insert(name.parse().expect("a hostname"), hostname);
        });
    }
    builder.start().await
}

#[tokio::test(start_paused = true)]
async fn an_apps_hostname_is_served_over_https() {
    let sim = edge(LOCKET, &[]).await;
    let trusted = Arc::new(Trusted::new(&sim.acme().ca()));
    let port = sim.address(443).port();
    let served = async || {
        acme::tls(port, HOSTNAME.as_str(), b"http/1.1", trusted.clone())
            .await
            .ok()
    };
    let tls = sim.until(served).await;
    let presented = tls.get_ref().1.peer_certificates().and_then(<[_]>::first);
    assert_eq!(presented, Some(&acme::leaf(&sim.acme().issued()[0])));
    let request = Request::get(format!("https://{HOSTNAME}/")).body(Bytes::new());
    let response = sim.https(request.expect("a request")).await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test(start_paused = true)]
async fn a_certificate_is_published_per_edge_and_name() {
    let sim = edge(LOCKET, &[]).await;
    let key = Key {
        host: CLOUD,
        name: HOSTNAME,
    };
    let issued = async || sim.newest::<Certificate>(&key).await;
    let certificate = sim.until(issued).await;
    assert_eq!(
        sim.table::<Certificate>().await,
        BTreeMap::from([(key, certificate)])
    );
}

#[tokio::test(start_paused = true)]
async fn a_certificate_is_ordered_once() {
    let sim = edge(LOCKET, &[]).await;
    let key = Key {
        host: CLOUD,
        name: HOSTNAME,
    };
    let issued = async || sim.newest::<Certificate>(&key).await;
    let chain = sim.until(issued).await.chain;
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(sim.acme().issued(), [chain]);
}

#[tokio::test(start_paused = true)]
async fn a_certificate_with_a_third_left_is_ordered_again() {
    let sim = Sim::builder(LOCKET);
    let sim = sim.acme(First::Ending).start().await;
    let trusted = Arc::new(Trusted::new(&sim.acme().ca()));
    let port = sim.address(443).port();
    let renewed = async || {
        let tls = acme::tls(port, HOSTNAME.as_str(), b"http/1.1", trusted.clone()).await;
        let tls = tls.ok()?;
        let presented = tls.get_ref().1.peer_certificates()?.first()?.clone();
        let issued = sim.acme().issued();
        (issued.len() == 2 && presented == acme::leaf(&issued[1])).then_some(())
    };
    sim.until(renewed).await;
}

#[tokio::test(start_paused = true)]
async fn an_order_serves_the_chain_it_replaces() {
    let sim = Sim::builder(LOCKET)
        .acme(First::Ending)
        .undeclared()
        .start()
        .await;
    sim.acme().hold();
    let deploy = sim
        .run(Verb::Deploy {
            locket: None,
            yes: true,
        })
        .await;
    assert_matches!(deploy.exit, Ok(Exit::Converged));
    let key = Key {
        host: CLOUD,
        name: HOSTNAME,
    };
    let first = sim.until(async || challenged(&sim).await).await;
    sim.acme().release();
    sim.acme().hold();
    let ordering = async || {
        let certificate = sim.newest::<Certificate>(&key).await?;
        let next = challenged(&sim).await.filter(|next| *next != first);
        next.map(|_| certificate.chain)
    };
    let replaced = sim.until(ordering).await;
    assert_eq!(sim.acme().issued(), std::slice::from_ref(&replaced));
    let trusted = Arc::new(Trusted::new(&sim.acme().ca()));
    let port = sim.address(443).port();
    let tls = acme::tls(port, HOSTNAME.as_str(), b"http/1.1", trusted).await;
    let tls = tls.expect("the edge answers TLS");
    let presented = tls.get_ref().1.peer_certificates().and_then(<[_]>::first);
    assert_eq!(presented, Some(&acme::leaf(&replaced)));
}

#[tokio::test(start_paused = true)]
async fn http_redirects_to_https() {
    let sim = edge(LOCKET, &[]).await;
    let tcp = sim
        .until(async || TcpStream::connect(sim.address(80)).await.ok())
        .await;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tcp))
        .await
        .expect("HTTP/1.1");
    tokio::spawn(connection);
    let request = Request::get("/a?b")
        .header(HOST, HOSTNAME.as_str())
        .body(Empty::<Bytes>::new());
    let response = sender.send_request(request.expect("a request")).await;
    let response = response.expect("an answer");
    assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
    assert_eq!(response.headers()[LOCATION], "https://example.org/a?b");
}

#[tokio::test(start_paused = true)]
async fn a_modules_hostname_is_forwarded_behind_a_proxy_header() {
    let (public, port) = (42_025, 42_125);
    let sim = edge(LOCKET, &[(CLOUD, MAIL, public, port)]).await;
    let connected = sim.until(async || TcpStream::connect(sim.address(public)).await.ok());
    let (mut backend, mut client) = tokio::join!(sim.backend(port), connected);
    client.write_all(b"EHLO").await.expect("written");
    let peer = client.local_addr().expect("an address");
    let address = ProxiedAddress::stream(peer, sim.address(public));
    let mut sent = Vec::new();
    let header = ProxyHeader::with_tlvs(Some(address), [Tlv::Authority(MAIL.into())]);
    header.encode_v2(&mut sent).expect("a header");
    sent.extend_from_slice(b"EHLO");
    let mut read = vec![0; sent.len()];
    backend.read_exact(&mut read).await.expect("read");
    assert_eq!(read, sent);
}

#[tokio::test(start_paused = true)]
async fn names_sharing_a_port_are_forwarded_by_their_client_hello() {
    let (public, port) = (42_026, 42_126);
    let modules = [(CLOUD, MAIL, public, 42_127), (CLOUD, IMAP, public, port)];
    let sim = edge(LOCKET, &modules).await;
    let hello = acme::client_hello(IMAP);
    let connected = sim.until(async || {
        let mut client = TcpStream::connect(sim.address(public)).await.ok()?;
        client.write_all(&hello).await.ok().map(|()| client)
    });
    let (mut backend, client) = tokio::join!(sim.backend(port), connected);
    let peer = client.local_addr().expect("an address");
    let address = ProxiedAddress::stream(peer, sim.address(public));
    let mut sent = Vec::new();
    let header = ProxyHeader::with_tlvs(Some(address), [Tlv::Authority(IMAP.into())]);
    header.encode_v2(&mut sent).expect("a header");
    sent.extend_from_slice(&hello);
    let mut read = vec![0; sent.len()];
    backend.read_exact(&mut read).await.expect("read");
    assert_eq!(read, sent);
}

#[tokio::test(start_paused = true)]
async fn a_modules_hostname_on_another_host_is_carried_by_connect() {
    for seed in seeds() {
        let (public, port) = (42_028, 42_128);
        let ports = BTreeMap::from([(public, port)]);
        let sim = Sim::builder(LOCKET)
            .seed(seed)
            .evaluate(&GUEST, move |evaluation| {
                let records = Vec::new();
                evaluation.hostnames.insert(
                    MAIL.parse().expect("a hostname"),
                    HostnameOption { ports, records },
                );
            })
            .start()
            .await;
        let connected = sim.until(async || TcpStream::connect(sim.address(public)).await.ok());
        let (mut backend, mut client) = tokio::join!(sim.backend(port), connected);
        client.write_all(b"EHLO").await.expect("written");
        let peer = client.local_addr().expect("an address");
        let address = ProxiedAddress::stream(peer, sim.address(public));
        let mut sent = Vec::new();
        let header = ProxyHeader::with_tlvs(Some(address), [Tlv::Authority(MAIL.into())]);
        header.encode_v2(&mut sent).expect("a header");
        sent.extend_from_slice(b"EHLO");
        let mut read = vec![0; sent.len()];
        backend.read_exact(&mut read).await.expect("read");
        assert_eq!(read, sent);
    }
}

#[tokio::test(start_paused = true)]
async fn the_relays_hostname_reaches_the_relay() {
    let sim = edge(RELAYED, &[]).await;
    let key = Key {
        host: CLOUD,
        name: RELAY,
    };
    sim.until(async || sim.newest::<Certificate>(&key).await)
        .await;
    let declaration = sim.declaration();
    let settings = &declaration.components[&REVERSE_PROXY].settings;
    let Setting::Value(relay) = &settings["relay-https"] else {
        panic!("the relay's address is a value");
    };
    let relay = TcpListener::bind(relay.as_str())
        .await
        .expect("the relay binds");
    let hello = acme::client_hello(RELAY.as_str());
    let mut client = TcpStream::connect(sim.address(443))
        .await
        .expect("the edge listens");
    client.write_all(&hello).await.expect("written");
    let (mut passed, _) = relay.accept().await.expect("a connection");
    let mut read = vec![0; hello.len()];
    passed.read_exact(&mut read).await.expect("read");
    assert_eq!(read, hello);
}

#[tokio::test(start_paused = true)]
async fn the_relay_admits_the_locket_and_each_declared_host() {
    let sim = edge(RELAYED, &[]).await;
    let key = Key {
        host: CLOUD,
        name: RELAY,
    };
    sim.until(async || sim.newest::<Certificate>(&key).await)
        .await;
    let declaration = sim.declaration();
    let settings = &declaration.components[&REVERSE_PROXY].settings;
    let Setting::Value(access) = &settings["relay-access"] else {
        panic!("the relay's admission is a value");
    };
    let access: u16 = access.parse().expect("a port");
    let locket = |seed| schema::test::root(seed).child(&schema::test::LOCKET).id();
    let hosts = declaration
        .hosts
        .values()
        .map(|host| EndpointId::from(host.id));
    let ids = hosts.chain([locket(sim.seed()).into(), locket(!sim.seed()).into()]);
    let mut answered = Vec::new();
    for id in ids {
        let tcp = TcpStream::connect((Ipv4Addr::LOCALHOST, access)).await;
        let handshake = hyper::client::conn::http1::handshake(TokioIo::new(tcp.expect("a port")));
        let (mut sender, connection) = handshake.await.expect("HTTP/1.1");
        tokio::spawn(connection);
        let request = Request::post("/").header(ENDPOINT_ID, id.to_string());
        let request = request.body(Empty::<Bytes>::new()).expect("a request");
        answered.push(
            sender
                .send_request(request)
                .await
                .expect("an answer")
                .status(),
        );
    }
    let ok = StatusCode::OK;
    assert_eq!(answered, [ok, ok, ok, ok, StatusCode::FORBIDDEN]);
}

/// Returns the digest of the challenge of the order of [`HOSTNAME`] in flight, where one is.
async fn challenged(sim: &Sim) -> Option<[u8; 32]> {
    match sim.newest::<Order>(&HOSTNAME).await?.stage {
        OrderStage::Challenged { digest } => Some(digest),
        OrderStage::Ordering | OrderStage::Done(_) => None,
    }
}

#[tokio::test(start_paused = true)]
async fn a_second_edge_does_not_order_a_name_in_flight() {
    let sim = Sim::builder(EDGES).undeclared().start().await;
    sim.acme().hold();
    let deploy = sim
        .run(Verb::Deploy {
            locket: None,
            yes: true,
        })
        .await;
    assert_matches!(deploy.exit, Ok(Exit::Converged));
    let orders = sim.log_as(&Principal::Operator).topic::<Order>();
    let mut orders = orders.subscribe(Start::All).await.expect("admitted");
    sim.until(async || challenged(&sim).await).await;
    sim.acme().release();
    let certified = async || {
        let table = sim.table::<Certificate>().await;
        (table.len() == 2).then(|| table.into_keys().map(|key| key.host).collect::<Vec<_>>())
    };
    assert_eq!(sim.until(certified).await, [CLOUD, GUEST]);
    let mut stages = Vec::new();
    let read = Duration::from_secs(1);
    while let Ok(Some(item)) = tokio::time::timeout(read, orders.next()).await {
        let Item::Event(event) = item.expect("admitted") else {
            continue;
        };
        let event = event.decode::<Order>().expect("an order");
        let author = event
            .author
            .placement()
            .map(|placement| placement.host.clone());
        stages.push((author, event.value.expect("a stage").stage));
    }
    let taken = stages.windows(2).filter_map(|pair| match pair {
        [before, (by, OrderStage::Ordering)] => Some((before, by)),
        _ => None,
    });
    for ((held_by, held), by) in taken {
        assert_matches!(
            held,
            OrderStage::Done(_),
            "{by:?} took the name while {held_by:?} held it"
        );
    }
    let issued = stages
        .iter()
        .filter(|(_, stage)| *stage == OrderStage::Done(Ok(())));
    let mut issued: Vec<_> = issued.filter_map(|(by, _)| by.clone()).collect();
    issued.sort();
    assert_eq!(issued, [CLOUD, GUEST]);
    assert_eq!(sim.acme().issued().len(), 2);
}

/// Returns the edge's HTTP/1.1 over TLS for [`HOSTNAME`], once it serves the certificate the
/// ACME stand-in issued.
async fn terminated(sim: &Sim) -> hyper::client::conn::http1::SendRequest<Empty<Bytes>> {
    let trusted = Arc::new(Trusted::new(&sim.acme().ca()));
    let port = sim.address(443).port();
    let tls = sim
        .until(async || {
            acme::tls(port, HOSTNAME.as_str(), b"http/1.1", trusted.clone())
                .await
                .ok()
        })
        .await;
    let handshake = hyper::client::conn::http1::handshake(TokioIo::new(tls)).await;
    let (sender, connection) = handshake.expect("HTTP/1.1");
    tokio::spawn(connection);
    sender
}

/// Returns the `CONNECT` of `name:port` a client sends, stating `forwarded` as its `Forwarded`.
fn connect(name: &str, port: u16, forwarded: &str) -> Request<Empty<Bytes>> {
    let request = Request::builder()
        .method(Method::CONNECT)
        .uri(format!("{name}:{port}"))
        .header(FORWARDED, forwarded)
        .body(Empty::new());
    request.expect("a request")
}

#[tokio::test(start_paused = true)]
async fn a_clients_connect_is_refused() {
    let (public, port) = (42_029, 42_129);
    let sim = edge(LOCKET, &[(CLOUD, MAIL, public, port)]).await;
    let mut sender = terminated(&sim).await;
    let request = connect(MAIL, public, "for=\"192.0.2.1:1\";by=\"192.0.2.2:2\"");
    let response = sender.send_request(request).await.expect("an answer");
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    let request = Request::get("/")
        .header(HOST, MAIL)
        .body(Empty::<Bytes>::new());
    let response = sender.send_request(request.expect("a request")).await;
    let misdirected = response.expect("an answer").status();
    assert_eq!(misdirected, StatusCode::MISDIRECTED_REQUEST);
}

#[tokio::test(start_paused = true)]
async fn a_clients_forwarded_header_does_not_reach_a_modules_proxy_header() {
    let (public, port) = (42_030, 42_130);
    let sim = edge(LOCKET, &[(GUEST, MAIL, public, port)]).await;
    let mut sender = terminated(&sim).await;
    let forged = "for=\"192.0.2.1:1\";by=\"192.0.2.2:2\"";
    let clients = async {
        let request = connect(MAIL, public, forged);
        let refused = sender.send_request(request).await.expect("an answer");
        assert_eq!(refused.status(), StatusCode::METHOD_NOT_ALLOWED);
        let client = TcpStream::connect(sim.address(public)).await;
        let mut client = client.expect("the edge listens");
        client.write_all(b"EHLO").await.expect("written");
        client
    };
    let (mut backend, client) = tokio::join!(sim.backend(port), clients);
    let peer = client.local_addr().expect("an address");
    let address = ProxiedAddress::stream(peer, sim.address(public));
    let mut sent = Vec::new();
    let header = ProxyHeader::with_tlvs(Some(address), [Tlv::Authority(MAIL.into())]);
    header.encode_v2(&mut sent).expect("a header");
    sent.extend_from_slice(b"EHLO");
    let mut read = vec![0; sent.len()];
    backend.read_exact(&mut read).await.expect("read");
    assert_eq!(read, sent);
}
