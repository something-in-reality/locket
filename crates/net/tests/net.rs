//! The guarantees of the network, between endpoints of this machine.

#![expect(clippy::unwrap_used, reason = "a test panics if it fails")]

use std::{
    collections::BTreeMap,
    future::{Ready, ready},
    mem::forget,
    net::{Ipv4Addr, UdpSocket},
    time::Duration,
};

use iroh::{
    EndpointAddr, RelayMode, TransportAddr,
    address_lookup::MemoryLookup,
    endpoint::{
        Builder, PortmapperConfig,
        presets::{self, Preset},
    },
    protocol::Router,
};
use locket_core::{
    Author, Batch, Configuration, Encoded, Failed, Key, Log, Position, Record, SecretKey, Signed,
    System, contract,
};
use locket_log::{Store, storage};
use locket_net::{Net, Stream};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    join,
    time::{sleep, timeout},
};

/// The machines of a locket.
struct Machines {
    /// The key of the locket.
    locket: SecretKey,
    /// The key of the log host.
    server: SecretKey,
    addresses: MemoryLookup,
    store: Store,
}

/// Configures the endpoint of a key, which always has the same address of this machine.
struct Local<'a>(&'a Machines, SecretKey);

impl Preset for Local<'_> {
    fn apply(self, builder: Builder) -> Builder {
        let Self(machines, key) = self;
        let known = machines.addresses.get_endpoint_info(key.public());
        let address =
            known.and_then(|known| known.ip_addrs().next().copied()).unwrap_or_else(|| {
                UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap()
            });
        let endpoint = EndpointAddr::from_parts(key.public(), [TransportAddr::Ip(address)]);
        machines.addresses.set_endpoint_info(endpoint);
        presets::Minimal
            .apply(builder)
            .relay_mode(RelayMode::Disabled)
            .portmapper_config(PortmapperConfig::Disabled)
            .address_lookup(machines.addresses.clone())
            .clear_ip_transports()
            .bind_addr(address)
            .unwrap()
    }
}

impl Machines {
    async fn new() -> Self {
        Self {
            locket: SecretKey::generate(),
            server: SecretKey::generate(),
            addresses: MemoryLookup::new(),
            store: Store::open(storage("memory:///", None).unwrap()).await.unwrap(),
        }
    }

    async fn host(&self, key: &SecretKey) -> Net {
        Net::host(key.clone(), self.locket.public(), Local(self, key.clone())).await.unwrap()
    }

    /// Returns a machine with the key of the locket.
    async fn holder(&self) -> Net {
        Net::locket(self.locket.clone(), Local(self, SecretKey::generate())).await.unwrap()
    }

    /// Serves the log on the log host.
    async fn serve(&self) -> (Net, Router) {
        let store = self.store.clone();
        let log = move |author| ready(store.log(author));
        let net = self.host(&self.server).await;
        let router = net.serve(Some(log), echo).spawn();
        (net, router)
    }

    /// Publishes a configuration with these hosts.
    async fn deploy(&self, hosts: &[(&str, &SecretKey)]) {
        let log = self.store.log(Author::Locket);
        let mut batch = Batch::after(position(&log).await);
        batch.publish("", Some(&self.configuration(hosts)));
        log.append(batch).await.unwrap();
    }

    fn configuration(&self, hosts: &[(&str, &SecretKey)]) -> Signed<Configuration> {
        let system = |key: &SecretKey| System {
            id: key.public(),
            path: "/nix/store/system".into(),
            cached: Vec::new(),
            archives: Vec::new(),
            secrets: BTreeMap::new(),
        };
        let configuration = Configuration {
            number: 1,
            hosts: hosts.iter().map(|(name, key)| (name.parse().unwrap(), system(key))).collect(),
            declared: Encoded::new(&()),
            commit: String::new(),
        };
        Signed::new(&configuration, &self.locket)
    }
}

/// Answers a stream with the peer and what it receives.
async fn echo(peer: Author, mut stream: Stream) {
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
    let machines = Machines::new().await;
    let key = SecretKey::generate();
    machines.deploy(&[("workstation", &key)]).await;
    let log = machines.host(&key).await.log(machines.server.public());

    let log_host = machines.serve().await;
    let start = position(&log).await;
    let prefixes = [Key::of::<Failed>("")];
    let calls = async {
        // This read begins before the log becomes unavailable, and the others after it.
        join!(log.read(&prefixes, Some(start)), async {
            sleep(Duration::from_millis(500)).await;
            log_host.1.shutdown().await.unwrap();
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
    assert!(log.load(digest.unwrap()).await.is_some());
}

// r[log.members]
#[tokio::test(flavor = "multi_thread")]
async fn only_hosts_and_holders_of_the_key_are_accepted() {
    let machines = Machines::new().await;
    let (net, _router) = machines.serve().await;
    let (key, server) = (SecretKey::generate(), machines.server.public());
    let log = machines.host(&key).await.log(server);
    assert!(answers(&machines.holder().await.log(server)).await);
    assert!(!answers(&log).await);

    machines.deploy(&[("workstation", &key)]).await;
    assert!(answers(&log).await);
    let connected = BTreeMap::from([("workstation".parse().unwrap(), 1)]);
    assert_eq!(*net.hosts().borrow(), connected);

    // A removed host loses its connection, on which a read waits.
    let start = position(&log).await;
    let prefixes = [Key::of::<Failed>("")];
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
    assert_eq!(*net.hosts().borrow(), connected);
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
    batch.publish("", Some(&machines.configuration(&[("workstation", &key)])));
    assert_eq!(batch.events.keys().next().unwrap().type_name(), Signed::<Configuration>::TYPE);
    assert!(timeout(Duration::from_secs(2), log.append(batch)).await.is_err());
    assert_eq!(position(&machines.store.log(Author::Locket)).await, start);
}

// r[host.login] r[key.authority]
#[tokio::test(flavor = "multi_thread")]
async fn a_login_requires_the_key_and_no_log() {
    let machines = Machines::new().await;
    let server = machines.server.public();
    let net = machines.host(&machines.server).await;
    let _router = net.serve(None::<fn(Author) -> Ready<locket_log::Local>>, echo).spawn();

    let sent = vec![7; 1_000_000];
    let login = async |net: Net| {
        let mut stream = net.stream(server).await?;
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
    // r[host.connected]
    timeout(Duration::from_secs(1), net.online()).await.unwrap();

    let host = machines.host(&SecretKey::generate()).await;
    assert!(login(host).await.is_err());
}

// r[backup.own]
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_of_a_host_has_its_name() {
    let machines = Machines::new().await;
    let (workstation, server) = (SecretKey::generate(), machines.server.public());
    machines.deploy(&[("workstation", &workstation)]).await;
    let _served = machines.serve().await;
    let peer = async |net: Net| {
        let mut stream = net.stream(server).await?;
        stream.shutdown().await?;
        let mut peer = String::new();
        stream.read_to_string(&mut peer).await.map(|_| peer)
    };
    let name = peer(machines.host(&workstation).await).await.unwrap();
    assert_eq!(name, r#"Host(HostName("workstation"))"#);
    assert!(peer(machines.host(&SecretKey::generate()).await).await.is_err());
}
