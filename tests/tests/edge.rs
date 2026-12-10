//! `reverse-proxy` on the canonical locket: `cloud` is the edge, and `guest` serves the names
//! its module states. The edge listens on loopback ports the simulation chooses
//! ([`Sim::address`]), orders from the ACME directory's stand-in, and passes the relay's name to a
//! listener of the test.

use std::collections::BTreeMap;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::pin;
use std::sync::Arc;

use bytes::Bytes;
use futures::FutureExt as _;
use http::header::LOCATION;
use http::{Method, StatusCode};
use http_body_util::Full;
use identity::EndpointId;
use locket_test::acme::{self, Trusted};
use locket_test::{LOCKET, QUIET, Sim, free};
use manifest::Hostname;
use proxy_header::{ParseConfig, ProxyHeader};
use schema::certificate::{Certificate, Key};
use schema::test::{CLOUD, GUEST, HOSTNAME, root};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

/// The canonical locket, which states the name its relay is served at.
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

/// The name the locket's relay is served at.
const RELAY: &str = "relay.example.org";

/// A name a module of `guest` serves.
const GIT: &str = "git.example.org";

/// A name a module of `cloud` serves.
const MAIL: &str = "mail.example.org";

/// A name the declaration does not state.
const UNKNOWN: &str = "unknown.example.org";

/// Drives `future` to its end, polling it each 100 ms of simulated time.
async fn within<T>(sim: &Sim, future: impl Future<Output = T>) -> T {
    let mut future = pin!(future);
    sim.until(async || future.as_mut().now_or_never()).await
}

/// Returns the chain `cloud`'s edge holds for `name`, once it is issued.
async fn issued(sim: &Sim, name: &str) -> String {
    let key = Key {
        host: CLOUD,
        name: name.to_owned(),
    };
    sim.until(async || sim.newest::<Certificate>(&key).await?.chain)
        .await
}

/// Returns a listener of loopback, as a module's software listens, and its port.
async fn software() -> (TcpListener, u16) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
    let listener = listener.expect("a listener");
    let port = listener.local_addr().expect("a bound address").port();
    (listener, port)
}

/// Returns what a module's name states of itself: `port` of its host reached at `public`.
fn serving(public: u16, port: u16) -> Hostname {
    Hostname {
        ports: BTreeMap::from([(public, port)]),
        records: Vec::new(),
    }
}

/// Accepts a connection on `listener` as a module's software does, and reads its PROXY header and
/// `length` bytes after it. Returns the connection, the header's addresses and name, and the bytes.
async fn proxied(
    sim: &Sim,
    listener: &TcpListener,
    length: usize,
) -> (TcpStream, (SocketAddr, SocketAddr, String), Vec<u8>) {
    let (mut service, _) = within(sim, listener.accept())
        .await
        .expect("the software accepts");
    let mut read = Vec::new();
    let mut chunk = [0; 4096];
    let (header, at) = loop {
        let length = within(sim, service.read(&mut chunk))
            .await
            .expect("the software reads");
        assert_ne!(length, 0, "the connection ends before its header");
        read.extend_from_slice(&chunk[..length]);
        match ProxyHeader::parse(&read, ParseConfig::default()) {
            Ok((header, at)) => {
                let address = header.proxied_address().expect("the header's addresses");
                let name = header.authority().expect("the header's name").to_owned();
                break ((address.source, address.destination, name), at);
            }
            Err(proxy_header::Error::BufferTooShort) => {}
            Err(error) => panic!("no PROXY header: {error}"),
        }
    };
    let mut bytes = read.split_off(at);
    while bytes.len() < length {
        let read = within(sim, service.read(&mut chunk))
            .await
            .expect("the software reads");
        assert_ne!(read, 0, "the connection ends early");
        bytes.extend_from_slice(&chunk[..read]);
    }
    (service, header, bytes)
}

/// Returns the loopback address the relay is passed connections at, and the port its admission
/// is answered on, as the edge's settings state them.
fn relay(sim: &Sim) -> (SocketAddr, u16) {
    let file = sim.directory().join("release/reverse-proxy/component.toml");
    let text = std::fs::read_to_string(file).expect("the edge's component.toml");
    let table: toml::Table = text.parse().expect("TOML");
    let settings = table["settings"].as_table().expect("its settings");
    let address = settings[reverse_proxy::RELAY_HTTPS]
        .as_str()
        .expect("an address");
    let access = settings[reverse_proxy::RELAY_ACCESS]
        .as_str()
        .expect("a port");
    (
        address.parse().expect("an address"),
        access.parse().expect("a port"),
    )
}

/// Asks the relay's admission at `port` whether it admits the endpoint `id`.
async fn admits(port: u16, id: &EndpointId) -> std::io::Result<(StatusCode, Bytes)> {
    let tcp = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
    let request = http::Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(http::header::HOST, "localhost")
        .header("x-iroh-endpoint-id", id.to_string())
        .body(Full::new(Bytes::new()))
        .expect("a request");
    let (status, _, body) = acme::exchange(tcp, request).await?;
    Ok((status, body))
}

#[tokio::test(start_paused = true)]
async fn a_name_the_declaration_does_not_state_is_refused_in_the_handshake() {
    let sim = Sim::builder(LOCKET)
        .release(&["reverse-proxy"])
        .start()
        .await;
    issued(&sim, HOSTNAME).await;
    let trusted = Arc::new(Trusted::new(&sim.acme().ca()));
    let port = sim.address(443).port();
    let refused = acme::tls(port, UNKNOWN, b"http/1.1", trusted).await;
    let error = refused.expect_err("the handshake is refused");
    let alert = error
        .get_ref()
        .and_then(|error| error.downcast_ref::<rustls::Error>());
    assert!(
        matches!(alert, Some(rustls::Error::AlertReceived(_))),
        "{error:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn port_80_redirects_to_https() {
    let sim = Sim::builder(LOCKET)
        .release(&["reverse-proxy"])
        .start()
        .await;
    let (status, headers, _) = sim
        .until(async || {
            let tcp = TcpStream::connect(sim.address(80)).await.ok()?;
            let request = http::Request::get("/a?b=c")
                .header(http::header::HOST, HOSTNAME)
                .body(Full::new(Bytes::new()))
                .expect("a request");
            acme::exchange(tcp, request).await.ok()
        })
        .await;
    assert_eq!(status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(headers[LOCATION], "https://example.org/a?b=c");
}

#[tokio::test(start_paused = true)]
async fn an_edge_restarted_serves_the_certificate_it_holds_and_orders_nothing() {
    let sim = Sim::builder(LOCKET)
        .release(&["reverse-proxy"])
        .start()
        .await;
    let chain = issued(&sim, HOSTNAME).await;
    sim.reboot(&CLOUD).await;
    sim.settled().await;
    let trusted = Arc::new(Trusted::new(&sim.acme().ca()));
    let presented = sim
        .until(async || {
            let tls = acme::tls(
                sim.address(443).port(),
                HOSTNAME,
                b"http/1.1",
                trusted.clone(),
            );
            Some(acme::presented(&tls.await.ok()?))
        })
        .await;
    assert_eq!(presented, acme::leaf(&chain));
    tokio::time::advance(QUIET).await;
    assert_eq!(sim.acme().issued(), [chain]);
}

#[tokio::test(start_paused = true)]
async fn a_connection_to_a_module_s_port_reaches_its_port_on_another_host_with_the_peer_s_address_both_ways_and_ends_when_either_side_ends()
 {
    let (listener, port) = software().await;
    let public = free();
    let sim = Sim::builder(LOCKET)
        .release(&["reverse-proxy"])
        .evaluate(&GUEST, move |guest| {
            guest
                .hostnames
                .insert(GIT.to_owned(), serving(public, port));
        })
        .start()
        .await;
    let mut client = sim
        .until(async || TcpStream::connect(sim.address(public)).await.ok())
        .await;
    client
        .write_all(b"from the client")
        .await
        .expect("the client writes");
    client.shutdown().await.expect("the client ends its side");
    let (mut service, (peer, reached, name), bytes) = proxied(&sim, &listener, 15).await;
    assert_eq!(bytes, b"from the client");
    assert_eq!(peer, client.local_addr().expect("the client's address"));
    assert_eq!(reached.port(), public);
    assert_eq!(name, GIT);
    let mut rest = Vec::new();
    within(&sim, service.read_to_end(&mut rest))
        .await
        .expect("the client's side ends at the software");
    assert!(rest.is_empty(), "{rest:?}");
    service
        .write_all(b"from the software")
        .await
        .expect("the software writes");
    service.shutdown().await.expect("the software closes");
    let mut returned = Vec::new();
    within(&sim, client.read_to_end(&mut returned))
        .await
        .expect("the client reads to the end");
    assert_eq!(returned, b"from the software");
}

#[tokio::test(start_paused = true)]
async fn two_names_on_one_port_are_told_apart_by_their_client_hello() {
    let ((here, here_port), (there, there_port)) = (software().await, software().await);
    let public = free();
    let sim = Sim::builder(LOCKET)
        .release(&["reverse-proxy"])
        .evaluate(&CLOUD, move |cloud| {
            cloud
                .hostnames
                .insert(MAIL.to_owned(), serving(public, here_port));
        })
        .evaluate(&GUEST, move |guest| {
            guest
                .hostnames
                .insert(GIT.to_owned(), serving(public, there_port));
        })
        .start()
        .await;
    for (name, listener) in [(MAIL, here), (GIT, there)] {
        let sent = [acme::client_hello(name), b"and the bytes after it".to_vec()].concat();
        let mut client = sim
            .until(async || TcpStream::connect(sim.address(public)).await.ok())
            .await;
        client.write_all(&sent).await.expect("the client writes");
        let (_, (_, reached, named), bytes) = proxied(&sim, &listener, sent.len()).await;
        assert_eq!((named.as_str(), reached.port()), (name, public));
        assert_eq!(bytes, sent, "the bytes are untouched");
    }
}

#[tokio::test(start_paused = true)]
#[ignore = "the simulation gives each host a credential with no relay, so the edge has no relay setting"]
async fn the_relay_admits_the_locket_and_each_host_of_the_declaration_and_no_other_endpoint() {
    let sim = Sim::builder(RELAYED)
        .release(&["reverse-proxy"])
        .start()
        .await;
    let (_, access) = relay(&sim);
    let locket = EndpointId::from(root(sim.seed()).child(&schema::test::LOCKET).id());
    let hosts = sim.declaration().hosts;
    let admitted = [
        locket,
        EndpointId::from(hosts[&CLOUD].id),
        EndpointId::from(hosts[&GUEST].id),
    ];
    for id in admitted {
        let answer = sim.until(async || admits(access, &id).await.ok()).await;
        assert_eq!(answer, (StatusCode::OK, Bytes::from_static(b"true")));
    }
    let other = EndpointId::from(root(!sim.seed()).child(&schema::test::LOCKET).id());
    let (status, _) = admits(access, &other).await.expect("the admission answers");
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test(start_paused = true)]
#[ignore = "the simulation gives each host a credential with no relay, so the edge has no relay setting"]
async fn the_relay_s_certificate_is_written_as_the_chain_the_edge_holds() {
    let sim = Sim::builder(RELAYED)
        .release(&["reverse-proxy"])
        .start()
        .await;
    let chain = issued(&sim, RELAY).await;
    let state = sim.directory().join("hosts/cloud/state/reverse-proxy");
    let written = sim
        .until(async || std::fs::read_to_string(state.join(reverse_proxy::RELAY_CHAIN)).ok())
        .await;
    assert_eq!(written, chain);
    assert!(state.join(reverse_proxy::RELAY_KEY).exists());
}

#[tokio::test(start_paused = true)]
#[ignore = "the simulation gives each host a credential with no relay, so the edge has no relay setting"]
async fn a_connection_for_the_relay_s_name_is_passed_to_the_relay_untouched() {
    let sim = Sim::builder(RELAYED)
        .release(&["reverse-proxy"])
        .start()
        .await;
    let (address, _) = relay(&sim);
    let relay = TcpListener::bind(address)
        .await
        .expect("the relay's listener");
    let sent = [
        acme::client_hello(RELAY),
        b"and the bytes after it".to_vec(),
    ]
    .concat();
    let mut client = sim
        .until(async || TcpStream::connect(sim.address(443)).await.ok())
        .await;
    client.write_all(&sent).await.expect("the client writes");
    let (mut relayed, _) = within(&sim, relay.accept())
        .await
        .expect("the relay accepts");
    let mut received = vec![0; sent.len()];
    within(&sim, relayed.read_exact(&mut received))
        .await
        .expect("the relay reads");
    assert_eq!(received, sent);
}
