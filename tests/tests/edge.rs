//! `reverse-proxy` on the test locket, each test named as the rule it states.
//!
//! `edge` runs `reverse-proxy`, and the example `site` at [`APP`], open to anyone, with `prover`,
//! which it imports. `west` runs [`SECOND`], a second edge, where a test places it: the same
//! component under another name, since two edges in one process cannot listen on the same ports.
//! `store` is the store host; `log`, `blob` and the test's own component run on all three. `edge`
//! and `west` are the declaration's edges. Each edge listens on free ports of loopback, as its
//! settings `https` and `http` state; a test that states a module's name places `reverse-proxy`
//! on the host that serves it too, and a listener of the test is the module's software. A
//! listener of the test stands in for the relay.
//!
//! The ACME directory is a stand-in the test locket's vendor answers ([`Directory`]): no
//! established crate serves ACME in process, and the stand-in is RFC 8555's resources for the
//! requests instant-acme sends, validates TLS-ALPN-01 against the edges' HTTPS ports as a CA
//! does, retrying for [`VALIDATING`], and issues from a CA of its own, which the test's clients
//! trust at the test locket's time. Each component is declared with the memory and grants its `component.toml` states; the
//! components are built first, by `nix/gate`, and read from `target/wasm32-wasip3/release`.

mod common;

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use common::acme::{
    ACME, Answer, Directory, First, Trusted, client_hello, exchange, leaf, presented, tls, url,
};
use common::{
    Probe, TEST, example, free, granted, once, place, requirements, source, until, wasm, within,
    worlds,
};
use http::header::{HOST, LOCATION};
use http::{Method, StatusCode};
use http_body_util::{BodyExt as _, Full};
use identity::EndpointId;
use kernel::test::{Builder, Locket};
use proxy_header::{ParseConfig, ProxyHeader};
use rustls::pki_types::CertificateDer;
use schema::Event as _;
use schema::blob::Object;
use schema::certificate::{self, Certificate};
use schema::declaration::{Setting, Signed, Sockets, Use, World};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use verify::{Proof, TRANSCRIPTS};

/// The host at the edge.
const EDGE: &str = "edge";

/// The host a second edge is declared on.
const WEST: &str = "west";

/// The store host.
const STORE: &str = "store";

/// The hosts.
const HOSTS: [&str; 3] = [EDGE, WEST, STORE];

/// The component under test, on [`EDGE`].
const PROXY: &str = "reverse-proxy";

/// The second edge: `reverse-proxy` under another name, on no host unless a test places it on
/// [`WEST`].
const SECOND: &str = "reverse-proxy-west";

/// The name `site` serves.
const APP: &str = "app.example.org";

/// A name a module serves.
const GIT: &str = "git.example.org";

/// Another name a module serves.
const MAIL: &str = "mail.example.org";

/// The name the locket's relay is served at.
const RELAY: &str = "relay.example.org";

/// A name the declaration does not state.
const UNKNOWN: &str = "unknown.example.org";

/// The length of the large response, in bytes: 50 MiB.
const LARGE: usize = 50 << 20;

/// Returns a `GET` of `path` at `name`, which carries its name in `Host`.
fn get(name: &str, path: &str) -> http::request::Builder {
    http::Request::builder()
        .method(Method::GET)
        .uri(path)
        .header(HOST, name)
}

/// The ports an edge listens on.
#[derive(Debug, Clone, Copy)]
struct Ports {
    https: u16,
    http: u16,
}

impl Ports {
    /// Returns two ports of loopback no socket holds now.
    fn free() -> Ports {
        Ports {
            https: free(),
            http: free(),
        }
    }

    /// Returns the settings of an edge on these ports that orders from the stand-in, passes the
    /// relay's name to `relay` and answers the relay's admission on `access`.
    fn settings(self, relay: u16, access: u16) -> BTreeMap<String, String> {
        BTreeMap::from([
            (reverse_proxy::ACME.to_owned(), url("directory")),
            (reverse_proxy::HTTPS.to_owned(), self.https.to_string()),
            (reverse_proxy::HTTP.to_owned(), self.http.to_string()),
            (
                reverse_proxy::RELAY_HTTPS.to_owned(),
                format!("127.0.0.1:{relay}"),
            ),
            (reverse_proxy::RELAY_ACCESS.to_owned(), access.to_string()),
        ])
    }
}

/// The stand-ins of what the edges reach, and where the tests reach the edges: the ACME
/// directory, the relay's listener, the port of the relay's admission, and the ports each edge
/// listens on.
struct StandIn {
    acme: Arc<Directory>,
    relay: TcpListener,
    access: u16,
    edge: Ports,
    west: Ports,
}

/// A test locket running the edge and `site`, and the stand-ins.
type Test = common::Test<StandIn>;

/// Returns the running locket, the first certificate the stand-in issues `first`, and `build`
/// applied to its builder.
async fn built(first: First, build: impl FnOnce(Builder) -> Builder) -> Test {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let (edge, west) = (Ports::free(), Ports::free());
    let relay = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a listener");
    let port = relay.local_addr().expect("a bound address").port();
    let access = free();
    let acme = Arc::new(Directory::new(first, vec![edge.https, west.https]));
    let answering = Arc::clone(&acme);
    let builder = Locket::builder()
        .seed(14)
        .host(EDGE)
        .host(WEST)
        .host(STORE)
        .stores(&[STORE])
        .edges(&[EDGE, WEST]);
    let mut builder = builder
        .native(&HOSTS, World::default(), |_, _| Probe)
        .edit(TEST, |test| {
            test.grants.topics = granted(&[
                (Signed::TOPIC, &[Use::Produce]),
                (Certificate::TOPIC, &[Use::Read]),
                (Proof::TOPIC, &[Use::Produce]),
                (TRANSCRIPTS, &[Use::Produce]),
            ]);
        })
        .vendor(ACME, move |request| {
            std::future::ready(Arc::clone(&answering).answer(&request))
        });
    for component in ["site", "prover"] {
        builder = place(builder, component, &example(component), &[EDGE], &[]);
    }
    builder = builder.edit("site", |site| site.names = vec![APP.into()]);
    for (name, hosts, ports) in [(PROXY, &[EDGE][..], edge), (SECOND, &[][..], west)] {
        let requirements = requirements(&source(PROXY));
        let settings = ports.settings(port, access);
        let grants = requirements
            .grants(&common::name(PROXY), &settings)
            .expect("the grants of `reverse-proxy`");
        builder = builder
            .component(name, wasm(PROXY), hosts)
            .edit(name, move |proxy| {
                proxy.memory = requirements.memory;
                proxy.grants = grants;
                proxy.grants.sockets = Sockets {
                    listen: vec![ports.https, ports.http],
                    loopback: vec![access],
                    connect: vec![format!("127.0.0.1:{port}")],
                    network: true,
                };
                proxy.grants.http = vec![ACME.into()];
                proxy.settings = settings
                    .into_iter()
                    .map(|(setting, value)| (setting, Setting::Value(value)))
                    .collect();
            });
    }
    let locket = build(builder).build().await;
    let stand_in = StandIn {
        acme,
        relay,
        access,
        edge,
        west,
    };
    let test = Test::new(locket, directory, stand_in);
    test.publish(&test.signed()).await;
    within(60, test.locket.running()).await;
    test
}

impl Test {
    /// Returns the newest event of the edge on `host`'s certificate of `name`.
    async fn certificate(&self, host: &str, name: &str) -> Option<Certificate> {
        let key = certificate::Key {
            host: host.parse().expect("a name"),
            name: name.into(),
        };
        let value = self.newest(&Certificate::TOPIC, &key.to_string()).await?;
        Some(schema::decode(&value).expect("a certificate"))
    }

    /// Returns the chain of the edge on `host`'s certificate of `name`, once one is issued and
    /// no order of it is in flight.
    async fn issued(&self, host: &str, name: &str) -> String {
        let issued = |certificate: &Option<Certificate>| {
            certificate
                .as_ref()
                .is_some_and(|held| held.chain.is_some() && held.challenge.is_none())
        };
        let certificate = once(|| self.certificate(host, name), issued).await;
        certificate
            .and_then(|held| held.chain)
            .expect("a chain is issued")
    }

    /// Waits until `component` runs on `host`, or no longer does, as `running` says.
    async fn runs(&self, component: &str, host: &str, running: bool) {
        let runs = || {
            let status = self.locket.host(host).status();
            let state = status.components.get(component);
            std::future::ready(state == Some(&schema::kernel::State::Running))
        };
        once(runs, |runs| *runs == running).await;
    }

    /// Hands every host a declaration that places `component` on `hosts`.
    async fn place(&mut self, component: &str, hosts: &[&str]) {
        let hosts: Vec<schema::Name> = hosts
            .iter()
            .map(|&host| host.parse().expect("a name"))
            .collect();
        self.declare(|declaration| {
            let placed = declaration
                .components
                .get_mut(component)
                .expect("a declared component");
            placed.hosts = hosts;
        });
        self.publish(&self.signed()).await;
    }

    /// Sends `request` over TLS to the HTTPS port of `port`, for the name its `Host` states,
    /// trusting the stand-in's CA; returns the response and the certificate presented.
    async fn send(
        &self,
        port: u16,
        request: http::request::Builder,
    ) -> io::Result<(Answer, CertificateDer<'static>)> {
        let request = request.body(Full::new(Bytes::new())).expect("a request");
        let name = request.headers()[HOST].to_str().expect("a name").to_owned();
        let trusted = Arc::new(Trusted::new(&self.stand_in.acme.ca()));
        let tls = tls(port, &name, b"http/1.1", trusted).await?;
        let presented = presented(&tls);
        Ok((exchange(tls, request).await?, presented))
    }

    /// Sends what `request` builds to the edge on [`EDGE`], again until a connection is served:
    /// until the edge listens and holds a certificate.
    async fn served(
        &self,
        request: impl Fn() -> http::request::Builder,
    ) -> (Answer, CertificateDer<'static>) {
        self.served_at(self.stand_in.edge.https, request).await
    }

    /// Sends what `request` builds to the HTTPS port `port`, again until a connection is
    /// served.
    async fn served_at(
        &self,
        port: u16,
        request: impl Fn() -> http::request::Builder,
    ) -> (Answer, CertificateDer<'static>) {
        until(|| self.send(port, request())).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_for_a_name_over_tls_reaches_the_component_the_name_belongs_to_and_its_answer_returns()
 {
    let test = built(First::Lasting, |builder| builder).await;
    let ((status, _, page), _) = test.served(|| get(APP, "/")).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&page);
    assert!(page.contains("<h1>Proofs</h1>"), "{page}");
}

#[tokio::test(flavor = "multi_thread")]
async fn each_of_two_edges_obtains_and_serves_its_own_certificate_for_one_name_and_an_edge_restarted_does_not_order_again()
 {
    let mut test = built(First::Lasting, |builder| {
        builder.edit(SECOND, |second| {
            second.hosts = vec![schema::Name::from_static(WEST)]
        })
    })
    .await;
    let (_, at_edge) = test.served(|| get(APP, "/")).await;
    let (_, at_west) = test
        .served_at(test.stand_in.west.https, || get(APP, "/"))
        .await;
    let (edge, west) = (test.issued(EDGE, APP).await, test.issued(WEST, APP).await);
    assert_eq!((at_edge, at_west), (leaf(&edge), leaf(&west)));
    assert_ne!(edge, west, "each edge's certificate is its own");
    assert_eq!(test.stand_in.acme.issued().len(), 2);
    test.place(PROXY, &[]).await;
    test.runs(PROXY, EDGE, false).await;
    test.place(PROXY, &[EDGE]).await;
    test.runs(PROXY, EDGE, true).await;
    let (_, restarted) = test.served(|| get(APP, "/")).await;
    assert_eq!(restarted, leaf(&edge));
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        test.stand_in.acme.issued().len(),
        2,
        "the restarted edge orders nothing"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edge_answers_the_challenge_of_another_edge_s_order() {
    let mut test = built(First::Lasting, |builder| {
        builder
            .edit(PROXY, |proxy| proxy.hosts = Vec::new())
            .edit(SECOND, |second| {
                second.hosts = vec![schema::Name::from_static(WEST)]
            })
    })
    .await;
    test.issued(WEST, APP).await;
    test.stand_in
        .acme
        .validate_at(vec![test.stand_in.west.https]);
    test.place(PROXY, &[EDGE]).await;
    let chain = test.issued(EDGE, APP).await;
    let (_, presented) = test.served(|| get(APP, "/")).await;
    assert_eq!(presented, leaf(&chain));
}

/// Returns a listener of loopback, as a module's software listens, and its port.
fn software() -> (TcpListener, u16) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a listener");
    listener
        .set_nonblocking(true)
        .expect("a non-blocking listener");
    let port = listener.local_addr().expect("a bound address").port();
    (listener, port)
}

/// Accepts a connection on `listener`, as the module's software does, and reads its PROXY header
/// and `length` bytes after it; returns the connection, the header's addresses and name, and the
/// bytes.
async fn proxied(
    listener: TcpListener,
    length: usize,
) -> (TcpStream, (SocketAddr, SocketAddr, String), Vec<u8>) {
    let listener = tokio::net::TcpListener::from_std(listener).expect("a listener of tokio");
    let (mut service, _) = within(60, listener.accept())
        .await
        .expect("the software accepts");
    let mut read = Vec::new();
    let mut chunk = [0; 4096];
    let (header, at) = loop {
        let length = within(60, service.read(&mut chunk))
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
        let read = within(60, service.read(&mut chunk))
            .await
            .expect("the software reads");
        assert_ne!(read, 0, "the connection ends early");
        bytes.extend_from_slice(&chunk[..read]);
    }
    (service, header, bytes)
}

/// Places `reverse-proxy` on the edge and on `hosts` beside it.
fn placed(builder: Builder, hosts: &[&str]) -> Builder {
    let hosts: Vec<schema::Name> = [EDGE]
        .iter()
        .chain(hosts)
        .map(|&host| host.parse().expect("a name"))
        .collect();
    builder.edit(PROXY, move |proxy| proxy.hosts = hosts)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_to_a_module_s_port_reaches_its_port_on_another_host_with_the_peer_s_address_both_ways_and_ends_when_either_side_ends()
 {
    let (listener, port) = software();
    let public = free();
    let test = built(First::Lasting, move |builder| {
        placed(builder.network(STORE, GIT, &[(public, port)]), &[STORE])
    })
    .await;
    let mut client = until(|| TcpStream::connect((Ipv4Addr::LOCALHOST, public))).await;
    client
        .write_all(b"from the client")
        .await
        .expect("the client writes");
    client.shutdown().await.expect("the client ends its side");
    let (mut service, (peer, reached, name), bytes) = proxied(listener, 15).await;
    assert_eq!(bytes, b"from the client");
    assert_eq!(peer, client.local_addr().expect("the client's address"));
    assert_eq!(reached.port(), public);
    assert_eq!(name, GIT);
    let mut rest = Vec::new();
    within(60, service.read_to_end(&mut rest))
        .await
        .expect("the client's side ends at the software");
    assert!(rest.is_empty(), "{rest:?}");
    service
        .write_all(b"from the software")
        .await
        .expect("the software writes");
    service.shutdown().await.expect("the software closes");
    let mut returned = Vec::new();
    within(60, client.read_to_end(&mut returned))
        .await
        .expect("the client reads to the end");
    assert_eq!(returned, b"from the software");
    drop(test);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_names_on_one_port_are_told_apart_by_their_client_hello() {
    let ((here, here_port), (there, there_port)) = (software(), software());
    let public = free();
    let test = built(First::Lasting, move |builder| {
        let builder = builder.network(EDGE, MAIL, &[(public, here_port)]).network(
            STORE,
            GIT,
            &[(public, there_port)],
        );
        placed(builder, &[STORE])
    })
    .await;
    for (name, listener) in [(MAIL, here), (GIT, there)] {
        let sent = [client_hello(name), b"and the bytes after it".to_vec()].concat();
        let mut client = until(|| TcpStream::connect((Ipv4Addr::LOCALHOST, public))).await;
        client.write_all(&sent).await.expect("the client writes");
        let (_, (_, reached, named), bytes) = proxied(listener, sent.len()).await;
        assert_eq!((named.as_str(), reached.port()), (name, public));
        assert_eq!(bytes, sent, "the bytes are untouched");
    }
    drop(test);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_admits_a_connect_from_the_edge_s_reverse_proxy_alone() {
    let (listener, port) = software();
    let public = free();
    let test = built(First::Lasting, move |builder| {
        let builder = builder
            .network(STORE, GIT, &[(public, port)])
            .edit(TEST, |test| {
                test.world
                    .imports
                    .push(schema::interface::HTTP_HANDLER.into());
            });
        placed(builder, &[STORE])
    })
    .await;
    let body = http_body_util::Empty::<Bytes>::new()
        .map_err(|never| match never {})
        .boxed_unsync();
    let request = http::Request::builder()
        .method(Method::CONNECT)
        .uri(format!("https://{GIT}:{public}/"))
        .header(
            http::header::FORWARDED,
            "for=\"192.0.2.7:1\";by=\"127.0.0.1:2\"",
        )
        .body(body)
        .expect("a request");
    let sender = common::name(TEST);
    let response = within(60, test.locket.http_from(EDGE, &sender, request)).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let listener = tokio::net::TcpListener::from_std(listener).expect("a listener of tokio");
    let accepted = tokio::time::timeout(Duration::from_secs(2), listener.accept()).await;
    assert!(accepted.is_err(), "the software is reached: {accepted:?}");
}

/// Asks the relay's admission of the edge at `port` whether it admits the endpoint `id`.
async fn admits(port: u16, id: &str) -> io::Result<(StatusCode, Bytes)> {
    let tcp = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
    let request = http::Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(HOST, "localhost")
        .header("x-iroh-endpoint-id", id)
        .body(Full::new(Bytes::new()))
        .expect("a request");
    let (status, _, body) = exchange(tcp, request).await?;
    Ok((status, body))
}

#[tokio::test(flavor = "multi_thread")]
async fn the_relay_admits_a_host_of_the_declaration_and_the_locket_and_its_certificate_is_written_and_replaced()
 {
    let test = built(First::Ending, |builder| builder.relay(RELAY)).await;
    let declaration = test.locket.declaration().clone();
    let locket = test.locket.root().child(&declaration.locket).id();
    let host = |name: &str| EndpointId::from(declaration.hosts[name].id).to_string();
    let access = test.stand_in.access;
    let store = host(STORE);
    let admitted = until(|| admits(access, &store)).await;
    assert_eq!(admitted, (StatusCode::OK, Bytes::from_static(b"true")));
    let admitted = admits(access, &EndpointId::from(locket).to_string()).await;
    assert_eq!(
        admitted.expect("the admission answers"),
        (StatusCode::OK, Bytes::from_static(b"true"))
    );
    let other = test.locket.root().child(&common::name("elsewhere")).id();
    let refused = admits(access, &EndpointId::from(other).to_string()).await;
    let (status, _) = refused.expect("the admission answers");
    assert_eq!(status, StatusCode::FORBIDDEN);
    let directory = test.locket.directories(EDGE).state.join(PROXY);
    let written = || {
        let chain = std::fs::read_to_string(directory.join(reverse_proxy::RELAY_CHAIN)).ok();
        std::future::ready(chain)
    };
    let first = once(written, |chain| chain.is_some()).await;
    let key = directory.join(reverse_proxy::RELAY_KEY);
    assert!(key.exists(), "the key is written");
    let replaced = once(written, |chain| chain.is_some() && *chain != first).await;
    assert_eq!(replaced, Some(test.issued(EDGE, RELAY).await));
    let sent = [client_hello(RELAY), b"and the bytes after it".to_vec()].concat();
    let mut client =
        until(|| TcpStream::connect((Ipv4Addr::LOCALHOST, test.stand_in.edge.https))).await;
    client.write_all(&sent).await.expect("the client writes");
    test.stand_in
        .relay
        .set_nonblocking(true)
        .expect("a non-blocking listener");
    let relay = test
        .stand_in
        .relay
        .try_clone()
        .expect("the listener is shared");
    let relay = tokio::net::TcpListener::from_std(relay).expect("a listener of tokio");
    let (mut relayed, _) = within(60, relay.accept()).await.expect("the relay accepts");
    let mut received = vec![0; sent.len()];
    within(60, relayed.read_exact(&mut received))
        .await
        .expect("the relay reads");
    assert_eq!(received, sent, "the relay's bytes are untouched");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_the_declaration_does_not_state_is_refused_in_the_handshake() {
    let test = built(First::Lasting, |builder| builder).await;
    test.served(|| get(APP, "/")).await;
    let trusted = Arc::new(Trusted::new(&test.stand_in.acme.ca()));
    let refused = tls(test.stand_in.edge.https, UNKNOWN, b"http/1.1", trusted).await;
    let error = refused.expect_err("the handshake is refused");
    let tls = error
        .get_ref()
        .and_then(|error| error.downcast_ref::<rustls::Error>());
    assert!(
        matches!(tls, Some(rustls::Error::AlertReceived(_))),
        "{error:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn port_80_redirects_to_https() {
    let test = built(First::Lasting, |builder| builder).await;
    let plain = || async {
        let tcp = TcpStream::connect((Ipv4Addr::LOCALHOST, test.stand_in.edge.http)).await?;
        let request = get(APP, "/a?b=c")
            .body(Full::new(Bytes::new()))
            .expect("a request");
        exchange(tcp, request).await
    };
    let (status, headers, _) = until(plain).await;
    assert_eq!(status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(headers[LOCATION], "https://app.example.org/a?b=c");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_response_s_stream_of_50_mib_passes_through_the_proxy_bounded_to_its_memory() {
    const MEMORY: u64 = 32 << 20;
    let test = built(First::Lasting, |builder| {
        builder.edit(PROXY, |proxy| proxy.memory = MEMORY)
    })
    .await;
    let bytes: Vec<u8> = (0..LARGE).map(|index| (index % 251) as u8).collect();
    let added = test.locket.blob(EDGE).add(bytes.clone()).await;
    let object = Object {
        hash: added.expect("the store adds"),
        size: LARGE as u64,
    };
    test.put(&TRANSCRIPTS, "large.bin", Some(schema::encode(&object)))
        .await;
    let proof = Proof {
        workload: "large".into(),
        steps: 1,
        transcript: "large.bin".into(),
    };
    test.put(&Proof::TOPIC, "large", Some(schema::encode(&proof)))
        .await;
    let ((status, _, body), _) = test.served(|| get(APP, "/transcript/large")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(LARGE as u64 > MEMORY);
    assert_eq!(body.len(), LARGE);
    assert!(body == bytes, "the body is the object's bytes");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_close_to_its_end_is_replaced_and_connections_are_served_throughout() {
    let test = built(First::Ending, |builder| builder).await;
    let ((status, ..), mut presented) = test.served(|| get(APP, "/")).await;
    assert_eq!(status, StatusCode::OK);
    let mut seen = vec![presented.clone()];
    let replaced = |issued: &Vec<String>| issued.len() == 2;
    let issued = once(|| std::future::ready(test.stand_in.acme.issued()), replaced).await;
    let (ending, lasting) = (leaf(&issued[0]), leaf(&issued[1]));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while presented != lasting {
        assert!(
            tokio::time::Instant::now() < deadline,
            "never served: {seen:?}"
        );
        let ((status, ..), next) = test
            .send(test.stand_in.edge.https, get(APP, "/"))
            .await
            .expect("served");
        assert_eq!(status, StatusCode::OK);
        presented = next;
        seen.push(presented.clone());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        seen.iter().all(|seen| *seen == ending || *seen == lasting),
        "{seen:?}"
    );
    assert_eq!(test.issued(EDGE, APP).await, issued[1]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_built_component_imports_and_exports_exactly_what_its_world_wit_states() {
    worlds(&[(PROXY, source(PROXY))]).await;
}
