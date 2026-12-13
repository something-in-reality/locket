//! The edge: `reverse-proxy` terminates TLS for an app's hostname with a certificate it orders
//! from ACME, with at most one order per name pending across all edges. It redirects HTTP to
//! HTTPS, forwards a module's hostname to the module's port behind a PROXY header built only
//! from the connection, and passes the relay's hostname to the relay.

use std::assert_matches;
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use http::header::{FORWARDED, HOST, LOCATION};
use http::{Method, Request, StatusCode};
use identity::EndpointId;
use manifest::HostnameOption;
use proxy_header::{ProxiedAddress, ProxyHeader, Tlv};
use schema::certificate::{Certificate, Key, Order, OrderStage};
use schema::declaration::Setting;
use schema::kernel::Diagnostic;
use schema::log::{Item, Start};
use schema::test::{CLOUD, GUEST, HOSTNAME};
use schema::{Event as _, Hostname, Name};
use tests::acme::{self, First};
use tests::{Exit, LOCKET, Sim, Tcp, Verb, each_seed};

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

/// The relay's hostname, as configured in [`RELAYED`].
const RELAY: Hostname = Hostname::from_static("relay.example.org");

/// The canonical locket with `guest` as a second edge.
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

/// A module's hostname, as `mail/server` declares it.
const MAIL: &str = "mail.example.org";

/// A second hostname of the module, on the public port of [`MAIL`].
const IMAP: &str = "imap.example.org";

/// The header in which the relay names the endpoint it asks to admit.
const ENDPOINT_ID: &str = "x-iroh-endpoint-id";

/// Returns `locket deploy --yes`.
fn deploy() -> Verb {
    Verb::Deploy {
        locket: None,
        yes: true,
    }
}

/// Starts the locket `locket` with each entry of `modules` declared by the modules of its host.
/// Each entry is the host, the hostname, its public port, and the port on the host it forwards
/// to.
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

/// The key of the certificate of [`HOSTNAME`] on `cloud`.
const CLOUDS: Key = Key {
    host: CLOUD,
    name: HOSTNAME,
};

/// Returns the edge's TLS connection for [`HOSTNAME`], once it presents a certificate issued by
/// the ACME directory's CA.
async fn terminated(sim: &Sim) -> Tcp {
    let tls = async || sim.tcp(443).await.tls(HOSTNAME.as_str()).await.ok();
    sim.until(tls).await
}

/// Returns the newest certificate of `key`, once one is published.
async fn certified(sim: &Sim, key: &Key) -> Certificate {
    sim.until(async || sim.table::<Certificate>().await.remove(key))
        .await
}

/// Returns the PROXY header that a module's service on `public` reads for the connection
/// `client` to the name `name`, followed by `bytes`.
fn proxied(client: &Tcp, name: &str, bytes: &[u8]) -> Vec<u8> {
    let address = ProxiedAddress::stream(client.local_addr(), client.peer_addr());
    let mut sent = Vec::new();
    let header = ProxyHeader::with_tlvs(Some(address), [Tlv::Authority(name.into())]);
    header.encode_v2(&mut sent).expect("a header");
    sent.extend_from_slice(bytes);
    sent
}

#[test]
fn an_apps_hostname_is_served_over_https() {
    each_seed(async || {
        let sim = edge(LOCKET, &[]).await;
        let tls = terminated(&sim).await;
        let issued = acme::leaf(&sim.acme().issued()[0]);
        assert_eq!(tls.presented(), Some(&issued));
        let request = Request::get(format!("https://{HOSTNAME}/")).body(Bytes::new());
        let response = sim.https(request.expect("a request")).await;
        assert_eq!(response.status(), StatusCode::OK);
    });
}

#[test]
fn a_certificate_is_published_per_edge_and_name() {
    each_seed(async || {
        let sim = edge(LOCKET, &[]).await;
        let certificate = certified(&sim, &CLOUDS).await;
        assert_eq!(
            sim.table::<Certificate>().await,
            BTreeMap::from([(CLOUDS, certificate)])
        );
    });
}

#[test]
fn a_certificate_is_ordered_once() {
    each_seed(async || {
        let sim = edge(LOCKET, &[]).await;
        let chain = certified(&sim, &CLOUDS).await.chain;
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(sim.acme().issued(), [chain]);
    });
}

#[test]
fn a_certificate_with_a_third_left_is_ordered_again() {
    each_seed(async || {
        let sim = Sim::builder(LOCKET).acme(First::Ending).start().await;
        let renewed = async || {
            let tls = sim.tcp(443).await.tls(HOSTNAME.as_str()).await.ok()?;
            let issued = sim.acme().issued();
            let presented = tls.presented()?;
            (issued.len() == 2 && *presented == acme::leaf(&issued[1])).then_some(())
        };
        sim.until(renewed).await;
    });
}

#[test]
fn an_order_serves_the_chain_it_replaces() {
    each_seed(async || {
        let sim = Sim::builder(LOCKET)
            .acme(First::Ending)
            .undeclared()
            .start()
            .await;
        sim.acme().hold();
        assert_matches!(sim.run(deploy()).await.exit, Ok(Exit::Converged));
        let first = sim.until(async || challenged(&sim).await).await;
        sim.acme().release();
        sim.acme().hold();
        let ordering = async || {
            let certificate = sim.table::<Certificate>().await.remove(&CLOUDS)?;
            let next = challenged(&sim).await.filter(|next| *next != first);
            next.map(|_| certificate.chain)
        };
        let replaced = sim.until(ordering).await;
        assert_eq!(sim.acme().issued(), std::slice::from_ref(&replaced));
        let tls = sim.tcp(443).await.tls(HOSTNAME.as_str()).await;
        let tls = tls.expect("the edge answers TLS");
        assert_eq!(tls.presented(), Some(&acme::leaf(&replaced)));
    });
}

#[test]
fn http_redirects_to_https() {
    each_seed(async || {
        let sim = edge(LOCKET, &[]).await;
        let request = Request::get("/a?b")
            .header(HOST, HOSTNAME.as_str())
            .body(Bytes::new());
        let response = sim.tcp(80).await.request(request.expect("a request")).await;
        assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(response.headers()[LOCATION], "https://example.org/a?b");
    });
}

#[test]
fn a_modules_hostname_is_forwarded_behind_a_proxy_header() {
    each_seed(async || {
        let [public, port, ..] = tests::ports();
        let sim = edge(LOCKET, &[(CLOUD, MAIL, public, port)]).await;
        let (mut backend, mut client) = tokio::join!(sim.backend(port), sim.tcp(public));
        client.write(b"EHLO").await;
        let sent = proxied(&client, MAIL, b"EHLO");
        assert_eq!(backend.read(sent.len()).await, sent);
    });
}

#[test]
fn names_sharing_a_port_are_forwarded_by_their_client_hello() {
    each_seed(async || {
        let [public, port, other, _] = tests::ports();
        let modules = [(CLOUD, MAIL, public, other), (CLOUD, IMAP, public, port)];
        let sim = edge(LOCKET, &modules).await;
        let hello = acme::client_hello(IMAP);
        let connected = async {
            let mut client = sim.tcp(public).await;
            client.write(&hello).await;
            client
        };
        let (mut backend, client) = tokio::join!(sim.backend(port), connected);
        let sent = proxied(&client, IMAP, &hello);
        assert_eq!(backend.read(sent.len()).await, sent);
    });
}

#[test]
fn a_modules_hostname_on_another_host_is_carried_by_connect() {
    each_seed(async || {
        let [public, port, ..] = tests::ports();
        let sim = edge(LOCKET, &[(GUEST, MAIL, public, port)]).await;
        let (mut backend, mut client) = tokio::join!(sim.backend(port), sim.tcp(public));
        client.write(b"EHLO").await;
        let sent = proxied(&client, MAIL, b"EHLO");
        assert_eq!(backend.read(sent.len()).await, sent);
    });
}

/// Connects to `public`, the public port of a module's hostname whose port does not listen.
/// Once the log contains the diagnostic for that connection, returns each line `reverse-proxy`
/// wrote to standard error up to and including it.
async fn diagnosed(sim: &Sim, public: u16) -> Vec<String> {
    let _client = sim.tcp(public).await;
    let failed = format!("connection on port {public} failed");
    sim.until(async || {
        let records = sim.records(&Diagnostic::TOPIC).await.into_iter();
        let decoded = records.map(|record| record.decode::<Diagnostic>().expect("a diagnostic"));
        let lines = decoded.filter_map(|record| record.value);
        let lines = lines.filter(|diagnostic| diagnostic.component == REVERSE_PROXY);
        let lines: Vec<String> = lines.map(|diagnostic| diagnostic.line).collect();
        lines
            .iter()
            .any(|line| line.starts_with(&failed))
            .then_some(lines)
    })
    .await
}

#[test]
fn a_modules_port_that_does_not_listen_writes_a_diagnostic() {
    each_seed(async || {
        let [public, port, ..] = tests::ports();
        let sim = edge(LOCKET, &[(CLOUD, MAIL, public, port)]).await;
        let lines = diagnosed(&sim, public).await;
        assert_eq!(lines.len(), 1, "{lines:?}");
    });
}

#[test]
fn a_client_that_closes_without_a_byte_writes_no_diagnostic() {
    each_seed(async || {
        let [public, port, ..] = tests::ports();
        let sim = edge(LOCKET, &[(CLOUD, MAIL, public, port)]).await;
        drop(sim.tcp(443).await);
        let lines = diagnosed(&sim, public).await;
        assert_eq!(lines.len(), 1, "{lines:?}");
    });
}

#[test]
fn a_client_that_sends_no_client_hello_writes_no_diagnostic() {
    each_seed(async || {
        let [public, port, ..] = tests::ports();
        let sim = edge(LOCKET, &[(CLOUD, MAIL, public, port)]).await;
        let mut client = sim.tcp(443).await;
        client
            .write(b"GET / HTTP/1.1\r\nHost: example.org\r\n\r\n")
            .await;
        drop(client);
        let lines = diagnosed(&sim, public).await;
        assert_eq!(lines.len(), 1, "{lines:?}");
    });
}

#[test]
fn a_validation_that_closes_after_its_handshake_writes_no_diagnostic() {
    each_seed(async || {
        let [public, port, ..] = tests::ports();
        let sim = edge(LOCKET, &[(CLOUD, MAIL, public, port)]).await;
        certified(&sim, &CLOUDS).await;
        let lines = diagnosed(&sim, public).await;
        assert_eq!(lines.len(), 1, "{lines:?}");
    });
}

/// Returns the value of the `reverse-proxy` setting `setting` in the running declaration.
fn setting(sim: &Sim, setting: &str) -> String {
    let declaration = sim.declaration();
    let settings = &declaration.components[&REVERSE_PROXY].settings;
    let Setting::Value(value) = &settings[setting] else {
        panic!("`{setting}` is a value");
    };
    value.clone()
}

#[test]
fn the_relays_hostname_reaches_the_relay() {
    each_seed(async || {
        let sim = edge(RELAYED, &[]).await;
        let key = Key {
            host: CLOUD,
            name: RELAY,
        };
        certified(&sim, &key).await;
        let relay: SocketAddr = setting(&sim, "relay-https").parse().expect("an address");
        let hello = acme::client_hello(RELAY.as_str());
        let client = async {
            let mut client = sim.tcp(443).await;
            client.write(&hello).await;
            client
        };
        let (mut passed, _client) = tokio::join!(sim.backend(relay.port()), client);
        assert_eq!(passed.read(hello.len()).await, hello);
    });
}

#[test]
fn the_relay_admits_the_locket_and_each_declared_host() {
    each_seed(async || {
        let sim = edge(RELAYED, &[]).await;
        let key = Key {
            host: CLOUD,
            name: RELAY,
        };
        certified(&sim, &key).await;
        let access: u16 = setting(&sim, "relay-access").parse().expect("a port");
        let locket = |seed| schema::test::root(seed).child(&schema::test::LOCKET).id();
        let declaration = sim.declaration();
        let hosts = declaration
            .hosts
            .values()
            .map(|host| EndpointId::from(host.id));
        let ids = hosts.chain([locket(sim.seed()).into(), locket(!sim.seed()).into()]);
        let mut answered = Vec::new();
        for id in ids {
            let request = Request::post("/").header(ENDPOINT_ID, id.to_string());
            let request = request.body(Bytes::new()).expect("a request");
            answered.push(sim.tcp(access).await.request(request).await.status());
        }
        let ok = StatusCode::OK;
        assert_eq!(answered, [ok, ok, ok, ok, StatusCode::FORBIDDEN]);
    });
}

/// Returns the challenge digest of the pending order for [`HOSTNAME`], if there is one.
async fn challenged(sim: &Sim) -> Option<[u8; 32]> {
    match sim.table::<Order>().await.remove(&HOSTNAME)?.stage {
        OrderStage::Challenged { digest } => Some(digest),
        OrderStage::Ordering | OrderStage::Done(_) => None,
    }
}

#[test]
fn a_second_edge_does_not_order_a_name_in_flight() {
    each_seed(async || {
        let sim = Sim::builder(EDGES).undeclared().start().await;
        sim.acme().hold();
        assert_matches!(sim.run(deploy()).await.exit, Ok(Exit::Converged));
        let orders = sim.operator().log().topic::<Order>();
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
    });
}

/// Returns a client's `CONNECT` request for `name:port`, with `forwarded` as its `Forwarded`
/// header.
fn connect(name: &str, port: u16, forwarded: &str) -> Request<Bytes> {
    let request = Request::builder()
        .method(Method::CONNECT)
        .uri(format!("{name}:{port}"))
        .header(FORWARDED, forwarded)
        .body(Bytes::new());
    request.expect("a request")
}

/// A `Forwarded` header in which a client claims addresses that are not its own.
const FORGED: &str = "for=\"192.0.2.1:1\";by=\"192.0.2.2:2\"";

#[test]
fn a_clients_connect_is_refused() {
    each_seed(async || {
        let [public, port, ..] = tests::ports();
        let sim = edge(LOCKET, &[(CLOUD, MAIL, public, port)]).await;
        let tls = terminated(&sim).await;
        let response = tls.request(connect(MAIL, public, FORGED)).await;
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        let request = Request::get("/").header(HOST, MAIL).body(Bytes::new());
        let tls = terminated(&sim).await;
        let response = tls.request(request.expect("a request")).await;
        assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST);
    });
}

#[test]
fn a_clients_forwarded_header_does_not_reach_a_modules_proxy_header() {
    each_seed(async || {
        let [public, port, ..] = tests::ports();
        let sim = edge(LOCKET, &[(GUEST, MAIL, public, port)]).await;
        let tls = terminated(&sim).await;
        let refused = tls.request(connect(MAIL, public, FORGED)).await;
        assert_eq!(refused.status(), StatusCode::METHOD_NOT_ALLOWED);
        let clients = async {
            let mut client = sim.tcp(public).await;
            client.write(b"EHLO").await;
            client
        };
        let (mut backend, client) = tokio::join!(sim.backend(port), clients);
        let sent = proxied(&client, MAIL, b"EHLO");
        assert_eq!(backend.read(sent.len()).await, sent);
    });
}
