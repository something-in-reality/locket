//! The guarantees of the network, between endpoints of this machine.

#![expect(clippy::unwrap_used, reason = "a test panics if it fails")]

use std::{
    collections::BTreeMap,
    fs,
    future::{Ready, ready},
    io,
    mem::forget,
    net::Ipv4Addr,
    pin::pin,
    thread,
    time::{Duration, Instant},
};

use iroh::{
    EndpointAddr, RelayMap, RelayMode, TransportAddr,
    address_lookup::MemoryLookup,
    endpoint::{
        self, PathId, PortmapperConfig,
        presets::{self, Preset},
    },
    protocol::Router,
    test_utils::run_relay_server,
    tls::CaTlsConfig,
};
use locket_core::{
    Author, Batch, Configuration, Encoded, Failed, Log, Position, Record, SecretKey, Signed,
    System, contract,
};
use locket_log::{Store, storage};
use locket_net::{Net, Protocol, Stream};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    join,
    net::{TcpListener, UdpSocket},
    runtime::Builder,
    sync::oneshot,
    time::{sleep, timeout},
};
use tokio_util::task::AbortOnDropHandle;

/// The machines of a locket.
struct Machines {
    /// The key of the locket.
    locket: SecretKey,
    /// The key of the log host.
    server: SecretKey,
    addresses: MemoryLookup,
    /// The relays by which a host is reached when its address has changed.
    relays: Option<RelayMap>,
    store: Store,
}

/// A log host that serves the log.
struct LogHost {
    net: Net,
    router: Router,
    _follower: AbortOnDropHandle<()>,
}

/// Configures an endpoint at a free port of this machine, which finds others at the addresses.
struct Local(MemoryLookup, Option<RelayMap>);

impl Preset for Local {
    fn apply(self, builder: endpoint::Builder) -> endpoint::Builder {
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

impl Machines {
    async fn new() -> Self {
        Self {
            locket: SecretKey::generate(),
            server: SecretKey::generate(),
            addresses: MemoryLookup::new(),
            relays: None,
            store: Store::open(storage("memory:///", None).unwrap()).await.unwrap(),
        }
    }

    async fn host(&self, key: &SecretKey) -> Net {
        let preset = Local(self.addresses.clone(), self.relays.clone());
        let net = Net::new(key.clone(), self.locket.public(), preset).await.unwrap();
        self.find(&net);
        net
    }

    /// Lets others find this endpoint, and no other one with its key.
    fn find(&self, net: &Net) {
        let addresses = net.endpoint().bound_sockets().into_iter().map(TransportAddr::Ip);
        let relays = self.relays.iter().flat_map(RelayMap::urls::<Vec<_>>);
        let addresses = addresses.chain(relays.map(TransportAddr::Relay));
        self.addresses.set_endpoint_info(EndpointAddr::from_parts(net.endpoint().id(), addresses));
    }

    /// Returns a machine with the key of the locket.
    async fn holder(&self) -> Net {
        Net::new(self.locket.clone(), self.locket.public(), Local(self.addresses.clone(), None))
            .await
            .unwrap()
    }

    /// Serves the log on the log host.
    async fn serve(&self) -> LogHost {
        let store = self.store.clone();
        let log = move |author| ready(store.log(author));
        let net = self.host(&self.server).await;
        let router = net.serve(Some(log), echo);
        let (follower, log) = (net.clone(), self.store.log(Author::Locket));
        let follower = tokio::spawn(async move { follower.follow(&log).await });
        LogHost { net, router, _follower: AbortOnDropHandle::new(follower) }
    }

    /// Publishes a configuration with these hosts.
    async fn deploy(&self, hosts: &[(&str, &SecretKey)]) {
        let log = self.store.log(Author::Locket);
        let after = position(&log).await;
        let mut batch = Batch::after(after);
        // Each configuration has a greater number than the previous one.
        batch.publish("", Some(&self.configuration(u64::from(after) + 1, hosts)));
        log.append(batch).await.unwrap();
    }

    fn configuration(&self, number: u64, hosts: &[(&str, &SecretKey)]) -> Signed<Configuration> {
        let system = |key: &SecretKey| System {
            id: key.public(),
            path: "/nix/store/system".into(),
            cached: Vec::new(),
            archives: Vec::new(),
            secrets: BTreeMap::new(),
        };
        let configuration = Configuration {
            number,
            hosts: hosts.iter().map(|(name, key)| (name.parse().unwrap(), system(key))).collect(),
            declared: Encoded::new(&()),
            commit: String::new(),
        };
        Signed::new(&configuration, &self.locket)
    }
}

/// Answers a stream with the peer and what it receives.
async fn echo(peer: Author, _: Protocol, mut stream: Stream) {
    let mut received = Vec::new();
    if stream.read_to_end(&mut received).await.is_ok() {
        stream.write_all(format!("{peer:?}").as_bytes()).await.unwrap();
        stream.write_all(&received).await.unwrap();
    }
}

async fn position(log: &impl Log) -> Position {
    log.read(&[], None).await.position
}

fn failed(after: Position, id: &str) -> Batch {
    let mut batch = Batch::after(after);
    batch.publish(id, Some(&Failed { reason: "example".into() }));
    batch
}

/// Returns whether the log answers within 2 s.
async fn answers(log: &impl Log) -> bool {
    timeout(Duration::from_secs(2), position(log)).await.is_ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_log_between_hosts_has_the_guarantees_of_the_trait() {
    contract::test(async || {
        let machines = Machines::new().await;
        forget(machines.serve().await);
        machines.holder().await.log(machines.server.public())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn calls_wait_while_the_log_is_unavailable() {
    let (relays, _, _relay) = run_relay_server().await.unwrap();
    let machines = Machines { relays: Some(relays), ..Machines::new().await };
    let key = SecretKey::generate();
    machines.deploy(&[("workstation", &key)]).await;
    let log = machines.host(&key).await.log(machines.server.public());

    let log_host = machines.serve().await;
    let start = position(&log).await;
    let prefixes = [Failed::key("")];
    let calls = async {
        // This read begins before the log becomes unavailable, and the others after it.
        join!(log.read(&prefixes, Some(start)), async {
            sleep(Duration::from_millis(500)).await;
            log_host.router.shutdown().await.unwrap();
            drop(log_host);
            join!(
                log.append(failed(start, "1")),
                log.append(failed(start, "2")),
                log.append(failed(start, "3")),
                log.store(&b"contents"[..]),
            )
        })
    };
    let restart = async {
        sleep(Duration::from_secs(2)).await;
        machines.serve().await
    };
    let ((page, (first, second, third, digest)), _log_host) = join!(calls, restart);

    let positions = [first, second, third].map(Result::unwrap);
    assert_eq!(page.events[0].author, Author::Host("workstation".parse().unwrap()));
    assert_eq!(Some(&page.events[0].position), positions.iter().min());
    assert_eq!(Some(&position(&log).await), positions.iter().max());
    assert!(log.load(digest.unwrap(), 0).await.is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blob_is_transferred_while_it_is_read() {
    let machines = Machines::new().await;
    let log_host = machines.serve().await;
    let log = machines.holder().await.log(machines.server.public());
    // More than the 1.25 MB that a stream sends before they are read.
    let contents = Vec::from_iter((0..500_000_u32).flat_map(u32::to_le_bytes));
    let digest = machines.store.log(Author::Locket).store(&contents[..]).await.unwrap();

    // The transfers that have ended do not count toward the 2,048 open streams.
    for _ in 0..2200 {
        let begins = timeout(Duration::from_secs(10), log.load(digest, 1));
        drop(begins.await.unwrap().unwrap());
    }

    let mut start = vec![0; 64 << 10];
    pin!(log.load(digest, 1).await.unwrap()).read_exact(&mut start).await.unwrap();
    assert!(contents[1..].starts_with(&start));

    let mut blob = Box::pin(log.load(digest, 0).await.unwrap());
    blob.read_exact(&mut start).await.unwrap();
    log_host.router.shutdown().await.unwrap();
    let mut rest = Vec::new();
    let read = timeout(Duration::from_secs(10), blob.read_to_end(&mut rest)).await.unwrap();
    assert_ne!(read.unwrap_err().kind(), io::ErrorKind::InvalidData);

    let _log_host = machines.serve().await;
    let blob = log.load(digest, start.len() as u64).await.unwrap();
    rest.clear();
    pin!(blob).read_to_end(&mut rest).await.unwrap();
    assert!([start, rest].concat() == contents);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_blob_differs_from_a_lost_connection() {
    let directory = tempfile::tempdir().unwrap();
    let storage = storage(&format!("file://{}", directory.path().display()), None).unwrap();
    let mut machines = Machines::new().await;
    machines.store = Store::open(storage).await.unwrap();
    let digest = machines.store.log(Author::Locket).store(&b"photo"[..]).await.unwrap();
    let _log_host = machines.serve().await;
    let log = machines.holder().await.log(machines.server.public());
    fs::write(directory.path().join(format!("blob/{digest}")), "other").unwrap();

    let blob = log.load(digest, 0).await.unwrap();
    let error = pin!(blob).read_to_end(&mut Vec::new()).await.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(error.to_string(), format!("the blob {digest} is damaged"));
}

// r[log.order]
#[tokio::test(flavor = "multi_thread")]
async fn a_host_does_not_observe_an_earlier_state() {
    let (storage, key) = (storage("memory:///", None).unwrap(), SecretKey::generate());
    let store = Store::open(storage.clone()).await.unwrap();
    let first = Machines { store, ..Machines::new().await };
    first.deploy(&[("workstation", &key)]).await;
    let replaced = first.serve().await;
    // Both processes run and have the key of the log host.
    let second = Machines {
        store: Store::open(storage).await.unwrap(),
        locket: first.locket.clone(),
        server: first.server.clone(),
        addresses: first.addresses.clone(),
        relays: None,
    };
    let log_host = second.serve().await;
    let (server, prefixes) = (first.server.public(), [Failed::key("")]);
    let log = second.host(&key).await.log(server);
    log.append(failed(position(&log).await, "1")).await.unwrap();
    let page = log.read(&prefixes, None).await;
    assert_eq!(page.events.len(), 1);

    log_host.router.shutdown().await.unwrap();
    first.find(&replaced.net);
    let other = first.holder().await.log(server).read(&prefixes, None).await;
    assert_eq!(other.events, [], "the replaced process answers");
    let mut visit = Batch::after(page.position);
    visit.reads.extend(prefixes.clone());
    let calls = async { join!(log.read(&prefixes, None), log.append(visit)) };
    let restart = async {
        sleep(Duration::from_secs(3)).await;
        replaced.router.shutdown().await.unwrap();
        second.serve().await
    };
    let ((again, unchanged), _log_host) = join!(calls, restart);
    assert_eq!(again, page);
    assert_eq!(unchanged, Ok(page.position));
}

// r[log.members]
#[tokio::test(flavor = "multi_thread")]
async fn only_hosts_and_holders_of_the_key_are_accepted() {
    let machines = Machines::new().await;
    let log_host = machines.serve().await;
    let (key, server) = (SecretKey::generate(), machines.server.public());
    let log = machines.host(&key).await.log(server);
    assert!(answers(&machines.holder().await.log(server)).await);
    assert!(!answers(&log).await);

    machines.deploy(&[("workstation", &key)]).await;
    assert!(answers(&log).await);
    let connected = BTreeMap::from([("workstation".parse().unwrap(), 1)]);
    assert_eq!(*log_host.net.hosts().borrow(), connected);

    // A removed host loses its connection, on which a read waits.
    let start = position(&log).await;
    let prefixes = [Failed::key("")];
    let store = machines.store.log(Author::Locket);
    let (page, ()) =
        join!(timeout(Duration::from_secs(3), log.read(&prefixes, Some(start))), async {
            sleep(Duration::from_millis(500)).await;
            machines.deploy(&[]).await;
            sleep(Duration::from_millis(500)).await;
            store.append(failed(start, "server")).await.unwrap();
        });
    assert!(page.is_err());
    // It has been connected in the last 60 s.
    assert_eq!(*log_host.net.hosts().borrow(), connected);
}

// r[log.members]
#[tokio::test(flavor = "multi_thread")]
async fn a_host_does_not_append_a_configuration() {
    let machines = Machines::new().await;
    let _log_host = machines.serve().await;
    let key = SecretKey::generate();
    machines.deploy(&[("workstation", &key)]).await;
    let log = machines.host(&key).await.log(machines.server.public());

    let start = position(&log).await;
    let mut batch = Batch::after(start);
    batch.publish("", Some(&machines.configuration(u64::MAX, &[("workstation", &key)])));
    assert_eq!(batch.events.keys().next().unwrap().type_name(), Signed::<Configuration>::TYPE);
    assert!(timeout(Duration::from_secs(2), log.append(batch)).await.is_err());
    assert_eq!(position(&machines.store.log(Author::Locket)).await, start);
}

// r[host.login]
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_finds_a_host_whose_address_changes() {
    let finds = async |is_own_change: bool| {
        let (machines, laptop) = (Machines::new().await, SecretKey::generate());
        machines.deploy(&[("laptop", &laptop)]).await;
        let host = machines.serve().await;
        // At first, the host is found at an address that does not answer.
        let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = TransportAddr::Ip(silent.local_addr().unwrap());
        let id = machines.server.public();
        machines.addresses.set_endpoint_info(EndpointAddr::from_parts(id, [address]));
        let laptop = machines.host(&laptop).await;
        let change = async {
            silent.recv(&mut [0; 2048]).await.unwrap();
            machines.find(&host.net);
            if is_own_change {
                laptop.endpoint().add_external_addr("192.0.2.1:1".parse().unwrap()).await;
            }
        };
        let start = Instant::now();
        let (stream, ()) = join!(laptop.stream(id, Protocol::Web), change);
        assert!(stream.is_ok(), "{stream:?}");
        // Another attempt can reach the host at the same time, and its connection ends.
        sleep(Duration::from_secs(1)).await;
        assert_eq!(*host.net.hosts().borrow(), [("laptop".parse().unwrap(), 1)].into());
        let connections = &host.net.endpoint().metrics().socket;
        let (opened, closed) =
            (connections.num_conns_opened.get(), connections.num_conns_closed.get());
        assert_eq!(opened - closed, 1);
        start.elapsed()
    };
    let (own, other) = join!(finds(true), finds(false));
    assert!(own < Duration::from_secs(9) && other < Duration::from_secs(20), "{own:?} {other:?}");
}

// r[address.published]
#[tokio::test(flavor = "multi_thread")]
async fn the_first_connection_uses_the_address_of_a_host_if_it_answers() {
    let (relays, relay, _server) = run_relay_server().await.unwrap();
    let machines = Machines { relays: Some(relays), ..Machines::new().await };
    let host = machines.serve().await;
    let id = host.net.endpoint().id();
    host.net.endpoint().online().await;
    let open = host.net.endpoint().bound_sockets()[0];
    // A relay that is down, and an address at which the firewall of a cloud drops what arrives.
    let down = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let down = format!("http://{}", down.local_addr().unwrap()).parse().unwrap();
    let closed = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    // Each time, only one of the two answers.
    for (relay, address, is_direct) in
        [(down, open, true), (relay, closed.local_addr().unwrap(), false)]
    {
        let addresses = [TransportAddr::Relay(relay), TransportAddr::Ip(address)];
        machines.addresses.set_endpoint_info(EndpointAddr::from_parts(id, addresses));
        let laptop = machines.host(&SecretKey::generate()).await;
        let connection = laptop.endpoint().connect(id, b"locket/1").await.unwrap();
        // The path of the handshake. iroh then looks for a better one.
        let first = connection.paths().get(PathId::ZERO).map(|it| it.is_ip());
        assert_eq!(first, Some(is_direct));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_requires_no_log() {
    let machines = Machines::new().await;
    let server = machines.server.public();
    let net = machines.host(&machines.server).await;
    let _router = net.serve(None::<fn(Author) -> Ready<locket_log::Local>>, echo);

    let sent = vec![7; 1_000_000];
    let login = async |net: Net| {
        let mut stream = net.stream(server, Protocol::Login).await?;
        stream.write_all(&sent).await?;
        stream.shutdown().await?;
        let mut received = Vec::new();
        stream.read_to_end(&mut received).await.map(|_| received)
    };
    // Two machines can hold the key.
    let (laptop, desktop) = (machines.holder().await, machines.holder().await);
    let (first, second) = join!(login(laptop), login(desktop));
    let received = [b"Locket", &sent[..]].concat();
    assert!(first.unwrap() == received && second.unwrap() == received);
}

// r[host.connected]
#[tokio::test(flavor = "multi_thread")]
async fn only_an_answer_shows_that_a_host_is_online() {
    let limit = Duration::from_secs(10);
    let machines = Machines::new().await;
    let server = machines.server.public();
    let net = machines.host(&machines.server).await;
    let _router = net.serve(None::<fn(Author) -> Ready<locket_log::Local>>, echo);
    timeout(limit, net.online()).await.unwrap_err();

    // The tasks of the other machine, which are on this thread, stop without closing its connection.
    let (connected, is_connected) = oneshot::channel();
    let (stop, is_stopped) = oneshot::channel::<()>();
    let (locket, addresses) = (machines.locket.clone(), machines.addresses.clone());
    thread::spawn(move || {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let _stream = runtime.block_on(async {
            let laptop =
                Net::new(locket.clone(), locket.public(), Local(addresses, None)).await.unwrap();
            let mut stream = laptop.stream(server, Protocol::Login).await.unwrap();
            stream.write_all(b"1").await.unwrap();
            connected.send(()).unwrap();
            is_stopped.await.unwrap();
            (laptop, stream)
        });
        loop {
            thread::park();
        }
    });
    is_connected.await.unwrap();
    timeout(limit, net.online()).await.unwrap();
    stop.send(()).unwrap();
    sleep(Duration::from_secs(1)).await;
    timeout(limit, net.online()).await.unwrap_err();
}

// r[host.connected]
#[tokio::test(flavor = "multi_thread")]
async fn a_host_without_others_is_online_by_a_relay() {
    let (relays, _, relay) = run_relay_server().await.unwrap();
    let machines = Machines { relays: Some(relays), ..Machines::new().await };
    let net = machines.host(&machines.server).await;
    timeout(Duration::from_secs(40), net.online()).await.unwrap();
    drop(relay);
    timeout(Duration::from_secs(20), net.online()).await.unwrap_err();
}

// r[key.authority] r[log.members] r[backup.own]
#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_reaches_neither_login_nor_web() {
    let machines = Machines::new().await;
    let (workstation, server) = (SecretKey::generate(), machines.server.public());
    machines.deploy(&[("workstation", &workstation)]).await;
    let _log_host = machines.serve().await;
    let user = machines.holder().await;
    let host = machines.host(&workstation).await;
    let stranger = machines.host(&SecretKey::generate()).await;
    // Holds the key of another locket.
    let other = Machines { locket: SecretKey::generate(), ..machines }.holder().await;

    // Returns the peer that the server has passed on with the stream, if it has.
    let peer = async |net: &Net, protocol| {
        let stream = net.stream(server, protocol).await;
        let mut peer = String::new();
        if let Ok(mut stream) = stream {
            let _ = stream.shutdown().await;
            let _ = stream.read_to_string(&mut peer).await;
        }
        peer
    };
    let name = r#"Host(HostName("workstation"))"#;
    for (net, login, others) in
        [(&user, "Locket", ""), (&host, "", name), (&stranger, "", ""), (&other, "", "")]
    {
        assert_eq!(peer(net, Protocol::Login).await, login);
        assert_eq!(peer(net, Protocol::Backup).await, others);
        assert_eq!(peer(net, Protocol::Web).await, others);
    }
}

// r[proxy.limit]
#[tokio::test(flavor = "multi_thread")]
async fn the_log_does_not_wait_for_web_requests() {
    let machines = Machines::new().await;
    let key = SecretKey::generate();
    machines.deploy(&[("workstation", &key)]).await;
    let _log_host = machines.serve().await;
    let (host, server) = (machines.host(&key).await, machines.server.public());
    let mut requests = Vec::new();
    for _ in 0..128 {
        let stream = timeout(Duration::from_secs(2), host.stream(server, Protocol::Web));
        requests.push(stream.await.unwrap().unwrap());
    }
    assert!(answers(&host.log(server)).await);
}
