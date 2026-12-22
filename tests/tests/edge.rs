//! The edge: the locket's one door to the internet, in both directions. `edge` ends TLS for an
//! app's hostname with a certificate it orders over ACME, redirects HTTP to HTTPS,
//! carries a module's hostname to the module's port behind a PROXY header, on its own host or on
//! another, writes a module's certificate to files on the module's host, answers the relay's
//! access check, and lets each unit of a host's software that its host lists reach the
//! destinations listed for it through its proxy.

use std::assert_matches;
use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use base64::Engine as _;
use bytes::Bytes;
use http::header::{HOST, LOCATION};
use http::{Method, Request, StatusCode};
use identity::EndpointId;
use manifest::Locket;
use proxy_header::{ParseConfig, ProxyHeader};
use schema::certificate::Certificate;
use schema::declaration::{Forward, Tls};
use schema::edge::Destination;
use schema::test::{CLOUD, GUEST, HOSTNAME, SITE};
use schema::{Hostname, Name};
use tests::acme::First;
use tests::{Sim, Tcp, client_hello, each_seed, installed, leaf, locket};

/// A module's hostname.
const MAIL: Hostname = Hostname::from_static("mail.example.org");

/// A second hostname of the module, on one of [`MAIL`]'s public ports.
const IMAP: Hostname = Hostname::from_static("imap.example.org");

/// The port of each host's loopback address on which the edge answers the relay's access check,
/// its setting `relay-access`.
const RELAY_ACCESS: u16 = 7841;

/// The port of each host's loopback address of the proxy for host software, the edge's setting
/// `proxy`.
const PROXY: u16 = 7840;

/// The most connections from the internet that the edge serves at once.
const MOST: usize = 1024;

/// A module's hostname, served by `host` on `public`, forwarded to `port` with `tls`, behind a
/// PROXY header if `proxy`.
struct Served {
    host: Name,
    name: Hostname,
    public: u16,
    port: u16,
    tls: Tls,
    proxy: bool,
}

/// Returns a module's hostname served by `host` on `public`, forwarded to `port` with `tls`
/// behind a PROXY header.
fn served(host: Name, name: Hostname, public: u16, port: u16, tls: Tls) -> Served {
    Served {
        host,
        name,
        public,
        port,
        tls,
        proxy: true,
    }
}

/// Starts `locket` with each of `modules` served by the modules of its host.
async fn serving(locket: Locket, modules: Vec<Served>) -> Sim {
    let mut builder = Sim::builder(locket);
    for served in modules {
        let host = served.host.clone();
        builder = builder.evaluate(&host, move |evaluation| {
            let forward = Forward {
                port: served.port,
                tls: served.tls,
                proxy: served.proxy,
            };
            let ports = evaluation.serve.entry(served.name).or_default();
            ports.insert(served.public, forward);
        });
    }
    builder.start().await
}

/// Returns the newest certificate of `name`, once one is published.
async fn certified(sim: &Sim, name: &Hostname) -> Certificate {
    sim.until(async || sim.table::<Certificate>().await.remove(name))
        .await
}

/// Reads the PROXY header a module's service reads first from `backend`, and returns it.
async fn header(backend: &mut Tcp) -> ProxyHeader<'static> {
    let mut read = backend.read(16).await;
    let length = usize::from(u16::from_be_bytes([read[14], read[15]]));
    read.extend(backend.read(length).await);
    let (header, used) = ProxyHeader::parse(&read, ParseConfig::default()).expect("a PROXY header");
    assert_eq!(used, read.len());
    header.into_owned()
}

/// The path and query that a test asks an app for, which the guest `web` answers with.
const ASKED: &str = "/a/b?c=d";

/// Asserts that `header` carries the addresses of `client`'s connection.
fn carries(header: &ProxyHeader<'_>, client: &Tcp) {
    let address = header.proxied_address().expect("the client's addresses");
    let canonical =
        |address: SocketAddr| SocketAddr::new(address.ip().to_canonical(), address.port());
    assert_eq!(canonical(address.source), canonical(client.local_addr()));
    assert_eq!(
        canonical(address.destination),
        canonical(client.peer_addr())
    );
}

#[test]
fn an_apps_hostname_is_served_over_https() {
    each_seed(async || {
        let sim = Sim::new(installed()).await;
        let request = Request::get(format!("https://{HOSTNAME}{ASKED}")).body(Bytes::new());
        let response = sim.https(request.expect("a request")).await;
        let answered = (response.status(), &response.body()[..]);
        assert_eq!(answered, (StatusCode::OK, ASKED.as_bytes()));
        let certificate = certified(&sim, &HOSTNAME).await;
        let tls = sim.tcp(&HOSTNAME, 443).await.tls(HOSTNAME.as_str()).await;
        let presented = tls.expect("the edge answers TLS").presented().cloned();
        assert_eq!(presented, Some(leaf(&certificate.chain)));
    });
}

#[test]
fn an_app_on_a_host_that_is_no_edge_is_served_through_an_edge() {
    each_seed(async || {
        let mut locket = installed();
        locket.apps.get_mut(&SITE).expect("the site").host = GUEST;
        let sim = Sim::new(locket).await;
        let request = Request::get(format!("https://{HOSTNAME}{ASKED}")).body(Bytes::new());
        let response = sim.https(request.expect("a request")).await;
        let answered = (response.status(), &response.body()[..]);
        assert_eq!(answered, (StatusCode::OK, ASKED.as_bytes()));
    });
}

#[test]
fn a_certificate_is_ordered_once_per_name_by_the_edge() {
    each_seed(async || {
        let sim = Sim::new(installed()).await;
        let certificate = certified(&sim, &HOSTNAME).await;
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert_eq!(
            sim.acme().issued(),
            std::slice::from_ref(&certificate.chain)
        );
        let records = sim.records(&<Certificate as schema::Event>::TOPIC).await;
        let authors: Vec<String> = records.iter().map(|record| record.by.to_string()).collect();
        assert_eq!(authors, ["component:edge@cloud"]);
    });
}

#[test]
fn a_name_whose_records_a_deploy_writes_late_is_ordered_once_it_resolves_and_no_order_fails() {
    each_seed(async || {
        // The canonical locket's edge is a machine the deploy creates, so its zone is late: the
        // deploy writes its records once the hosts have the declaration.
        let sim = Sim::new(locket()).await;
        certified(&sim, &HOSTNAME).await;
        let lines = sim.lines().into_iter().map(|line| line.line);
        let failed: Vec<String> = lines
            .filter(|line| line.starts_with("failed to order"))
            .collect();
        assert_eq!(failed, Vec::<String>::new());
    });
}

#[test]
fn a_certificate_with_a_third_left_is_ordered_again() {
    each_seed(async || {
        let sim = Sim::builder(installed()).acme(First::Ending).start().await;
        let renewed = async || {
            let tls = sim
                .tcp(&HOSTNAME, 443)
                .await
                .tls(HOSTNAME.as_str())
                .await
                .ok()?;
            let issued = sim.acme().issued();
            let presented = tls.presented()?;
            (issued.len() == 2 && *presented == leaf(&issued[1])).then_some(())
        };
        sim.until(renewed).await;
    });
}

#[test]
fn http_redirects_a_served_name_to_https() {
    each_seed(async || {
        let sim = Sim::new(installed()).await;
        let request = Request::get("/a?b")
            .header(HOST, HOSTNAME.as_str())
            .body(Bytes::new());
        let response = sim
            .tcp(&HOSTNAME, 80)
            .await
            .request(request.expect("a request"))
            .await;
        assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(response.headers()[LOCATION], "https://example.org/a?b");
        let other = Request::get("/")
            .header(HOST, "other.example.org")
            .body(Bytes::new());
        let response = sim
            .tcp(&HOSTNAME, 80)
            .await
            .request(other.expect("a request"))
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    });
}

#[test]
fn a_raw_port_is_carried_to_its_hosts_port_behind_a_proxy_header() {
    each_seed(async || {
        let modules = vec![served(CLOUD, MAIL, 25, 10025, Tls::Raw)];
        let sim = serving(installed(), modules).await;
        let (mut backend, mut client) = {
            let (cloud, mail) = (CLOUD, MAIL);
            tokio::join!(sim.backend(&cloud, 10025), sim.tcp(&mail, 25))
        };
        client.write(b"EHLO").await;
        let header = header(&mut backend).await;
        carries(&header, &client);
        assert_eq!(header.authority(), None);
        assert_eq!(backend.read(4).await, b"EHLO");
    });
}

#[test]
fn the_edge_serves_its_ports_while_the_database_on_its_host_does_not_open() {
    each_seed(async || {
        let modules = vec![served(CLOUD, MAIL, 25, 10025, Tls::Raw)];
        let sim = serving(installed(), modules).await;
        for name in [HOSTNAME, MAIL] {
            certified(&sim, &name).await;
        }
        let issued = sim.acme().issued().len();
        let cloud = sim.host(&CLOUD);
        cloud.stop().await;
        // The file of the events is a directory, so the database cannot open it.
        let events = cloud.directories().state.join("database/events");
        std::fs::remove_file(&events).expect("the events are removed");
        std::fs::create_dir(&events).expect("a directory is in their place");
        cloud.start().await;
        let (mut backend, mut client) = {
            let (cloud, mail) = (CLOUD, MAIL);
            tokio::join!(sim.backend(&cloud, 10025), sim.tcp(&mail, 25))
        };
        client.write(b"EHLO").await;
        carries(&header(&mut backend).await, &client);
        // Nor does it order a name again, whose certificate the database may hold.
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert_eq!(sim.acme().issued().len(), issued);
        assert!(events.is_dir());
    });
}

#[test]
fn a_modules_hostname_on_another_host_is_carried_there() {
    each_seed(async || {
        let modules = vec![served(GUEST, MAIL, 25, 10025, Tls::Raw)];
        let sim = serving(installed(), modules).await;
        let (mut backend, mut client) = {
            let (guest, mail) = (GUEST, MAIL);
            tokio::join!(sim.backend(&guest, 10025), sim.tcp(&mail, 25))
        };
        client.write(b"EHLO").await;
        carries(&header(&mut backend).await, &client);
        assert_eq!(backend.read(4).await, b"EHLO");
    });
}

#[test]
fn names_sharing_a_port_are_carried_by_their_client_hello_untouched() {
    each_seed(async || {
        let modules = vec![
            served(GUEST, MAIL, 8443, 10443, Tls::Passthrough),
            served(GUEST, IMAP, 8443, 10993, Tls::Passthrough),
        ];
        let sim = serving(installed(), modules).await;
        let hello = client_hello(IMAP.as_str());
        let connected = async {
            let mut client = sim.tcp(&IMAP, 8443).await;
            client.write(&hello).await;
            client
        };
        let (mut backend, client) = {
            let guest = GUEST;
            tokio::join!(sim.backend(&guest, 10993), connected)
        };
        let header = header(&mut backend).await;
        carries(&header, &client);
        assert_eq!(header.authority(), Some(IMAP.as_str()));
        assert!(header.ssl().is_none());
        assert_eq!(backend.read(hello.len()).await, hello);
    });
}

#[test]
fn a_terminated_port_carries_plaintext_behind_the_ssl_tlv() {
    each_seed(async || {
        let modules = vec![served(GUEST, MAIL, 993, 1993, Tls::Terminate)];
        let sim = serving(installed(), modules).await;
        certified(&sim, &MAIL).await;
        let connected = async {
            let tls = sim.until(async || sim.tcp(&MAIL, 993).await.tls(MAIL.as_str()).await.ok());
            let mut client = tls.await;
            client.write(b"a1 CAPABILITY").await;
            client
        };
        let (mut backend, client) = {
            let guest = GUEST;
            tokio::join!(sim.backend(&guest, 1993), connected)
        };
        let header = header(&mut backend).await;
        carries(&header, &client);
        assert_eq!(header.authority(), Some(MAIL.as_str()));
        let ssl = header.ssl().expect("the SSL TLV");
        assert!(ssl.client_ssl());
        assert_eq!(ssl.version(), Some("TLSv1.3"));
        assert_eq!(backend.read(13).await, b"a1 CAPABILITY");
    });
}

#[test]
fn a_forward_without_proxy_sends_the_bytes_alone() {
    each_seed(async || {
        let mut module = served(CLOUD, MAIL, 25, 10025, Tls::Raw);
        module.proxy = false;
        let sim = serving(installed(), vec![module]).await;
        let (mut backend, mut client) = {
            let (cloud, mail) = (CLOUD, MAIL);
            tokio::join!(sim.backend(&cloud, 10025), sim.tcp(&mail, 25))
        };
        client.write(b"EHLO").await;
        assert_eq!(backend.read(4).await, b"EHLO");
    });
}

#[test]
fn a_modules_certificate_is_written_to_its_host() {
    each_seed(async || {
        let modules = vec![served(GUEST, MAIL, 25, 10025, Tls::Raw)];
        let sim = serving(installed(), modules).await;
        let certificate = certified(&sim, &MAIL).await;
        let written = async || {
            let files = sim.host(&GUEST).state("edge/certificates/mail.example.org");
            let chain = files.get(&PathBuf::from("chain.pem"))?.clone();
            let key = files.get(&PathBuf::from("key.pem"))?.clone();
            Some((chain, key))
        };
        let (chain, key) = sim.until(written).await;
        assert_eq!(chain, certificate.chain.as_bytes());
        assert!(
            String::from_utf8(key)
                .expect("PEM")
                .starts_with("-----BEGIN PRIVATE KEY-----")
        );
        let elsewhere = sim.host(&CLOUD).state("edge/certificates");
        assert_eq!(elsewhere, BTreeMap::new());
    });
}

/// Returns the answer of `host`'s edge to the relay's access check of `endpoint`.
async fn access(sim: &Sim, host: &Name, endpoint: EndpointId) -> StatusCode {
    let request = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(HOST, "127.0.0.1")
        .header("x-iroh-endpoint-id", endpoint.to_string())
        .body(Bytes::new());
    let client = sim.loopback(host, RELAY_ACCESS).await;
    client.request(request.expect("a request")).await.status()
}

#[test]
fn the_relay_admits_the_locket_and_each_declared_host() {
    each_seed(async || {
        let sim = Sim::new(installed()).await;
        let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
        let guest = EndpointId::from(locket.child(&GUEST).id());
        assert_eq!(access(&sim, &CLOUD, guest).await, StatusCode::OK);
        let stranger = identity::SecretKey::from_bytes(&[7; 32]).public();
        assert_eq!(access(&sim, &CLOUD, stranger).await, StatusCode::FORBIDDEN);
    });
}

#[test]
fn clients_on_the_internet_use_up_none_of_the_connections_of_the_hosts() {
    each_seed(async || {
        let sim = Sim::new(installed()).await;
        let mut clients = Vec::new();
        for _ in 0..MOST {
            clients.push(sim.tcp(&HOSTNAME, 443).await);
        }
        let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
        let guest = EndpointId::from(locket.child(&GUEST).id());
        assert_eq!(access(&sim, &CLOUD, guest).await, StatusCode::OK);
        drop(clients);
    });
}

/// A unit of `guest`'s software that reaches the internet through the proxy.
const UNIT: Name = Name::from_static("stalwart");

/// Starts the canonical locket, its edge on a machine a person provides, with [`UNIT`] of `guest`
/// listed to reach each of `to` through the proxy.
async fn egress(to: &[&str]) -> Sim {
    let to: BTreeSet<Destination> = (to.iter())
        .map(|destination| destination.parse().expect("a destination"))
        .collect();
    let builder = Sim::builder(installed()).evaluate(&GUEST, move |evaluation| {
        evaluation.egress.insert(UNIT, to);
    });
    builder.start().await
}

/// Returns the token the edge of `guest` writes for [`UNIT`], once it is written.
async fn token(sim: &Sim) -> String {
    let written = async || {
        let files = sim.host(&GUEST).state("edge/egress");
        files.get(&PathBuf::from(UNIT.as_str())).cloned()
    };
    String::from_utf8(sim.until(written).await).expect("a token is text")
}

/// Returns the `Proxy-Authorization` field of `user` and `password`.
fn authorization(user: &str, password: &str) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
    format!("Proxy-Authorization: Basic {encoded}\r\n")
}

/// Sends `head`, an HTTP `CONNECT` request's, to the proxy of `guest`, and returns its status
/// line and the connection.
async fn connect(sim: &Sim, head: &str) -> (String, Tcp) {
    let mut proxy = sim.loopback(&GUEST, PROXY).await;
    proxy.write(head.as_bytes()).await;
    let mut line = Vec::new();
    while !line.ends_with(b"\r\n") {
        line.extend(proxy.read(1).await);
    }
    (String::from_utf8(line).expect("a status line"), proxy)
}

#[test]
fn a_unit_reaches_a_listed_destination_through_the_proxy_from_an_edge() {
    each_seed(async || {
        let sim = egress(&["api.github.com:443"]).await;
        let token = token(&sim).await;
        let authorized = authorization(UNIT.as_str(), &token);
        let head = format!("CONNECT api.github.com:443 HTTP/1.1\r\n{authorized}\r\n");
        let (status, mut proxy) = connect(&sim, &head).await;
        assert_eq!(status, "HTTP/1.1 200 Connection Established\r\n");
        assert_eq!(proxy.read(2).await, b"\r\n");
        let tls = proxy.tls("api.github.com").await;
        assert!(tls.expect("the vendor answers TLS").presented().is_some());
    });
}

// The instance of `edge` that a new one replaces holds the proxy's port until it stops, as
// another program of the host does here.
#[test]
fn the_proxy_listens_once_another_program_frees_its_port() {
    each_seed(async || {
        let sim = egress(&["api.github.com:443"]).await;
        let guest = sim.host(&GUEST);
        guest.stop().await;
        let held = sim.hold(&GUEST, PROXY).await;
        guest.start().await;
        let refused = format!("failed to listen on port {PROXY}");
        sim.until(async || {
            let mut lines = sim.lines().into_iter();
            let said = lines.any(|line| line.line.starts_with(&refused));
            said.then_some(())
        })
        .await;
        drop(held);
        let token = token(&sim).await;
        let authorized = authorization(UNIT.as_str(), &token);
        let head = format!("CONNECT api.github.com:443 HTTP/1.1\r\n{authorized}\r\n");
        let (status, _) = connect(&sim, &head).await;
        assert_eq!(status, "HTTP/1.1 200 Connection Established\r\n");
    });
}

#[test]
fn a_socks_client_authenticates_with_its_units_name_and_token() {
    each_seed(async || {
        let sim = egress(&["api.github.com:443"]).await;
        let token = token(&sim).await;
        let mut proxy = sim.loopback(&GUEST, PROXY).await;
        proxy.write(&[5, 1, 2]).await;
        assert_eq!(proxy.read(2).await, [5, 2]);
        let mut negotiation = vec![1, 8];
        negotiation.extend_from_slice(UNIT.as_str().as_bytes());
        negotiation.push(u8::try_from(token.len()).expect("a short token"));
        negotiation.extend_from_slice(token.as_bytes());
        proxy.write(&negotiation).await;
        assert_eq!(proxy.read(2).await, [1, 0]);
        let mut request = vec![5, 1, 0, 3, 14];
        request.extend_from_slice(b"api.github.com");
        request.extend_from_slice(&443_u16.to_be_bytes());
        proxy.write(&request).await;
        assert_eq!(proxy.read(10).await, [5, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        let tls = proxy.tls("api.github.com").await;
        assert!(tls.expect("the vendor answers TLS").presented().is_some());
    });
}

#[test]
fn the_proxy_reaches_nothing_for_a_client_that_is_no_unit_of_its_host() {
    each_seed(async || {
        let sim = egress(&["api.github.com:443"]).await;
        let token = token(&sim).await;
        let refused = [
            String::new(),
            authorization("rustic", &token),
            authorization(UNIT.as_str(), &"0".repeat(token.len())),
        ];
        for authorized in refused {
            let head = format!("CONNECT api.github.com:443 HTTP/1.1\r\n{authorized}\r\n");
            let (status, proxy) = connect(&sim, &head).await;
            assert_eq!(status, "HTTP/1.1 407 Proxy Authentication Required\r\n");
            assert_matches!(proxy.tls("api.github.com").await, Err(_));
        }
        let sent = sim.dns().sent.clone();
        assert!(sent.iter().all(|(name, _)| name != "api.github.com"));
    });
}

#[test]
fn the_proxy_reaches_nothing_a_unit_is_not_listed_to_reach() {
    each_seed(async || {
        let sim = egress(&["api.cloudflare.com:443"]).await;
        let authorized = authorization(UNIT.as_str(), &token(&sim).await);
        let head = format!("CONNECT api.github.com:443 HTTP/1.1\r\n{authorized}\r\n");
        let (status, proxy) = connect(&sim, &head).await;
        assert_eq!(status, "HTTP/1.1 403 Forbidden\r\n");
        assert_matches!(proxy.tls("api.github.com").await, Err(_));
        let sent = sim.dns().sent.clone();
        assert!(sent.iter().all(|(name, _)| name != "api.github.com"));
    });
}

#[test]
fn a_listed_local_address_is_unreached_through_the_proxy() {
    each_seed(async || {
        let sim = egress(&["127.0.0.1:22"]).await;
        let _listening = [sim.hold(&GUEST, 22).await, sim.hold(&CLOUD, 22).await];
        let authorized = authorization(UNIT.as_str(), &token(&sim).await);
        let head = format!("CONNECT 127.0.0.1:22 HTTP/1.1\r\n{authorized}\r\n");
        let (status, _) = connect(&sim, &head).await;
        assert_eq!(status, "HTTP/1.1 502 Bad Gateway\r\n");
    });
}
