//! Admission in process: a host's endpoint with its [`Admission`] hook and protocol, and clients
//! on other endpoints, every endpoint on loopback with relays disabled.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use futures_util::future::join_all;
use identity::{Cluster, EndpointId, Format, Host, Id, Root, SecretKey, Seed, Signature};
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::{Builder, Connection, ConnectionError, presets};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, RelayMode};
use log::server::Server;
use log::{Log, Offset, Payload, Record};
use protocol::admission::{self, Admission, Client};
use protocol::{
    Declaration, Declarations, Deploy, Deploys, Diagnostic, Folds, Roles, Status, Statuses,
    Topology,
};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

/// The ALPN of the test's protocol, which every admitted endpoint reaches.
const ECHO: &[u8] = b"belmont-test/echo/0";

/// How long a check waits for what it expects.
const WAIT: Duration = Duration::from_secs(10);

/// A protocol that sends one byte to each connection it accepts, then holds it until it closes.
#[derive(Debug, Clone)]
struct Echo;

impl ProtocolHandler for Echo {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let mut send = connection.open_uni().await?;
        send.write_all(b"x").await.map_err(AcceptError::from_err)?;
        send.finish()?;
        connection.closed().await;
        Ok(())
    }
}

/// The loopback address an endpoint binds a free port of.
const LOOPBACK: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

/// Returns the folds of a log whose declaration fold is `declarations`.
fn folds(declarations: Declarations) -> Folds {
    let deploys = watch::channel(Deploys::default()).1;
    Folds::new(declarations, deploys, watch::channel(Statuses::default()).1)
}

/// Returns a builder of an endpoint bound at `bind` alone, a loopback address, with relays
/// disabled, finding others through `lookup`.
fn builder(lookup: &MemoryLookup, bind: SocketAddr) -> Builder {
    Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr(bind)
        .expect("a loopback address")
        .address_lookup(lookup.clone())
}

/// Binds a plain endpoint under `key`, which `lookup` finds.
async fn endpoint(key: SecretKey, lookup: &MemoryLookup) -> Endpoint {
    let endpoint = builder(lookup, LOOPBACK)
        .secret_key(key)
        .bind()
        .await
        .expect("an endpoint");
    lookup.add_endpoint_info(endpoint.addr());
    endpoint
}

/// Serves `admission` and [`Echo`] on an endpoint under `key` bound at `bind`, its hook
/// `admission`. An address a closed endpoint held is bound once its socket is released, within
/// [`WAIT`].
async fn host(
    key: SecretKey,
    admission: &Admission,
    lookup: &MemoryLookup,
    bind: SocketAddr,
) -> Router {
    let bound = async {
        loop {
            let bound = builder(lookup, bind)
                .secret_key(key.clone())
                .hooks(admission.clone())
                .bind()
                .await;
            match bound {
                Ok(endpoint) => break endpoint,
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    };
    let endpoint = tokio::time::timeout(WAIT, bound).await;
    let endpoint = endpoint.expect("the host's endpoint binds");
    lookup.add_endpoint_info(endpoint.addr());
    Router::builder(endpoint)
        .accept(admission::ALPN, admission.clone())
        .accept(ECHO, Echo)
        .spawn()
}

/// Returns whether `endpoint` reaches [`Echo`] at `host`: the connection opens and stays open long
/// enough to receive its byte.
async fn reaches(endpoint: &Endpoint, host: EndpointId) -> bool {
    let reached = async {
        let connection = endpoint.connect(host, ECHO).await.ok()?;
        let mut recv = connection.accept_uni().await.ok()?;
        let byte = recv.read_to_end(1).await.ok()?;
        connection.close(0u32.into(), b"");
        (byte == b"x").then_some(())
    };
    tokio::time::timeout(WAIT, reached)
        .await
        .ok()
        .flatten()
        .is_some()
}

/// Waits until `check` holds, for [`WAIT`].
async fn eventually(what: &str, mut check: impl AsyncFnMut() -> bool) {
    let held = async {
        while !check().await {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let held = tokio::time::timeout(WAIT, held).await;
    assert!(held.is_ok(), "expected {what}");
}

/// Presents `signature` from `endpoint` to `host` by hand, and returns whether the host answered
/// that it admits the endpoint.
async fn present(endpoint: &Endpoint, host: EndpointId, signature: &Signature) -> bool {
    let presented = async {
        let connection = endpoint.connect(host, admission::ALPN).await.ok()?;
        let (mut send, mut recv) = connection.open_bi().await.ok()?;
        send.write_all(&signature.to_bytes()).await.ok()?;
        send.finish().ok()?;
        recv.read_to_end(1)
            .await
            .ok()
            .filter(|answer| !answer.is_empty())
    };
    tokio::time::timeout(WAIT, presented)
        .await
        .ok()
        .flatten()
        .is_some()
}

/// Returns the id of the host whose endpoint binds `key`.
fn host_id(key: &SecretKey) -> Id<Host> {
    key.public().to_string().parse().expect("an id")
}

/// Returns the cluster `dev`'s seed under a fixed root, and the seed of another cluster.
fn clusters() -> (Seed<Cluster>, Seed<Cluster>) {
    let dir = tempfile::tempdir().expect("a directory");
    let path = dir.path().join("root.seed");
    std::fs::write(&path, "07".repeat(32)).expect("the root seed");
    let root = Seed::<Root>::read(&path).expect("the root");
    (
        root.child(&"dev".parse().expect("a name")),
        root.child(&"prod".parse().expect("a name")),
    )
}

/// Returns the newest declaration, naming `server` (the log, object host and builder) and `dev`,
/// and `topics` with the hosts that write each.
fn declaration(server: Id<Host>, dev: Id<Host>, topics: &[(&str, &[&str])]) -> Record<Declaration> {
    let name = |text: &str| text.parse().expect("a name");
    let roles =
        Roles::new(name("server"), vec![name("server")], vec![name("server")]).expect("the roles");
    let hosts = BTreeMap::from([(name("server"), server), (name("dev"), dev)]);
    let topics = topics.iter().map(|(topic, writers)| {
        let writers: BTreeSet<_> = writers.iter().map(|writer| name(writer)).collect();
        (topic.parse().expect("a topic"), writers)
    });
    Record {
        offset: Offset::from(3),
        time: "2026-11-18T09:00:00Z".parse().expect("a time"),
        author: SecretKey::from_bytes(&[9; 32]).public(),
        payload: Declaration::new(
            Topology::new(hosts, roles, topics.collect()).expect("a topology"),
            BTreeMap::new(),
        )
        .expect("a declaration"),
    }
}

// No declaration names a host among the writers of `declaration`, which a signed process alone
// writes. `model` is a topic like any beyond the hosts' own: a host writes it once a signer's
// declaration names it, and no other host does.
#[test]
fn no_declaration_names_a_writer_of_declaration() {
    let name = |text: &str| -> identity::Name { text.parse().expect("a name") };
    let (server, dev) = (
        host_id(&SecretKey::from_bytes(&[1; 32])),
        host_id(&SecretKey::from_bytes(&[2; 32])),
    );
    let topology = Topology::new(
        BTreeMap::from([(name("server"), server)]),
        Roles::new(name("server"), vec![], vec![]).expect("the roles"),
        BTreeMap::from([(
            Declaration::TOPIC.parse().expect("a topic"),
            BTreeSet::from([name("server")]),
        )]),
    )
    .expect("a topology");
    let refusal = Declaration::new(topology, BTreeMap::new()).expect_err("a host writing it");
    assert!(
        refusal.to_string().contains("invalid topic `declaration`"),
        "{refusal}"
    );

    let (cluster, _) = clusters();
    let admission = Admission::new(cluster.id());
    let declared = declaration(server, dev, &[("model", &["dev"])]);
    let (_fold, declarations) = watch::channel(Some(declared));
    admission.set_folds(folds(declarations));
    assert!(admission.writes(&EndpointId::from(dev), "model"));
    assert!(!admission.writes(&EndpointId::from(server), "model"));
}

// Before any `Declaration`, a host admits a signed process alone, which writes every topic beyond
// the hosts' own records, as it does while the fold is set and has yet to read one, as after the
// log's host restarts. Once the fold holds one, its declared hosts are admitted and write their
// topics, an undeclared endpoint is closed, and a signed process is admitted beside them. A
// signed process writes none of the hosts' own records.
#[tokio::test(flavor = "multi_thread")]
async fn hosts_are_admitted_by_the_declaration_and_processes_by_signature() {
    let (cluster, _) = clusters();
    let lookup = MemoryLookup::new();
    let (server_key, dev_key, stranger_key) = (
        SecretKey::from_bytes(&[1; 32]),
        SecretKey::from_bytes(&[2; 32]),
        SecretKey::from_bytes(&[3; 32]),
    );
    let (server, dev) = (host_id(&server_key), host_id(&dev_key));
    let admission = Admission::new(cluster.id());
    let router = host(server_key, &admission, &lookup, LOOPBACK).await;
    let host = router.endpoint().id();
    let (dev_endpoint, stranger) = (
        endpoint(dev_key, &lookup).await,
        endpoint(stranger_key, &lookup).await,
    );
    let client = Client::bind(builder(&lookup, LOOPBACK), &cluster, [host])
        .await
        .expect("the client");
    let process = client.endpoint().id();

    assert!(
        !reaches(&dev_endpoint, host).await,
        "a host before any declaration"
    );
    assert!(reaches(client.endpoint(), host).await, "a signed process");
    assert!(admission.is_signed(&process));
    let signed = [Declaration::TOPIC, "model"];
    let hosts = [Status::TOPIC, Deploy::TOPIC, Diagnostic::TOPIC];
    for topic in signed {
        assert!(admission.writes(&process, topic), "{topic}");
        assert!(!admission.writes(&host, topic), "{topic}");
    }
    for topic in hosts {
        assert!(!admission.writes(&host, topic), "{topic}");
        assert!(!admission.writes(&process, topic), "{topic}");
    }

    let (fold, declarations) = watch::channel(None);
    admission.set_folds(folds(declarations));
    for topic in signed {
        assert!(
            admission.writes(&process, topic),
            "{topic} before the fold reads"
        );
    }
    fold.send_replace(Some(declaration(server, dev, &[])));
    assert!(reaches(&dev_endpoint, host).await, "a declared host");
    assert!(!reaches(&stranger, host).await, "an undeclared endpoint");
    assert!(reaches(client.endpoint(), host).await, "a signed process");
    let dev = EndpointId::from(dev);
    assert!(admission.writes(&dev, Status::TOPIC));
    assert!(!admission.writes(&dev, Deploy::TOPIC));
    assert!(admission.writes(&host, Deploy::TOPIC));
    assert!(!admission.writes(&dev, Declaration::TOPIC));
    assert!(!admission.writes(&dev, "model"));
    for topic in signed {
        assert!(admission.writes(&process, topic), "{topic}");
    }
    for topic in hosts {
        assert!(!admission.writes(&process, topic), "{topic}");
    }

    router.shutdown().await.expect("the router stops");
}

// A process is admitted while its admission connection is open and dropped once it closes; a
// signature by another cluster's key, and one over another endpoint's id, are refused.
#[tokio::test(flavor = "multi_thread")]
async fn signature_admits_its_own_endpoint_while_its_connection_is_open() {
    let (cluster, other) = clusters();
    let lookup = MemoryLookup::new();
    let admission = Admission::new(cluster.id());
    let router = host(
        SecretKey::from_bytes(&[1; 32]),
        &admission,
        &lookup,
        LOOPBACK,
    )
    .await;
    let host = router.endpoint().id();

    let client = Client::bind(builder(&lookup, LOOPBACK), &cluster, [])
        .await
        .expect("the client");
    let process = client.endpoint().id();
    assert!(reaches(client.endpoint(), host).await);
    assert!(admission.is_signed(&process));
    client.endpoint().close().await;
    eventually("the closed process dropped", async || {
        !admission.is_signed(&process)
    })
    .await;

    let impostor = endpoint(SecretKey::from_bytes(&[4; 32]), &lookup).await;
    let elsewhere = SecretKey::from_bytes(&[5; 32]).public();
    assert!(
        !present(&impostor, host, &other.sign(&impostor.id())).await,
        "another cluster's key"
    );
    assert!(
        !present(&impostor, host, &cluster.sign(&elsewhere)).await,
        "a signature over another endpoint's id"
    );
    assert!(!admission.is_signed(&impostor.id()));
    assert!(!reaches(&impostor, host).await);
    assert!(present(&impostor, host, &cluster.sign(&impostor.id())).await);

    router.shutdown().await.expect("the router stops");
}

// An endpoint that opens an admission connection and presents nothing is closed by the host
// within its bound; the connections one endpoint holds open without a signature are bounded, the
// next is closed at once, and a process is still admitted beside them.
#[tokio::test(flavor = "multi_thread")]
async fn unsigned_admission_connections_are_bounded() {
    let (cluster, _) = clusters();
    let lookup = MemoryLookup::new();
    let admission = Admission::new(cluster.id());
    let router = host(
        SecretKey::from_bytes(&[1; 32]),
        &admission,
        &lookup,
        LOOPBACK,
    )
    .await;
    let host = router.endpoint().id();
    let silent = endpoint(SecretKey::from_bytes(&[4; 32]), &lookup).await;
    #[expect(
        clippy::disallowed_methods,
        reason = "the test measures how long the host keeps an unsigned connection"
    )]
    let opened = tokio::time::Instant::now();
    // The host counts each connection in its own task, so which of the five it refuses is the
    // order those tasks run in.
    let mut connections = Vec::new();
    for _ in 0..5 {
        let connection = silent.connect(host, admission::ALPN).await;
        connections.push(connection.expect("an admission connection"));
    }
    let client = Client::bind(builder(&lookup, LOOPBACK), &cluster, [])
        .await
        .expect("the client");
    assert!(reaches(client.endpoint(), host).await);

    let closes = join_all(connections.iter().map(async |connection| {
        let closed = tokio::time::timeout(WAIT, connection.closed()).await;
        let code = match &closed {
            Ok(ConnectionError::ApplicationClosed(close)) => Some(u64::from(close.error_code)),
            _ => None,
        };
        (code, opened.elapsed())
    }))
    .await;
    let mut codes: Vec<_> = closes.iter().map(|(code, _)| *code).collect();
    codes.sort_unstable();
    assert_eq!(
        codes,
        [Some(3), Some(3), Some(3), Some(3), Some(4)],
        "four connections that present nothing, and one past the bound: {closes:?}"
    );
    assert!(
        closes.iter().all(|(code, at)| match code {
            Some(4) => *at < Duration::from_secs(2),
            _ => *at >= Duration::from_secs(4),
        }),
        "the one past the bound closed at once, the others at their bound: {closes:?}"
    );
    let again = silent.connect(host, admission::ALPN).await;
    let again = again.expect("an admission connection");
    assert!(
        tokio::time::timeout(Duration::from_secs(2), again.closed())
            .await
            .is_err(),
        "a connection within the bound stays open"
    );

    router.shutdown().await.expect("the router stops");
}

// A host whose process restarts holds no admission; the client presents its signature to the new
// process before its next connection, without its caller acting. The new process binds the
// address the old one held, so the client waits on its admission alone, and not on finding a
// new path to the host.
#[tokio::test(flavor = "multi_thread")]
async fn client_is_admitted_again_by_a_restarted_host() {
    let (cluster, _) = clusters();
    let lookup = MemoryLookup::new();
    let key = SecretKey::from_bytes(&[1; 32]);
    let admission = Admission::new(cluster.id());
    let router = host(key.clone(), &admission, &lookup, LOOPBACK).await;
    let host_id = router.endpoint().id();
    let client = Client::bind(builder(&lookup, LOOPBACK), &cluster, [])
        .await
        .expect("the client");
    assert!(reaches(client.endpoint(), host_id).await);

    let bound = router.endpoint().bound_sockets()[0];
    router.shutdown().await.expect("the router stops");
    drop(router);
    let restarted = Admission::new(cluster.id());
    let router = host(key, &restarted, &lookup, bound).await;
    eventually("the client admitted by the restarted host", async || {
        reaches(client.endpoint(), host_id).await
    })
    .await;
    assert!(restarted.is_signed(&client.endpoint().id()));

    router.shutdown().await.expect("the router stops");
}

// A process admits the hosts it was bound with, and closes any other endpoint.
#[tokio::test(flavor = "multi_thread")]
async fn client_admits_its_declared_hosts() {
    let (cluster, _) = clusters();
    let lookup = MemoryLookup::new();
    let declared = endpoint(SecretKey::from_bytes(&[1; 32]), &lookup).await;
    let stranger = endpoint(SecretKey::from_bytes(&[2; 32]), &lookup).await;
    let client = Client::bind(builder(&lookup, LOOPBACK), &cluster, [declared.id()])
        .await
        .expect("the client");
    lookup.add_endpoint_info(client.endpoint().addr());
    let router = Router::builder(client.endpoint().clone())
        .accept(ECHO, Echo)
        .spawn();
    let process = client.endpoint().id();
    assert!(reaches(&declared, process).await, "a declared host");
    assert!(!reaches(&stranger, process).await, "an undeclared endpoint");
    router.shutdown().await.expect("the router stops");
}

/// A payload this test defines, on a topic of its own: a model, by its name and its blob's hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Model {
    name: String,
    blob: [u8; 32],
}

impl Format for Model {
    const NAME: &'static str = "a model";
}

impl Payload for Model {
    const TOPIC: &'static str = "model";
}

// The second consumer of a host's log: a topic `protocol` knows nothing of, with a payload this
// test defines, is written and folded through the log a host serves under its admission once the
// newest declaration states the topic's writers. The host it names writes it, any other host and
// a topic no declaration states are refused, and a declaration that leaves the host out of the
// topic's writers ends its appends.
#[tokio::test(flavor = "multi_thread")]
async fn topic_the_declaration_states_is_written_through_a_hosts_log() {
    let (cluster, _) = clusters();
    let lookup = MemoryLookup::new();
    let (server_key, dev_key) = (
        SecretKey::from_bytes(&[1; 32]),
        SecretKey::from_bytes(&[2; 32]),
    );
    let (server, dev) = (host_id(&server_key), host_id(&dev_key));
    let admission = Admission::new(cluster.id());
    let (declared, declarations) = watch::channel(Some(declaration(server, dev, &[])));
    admission.set_folds(folds(declarations));

    let state = tempfile::tempdir().expect("a directory");
    let writes = admission.clone();
    let served = Server::open(state.path(), move |author: &EndpointId, topic: &str| {
        writes.writes(author, topic)
    })
    .expect("a log");
    let endpoint = builder(&lookup, LOOPBACK)
        .secret_key(server_key)
        .hooks(admission.clone())
        .bind()
        .await
        .expect("the host's endpoint");
    lookup.add_endpoint_info(endpoint.addr());
    let host_log = served.client(&endpoint);
    let router = Router::builder(endpoint)
        .accept(admission::ALPN, admission.clone())
        .accept(log::ALPN, served)
        .spawn();

    let dev_log = Log::new(self::endpoint(dev_key, &lookup).await, server);
    let model = Model {
        name: "weights".into(),
        blob: [7; 32],
    };
    let mut writer = dev_log.writer::<Model>();
    let refused = writer
        .append(&model)
        .await
        .expect_err("a topic no declaration states");
    assert!(matches!(refused, log::Error::Refused { .. }), "{refused}");

    declared.send_replace(Some(declaration(server, dev, &[("model", &["dev"])])));
    let offset = writer.append(&model).await.expect("a writer of the topic");
    let refused = host_log.writer::<Model>().append(&model).await;
    let refused = refused.expect_err("a host the topic's writers leave out");
    assert!(matches!(refused, log::Error::Refused { .. }), "{refused}");
    let folded = host_log
        .fold(|models: &mut Vec<Record<Model>>, record| models.push(record))
        .await
        .expect("the fold");
    let held: Vec<_> = folded
        .borrow()
        .iter()
        .map(|record| (record.offset, record.author, record.payload.clone()))
        .collect();
    assert_eq!(held, [(offset, EndpointId::from(dev), model.clone())]);

    declared.send_replace(Some(declaration(server, dev, &[("model", &["server"])])));
    let refused = writer
        .append(&model)
        .await
        .expect_err("a host left out of the writers");
    assert!(matches!(refused, log::Error::Refused { .. }), "{refused}");
    host_log
        .writer::<Model>()
        .append(&model)
        .await
        .expect("the topic's new writer");

    router.shutdown().await.expect("the router stops");
}

// A signed process writes a topic beyond the hosts' own records through the log of a host that
// has read no declaration, and none of the hosts' own.
#[tokio::test(flavor = "multi_thread")]
async fn signed_process_writes_through_a_log_that_has_read_no_declaration() {
    let (cluster, _) = clusters();
    let lookup = MemoryLookup::new();
    let server_key = SecretKey::from_bytes(&[1; 32]);
    let server = host_id(&server_key);
    let admission = Admission::new(cluster.id());

    let state = tempfile::tempdir().expect("a directory");
    let writes = admission.clone();
    let served = Server::open(state.path(), move |author: &EndpointId, topic: &str| {
        writes.writes(author, topic)
    })
    .expect("a log");
    let endpoint = builder(&lookup, LOOPBACK)
        .secret_key(server_key)
        .hooks(admission.clone())
        .bind()
        .await
        .expect("the host's endpoint");
    lookup.add_endpoint_info(endpoint.addr());
    let router = Router::builder(endpoint.clone())
        .accept(admission::ALPN, admission.clone())
        .accept(log::ALPN, served)
        .spawn();

    let client = Client::bind(builder(&lookup, LOOPBACK), &cluster, [endpoint.id()])
        .await
        .expect("the client");
    lookup.add_endpoint_info(client.endpoint().addr());
    let log = Log::new(client.endpoint().clone(), server);
    let model = Model {
        name: "weights".into(),
        blob: [7; 32],
    };
    log.writer::<Model>()
        .append(&model)
        .await
        .expect("a signed process writes the topic");
    let system = "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-nixos-system-dev-3-26.11";
    let status = Status::new(
        nix::test_utils::system(system.parse().expect("a store path")),
        Ok(()),
    );
    let refused = log.writer::<Status>().append(&status).await;
    let refused = refused.expect_err("a host's own record");
    assert!(matches!(refused, log::Error::Refused { .. }), "{refused}");

    router.shutdown().await.expect("the router stops");
}
