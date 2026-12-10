//! The log's rules, each over servers in one process: each server on a runtime of its own, which
//! is dropped to lose the server, and each host's endpoint on a network in memory that
//! partitions a host from the others and heals it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use identity::{EndpointId, Root, Seed};
use log::{Configuration, Error, Item, Log, Offset, Put, Record, Server, When};
use schema::declaration::{Component, Declaration, Grants, Host, Platform, Source, Use, World};
use schema::{Name, Placement, Principal, Retention, TopicName};
use tokio::runtime::{Handle, Runtime};
use tokio::sync::watch;
use wasmtime_wasi::HostWallClock;

/// The author no declaration places.
const STRANGER: &str = "stranger";

/// The host of the logs that keep no store.
const CLIENT: &str = "client";

/// The topics the declaration grants: `writer` produces each, and `reader` reads each.
const TOPICS: [&str; 5] = [
    "test:notes",
    "test:marks",
    "test:runs",
    "test:states",
    "test:lines",
];

/// Returns the name `text`.
fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

/// Returns the id of `host`, derived from the test's seed.
fn host_id(host: &str) -> identity::Id<identity::Host> {
    let root = Seed::<Root>::from_hex(&"07".repeat(32)).expect("a seed");
    root.child(&name("test")).child(&name(host)).id()
}

/// Returns the id of the endpoint of `host`.
fn id(host: &str) -> EndpointId {
    host_id(host).into()
}

/// Returns the declaration of `hosts`, each with its id, whose store hosts are `stores`, and
/// which places `writer` and `reader` on every host.
fn declaration(hosts: &[String], stores: &[String]) -> Arc<Declaration> {
    let every: Vec<Name> = hosts.iter().map(|host| name(host)).collect();
    let placed = |how: Use| Component {
        source: Source::Native,
        world: World::default(),
        hosts: every.clone(),
        hostnames: Vec::new(),
        settings: BTreeMap::new(),
        grants: Grants {
            topics: TOPICS
                .iter()
                .map(|text| (topic(text), BTreeSet::from([how])))
                .collect(),
            ..Grants::default()
        },
        memory: 0,
    };
    let listed = |host: &String| {
        let listed = Host {
            id: host_id(host),
            platform: Platform::X86_64Linux,
            system: None,
            machine: None,
            objects: None,
            hostnames: BTreeMap::new(),
        };
        (name(host), listed)
    };
    Arc::new(Declaration {
        locket: name("test"),
        serial: 1,
        hosts: hosts.iter().map(listed).collect(),
        logs: stores.iter().map(|store| name(store)).collect(),
        objects: stores.iter().map(|store| name(store)).collect(),
        builders: Vec::new(),
        edges: Vec::new(),
        components: BTreeMap::from([
            (name("writer"), placed(Use::Produce)),
            (name("reader"), placed(Use::Read)),
        ]),
        topics: BTreeMap::new(),
    })
}

/// Returns the component `name` on the host [`CLIENT`].
fn by(name: &str) -> Principal {
    on(name, CLIENT)
}

/// Returns the component `reader` on the host of `log`'s author, which `log` vouches for.
fn reader(log: &Log) -> Principal {
    let host = log
        .author()
        .placement()
        .expect("a component's log")
        .host
        .as_str();
    on("reader", host)
}

/// Returns the component `name` on `host`.
fn on(name: &str, host: &str) -> Principal {
    Principal::Component(Placement {
        component: name.parse::<Name>().expect("a name"),
        host: host.parse().expect("a name"),
    })
}

/// A wall clock the test sets: the milliseconds since the Unix epoch it holds.
struct Millis(Arc<AtomicU64>);

impl HostWallClock for Millis {
    fn resolution(&self) -> Duration {
        Duration::from_millis(1)
    }

    fn now(&self) -> Duration {
        Duration::from_millis(self.0.load(Ordering::SeqCst))
    }
}

/// A server, the runtime it runs on, and its host's endpoint.
type Running = (Arc<Server>, Handle, net::Endpoint);

/// Serves each stream that arrives at `endpoint` with `server`, with the `log` of the host of
/// `hosts` whose id opened it as the sender, as a kernel names it; answers no message.
async fn serve(endpoint: net::Endpoint, server: Arc<Server>, hosts: Vec<String>) {
    while let Some(incoming) = endpoint.accept().await {
        let net::Incoming::BiStream { peer, stream, .. } = incoming else {
            continue;
        };
        let host = hosts.iter().find(|host| id(host) == peer);
        let from = host.map_or(Principal::Anonymous, |host| on("log", host));
        let server = server.clone();
        tokio::spawn(async move { server.serve(from, stream).await });
    }
}

/// The pairs of one keyspace, in order.
type Pairs = Vec<(Vec<u8>, Vec<u8>)>;

/// What a store holds on disk: the generation of its events, which each snapshot it installs
/// moves, the id of the last entry it applied, and the contents of each keyspace of events and
/// of keys that holds any.
#[derive(Debug, PartialEq, Eq)]
struct Held {
    generation: u64,
    applied: Option<Vec<u8>>,
    keyspaces: BTreeMap<String, Pairs>,
}

impl Held {
    /// Returns the offsets of the events of `topic` the store holds.
    fn offsets(&self, topic: &TopicName) -> Vec<u64> {
        let keyspace = format!("topic.{topic}");
        let events = self.keyspaces.get(&keyspace).map_or(&[][..], Vec::as_slice);
        events
            .iter()
            .map(|(key, _)| u64::from_be_bytes(key.as_slice().try_into().expect("an offset")))
            .collect()
    }
}

/// Servers in one process, the runtime the test drives them from, and the clock they share.
struct Cluster {
    /// The hosts that run a server.
    hosts: Vec<String>,
    /// The hosts that run a server, and [`CLIENT`].
    listed: Vec<String>,
    network: net::Network,
    /// The declaration every server follows, whose store hosts are [`Cluster::hosts`].
    declaration: Arc<Declaration>,
    servers: Mutex<HashMap<String, Running>>,
    root: tempfile::TempDir,
    clock: Arc<AtomicU64>,
    runtimes: Mutex<HashMap<String, Runtime>>,
    client: Runtime,
    configuration: Mutex<Configuration>,
    /// How many entries each server applies between snapshots, where not the log's own.
    snapshots: Option<u64>,
}

impl Cluster {
    /// Starts a server of each of `hosts`, and configures them with `members`, as the locket's
    /// first declaration where `initialise`; later configurations do not initialise.
    fn new(hosts: &[&str], members: &[&str], initialise: bool) -> Cluster {
        Cluster::with(hosts, members, initialise, None)
    }

    /// Starts and configures servers as [`Cluster::new`] does, each of which snapshots and
    /// purges its log every `entries` entries.
    fn snapshotting(hosts: &[&str], members: &[&str], entries: u64) -> Cluster {
        Cluster::with(hosts, members, true, Some(entries))
    }

    /// Starts and configures servers as [`Cluster::new`] does, snapshotting as `snapshots`
    /// says.
    fn with(hosts: &[&str], members: &[&str], initialise: bool, snapshots: Option<u64>) -> Cluster {
        let hosts: Vec<String> = hosts.iter().map(|&host| host.to_owned()).collect();
        let mut listed = hosts.clone();
        listed.push(CLIENT.to_owned());
        let cluster = Cluster {
            declaration: declaration(&listed, &hosts),
            hosts,
            listed,
            network: net::Network::new(0),
            servers: Mutex::default(),
            root: tempfile::tempdir().expect("a directory"),
            clock: Arc::new(AtomicU64::new(1_000_000)),
            runtimes: Mutex::default(),
            client: runtime(),
            configuration: Mutex::default(),
            snapshots,
        };
        for host in &cluster.hosts {
            cluster.start(host);
        }
        cluster.configure(Configuration {
            members: members.iter().map(|&member| member.to_owned()).collect(),
            topics: BTreeMap::new(),
            initialise,
        });
        cluster
            .configuration
            .lock()
            .expect("the configuration")
            .initialise = false;
        cluster
    }

    /// Opens the server of `host` from its directory, on a runtime of its own, served on the
    /// host's endpoint.
    fn start(&self, host: &str) {
        let runtime = runtime();
        let endpoint = self.network.endpoint(id(host));
        let followed = watch::channel(Some(self.declaration.clone())).1;
        let clock: Arc<dyn HostWallClock + Send + Sync> = Arc::new(Millis(self.clock.clone()));
        let dir = self.root.path().join(host);
        let opened = runtime.block_on(async {
            let endpoint = endpoint.clone();
            match self.snapshots {
                None => Server::open(&dir, host, endpoint, followed, clock).await,
                Some(entries) => {
                    Server::open_snapshotting(&dir, host, endpoint, followed, clock, entries).await
                }
            }
        });
        let server = Arc::new(opened.expect("the server opens"));
        runtime.spawn(serve(endpoint.clone(), server.clone(), self.listed.clone()));
        let entry = (server, runtime.handle().clone(), endpoint);
        self.servers
            .lock()
            .expect("the servers")
            .insert(host.to_owned(), entry);
        self.runtimes
            .lock()
            .expect("the runtimes")
            .insert(host.to_owned(), runtime);
    }

    /// Loses the server of `host`: closes its endpoint, and drops it and every task of its
    /// runtime.
    fn stop(&self, host: &str) {
        let server = self.servers.lock().expect("the servers").remove(host);
        if let Some((_, _, endpoint)) = &server {
            self.run(endpoint.close());
        }
        drop(server);
        let runtime = self.runtimes.lock().expect("the runtimes").remove(host);
        drop(runtime);
    }

    /// Partitions `host` from every other host of the declaration.
    fn cut(&self, host: &str) {
        for other in self.listed.iter().filter(|other| *other != host) {
            self.network.partition(id(host), id(other));
        }
    }

    /// Heals the partitions of `host` from every other host of the declaration.
    fn heal(&self, host: &str) {
        for other in self.listed.iter().filter(|other| *other != host) {
            self.network.heal(id(host), id(other));
        }
    }

    /// Loses the server of `host` and its directory, then opens it again from an empty one.
    fn wipe(&self, host: &str) {
        self.stop(host);
        let dir = self.root.path().join(host);
        std::fs::remove_dir_all(dir).expect("the directory is removed");
        self.restart(host);
    }

    /// Opens the server of `host` again, and configures it as the others are.
    fn restart(&self, host: &str) {
        self.start(host);
        let configuration = self
            .configuration
            .lock()
            .expect("the configuration")
            .clone();
        self.configure_hosts(&[host.to_owned()], &configuration);
    }

    /// Configures every server with `configuration` at once, as each host's kernel does.
    fn configure(&self, configuration: Configuration) {
        *self.configuration.lock().expect("the configuration") = configuration.clone();
        let hosts = self.running();
        self.configure_hosts(&hosts, &configuration);
    }

    /// Returns the hosts whose server runs.
    fn running(&self) -> Vec<String> {
        let servers = self.servers.lock().expect("the servers");
        servers.keys().cloned().collect()
    }

    /// Configures the servers of `hosts` with `configuration` at once.
    fn configure_hosts(&self, hosts: &[String], configuration: &Configuration) {
        let tasks: Vec<_> = hosts
            .iter()
            .map(|host| {
                let (server, runtime) = self.server(host);
                let configuration = configuration.clone();
                runtime.spawn(async move { server.configure(configuration).await })
            })
            .collect();
        for task in tasks {
            match self.run(task).expect("the configuration ran") {
                Ok(()) => {}
                Err(error) if error.is_transient() => {}
                Err(error) => panic!("failed to configure: {error}"),
            }
        }
    }

    /// Returns the server of `host` and its runtime.
    fn server(&self, host: &str) -> (Arc<Server>, Handle) {
        let servers = self.servers.lock().expect("the servers");
        let (server, runtime, _) = servers.get(host).expect("a server of the host");
        (server.clone(), runtime.clone())
    }

    /// Returns the client of the server of `host`.
    fn local(&self, host: &str) -> Log {
        self.server(host).0.log(on("writer", host))
    }

    /// Returns the log of [`CLIENT`], which runs no store, following `declaration`.
    fn following(&self, declaration: Arc<Declaration>) -> Log {
        let endpoint = self.network.endpoint(id(CLIENT));
        let followed = watch::channel(Some(declaration)).1;
        Log::new(by("writer"), endpoint, followed)
    }

    /// Returns the log of a host that runs no store.
    fn log(&self) -> Log {
        self.following(self.declaration.clone())
    }

    /// Returns the log of a host that runs no store and knows only the store host `store`.
    fn reaching(&self, store: &str) -> Log {
        self.following(declaration(&self.listed, &[store.to_owned()]))
    }

    /// Runs `future` on the test's runtime.
    fn run<F: Future>(&self, future: F) -> F::Output {
        self.client.block_on(future)
    }

    /// Returns what `attempt` returns once it returns other than a transient error.
    ///
    /// # Panics
    ///
    /// Panics if it returns another error, or a transient one for 30 seconds.
    fn until<T>(&self, mut attempt: impl FnMut() -> log::Result<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match attempt() {
                Ok(value) => return value,
                Err(error) if error.is_transient() && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(error) => panic!("failed: {error}"),
            }
        }
    }

    /// Appends `puts` through `log` once a store leads, and returns their offsets.
    fn append(&self, log: &Log, puts: Vec<Put>) -> std::ops::Range<Offset> {
        self.until(|| self.run(log.append(puts.clone())))
    }

    /// Returns every event of `topic` through `log` once a store leads.
    fn events(&self, log: &Log, topic: &TopicName) -> Vec<Record> {
        self.until(|| {
            self.run(
                log.by(reader(log))
                    .range(topic, Offset::default(), usize::MAX),
            )
        })
    }

    /// Stops every server, returns what each holds on disk, and starts them again.
    fn held(&self) -> BTreeMap<String, Held> {
        let hosts = self.running();
        for host in &hosts {
            self.stop(host);
        }
        let held = hosts
            .iter()
            .map(|host| (host.clone(), inspect(&self.root.path().join(host))))
            .collect();
        for host in &hosts {
            self.start(host);
        }
        let configuration = self
            .configuration
            .lock()
            .expect("the configuration")
            .clone();
        self.configure_hosts(&hosts, &configuration);
        held
    }

    /// Returns what `holds` finds true of every store, waiting for each to apply what it is sent.
    ///
    /// # Panics
    ///
    /// Panics if `holds` is not true of every store within 30 seconds.
    fn eventually(
        &self,
        holds: impl Fn(&BTreeMap<String, Held>) -> bool,
    ) -> BTreeMap<String, Held> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let held = self.held();
            if holds(&held) {
                return held;
            }
            assert!(Instant::now() < deadline, "stores never held it: {held:#?}");
        }
    }
}

/// Returns a runtime for one server or for the test.
fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("a runtime")
}

/// Returns what the store in `dir`, which no server holds open, holds: the keyspaces of events
/// and keys of its current generation, by their names without it.
fn inspect(dir: &Path) -> Held {
    let db = fjall::Database::builder(dir.join("store"))
        .open()
        .expect("the store opens");
    let state = db
        .keyspace("state", fjall::KeyspaceCreateOptions::default)
        .expect("the state");
    let generation = state.get("generation").expect("the generation");
    let generation = generation.map_or(0, |bytes| {
        u64::from_be_bytes((&*bytes).try_into().expect("eight bytes"))
    });
    let prefix = format!("{generation}.");
    let mut keyspaces = BTreeMap::new();
    for name in db.list_keyspace_names() {
        let Some(kind) = name.strip_prefix(&prefix) else {
            continue;
        };
        let kind = kind.to_owned();
        let keyspace = db
            .keyspace(&name, fjall::KeyspaceCreateOptions::default)
            .expect("a keyspace");
        let items: Vec<_> = keyspace
            .iter()
            .map(|item| {
                let (key, value) = item.into_inner().expect("an item");
                (key.to_vec(), value.to_vec())
            })
            .collect();
        // A keyspace emptied by retention holds what a missing one does.
        if !items.is_empty() {
            keyspaces.insert(kind, items);
        }
    }
    let applied = state.get("applied").expect("the applied entry");
    Held {
        generation,
        applied: applied.map(|applied| applied.to_vec()),
        keyspaces,
    }
}

/// Returns the topic `text`.
fn topic(text: &str) -> TopicName {
    text.parse().expect("a topic")
}

/// Returns a put of `value` at `key` of `topic`, on condition `when`.
fn put(topic: &TopicName, key: &str, value: &str, when: Option<When>) -> Put {
    Put {
        topic: topic.clone(),
        key: key.to_owned(),
        value: Some(value.as_bytes().to_vec()),
        when,
    }
}

/// Returns a put of `value`, of no key, to `topic`.
fn keyless(topic: &TopicName, value: &str) -> Put {
    Put {
        topic: topic.clone(),
        key: String::new(),
        value: Some(value.as_bytes().to_vec()),
        when: None,
    }
}

/// Returns the offsets of `events`.
fn offsets(events: &[Record]) -> Vec<u64> {
    events.iter().map(|event| u64::from(event.offset)).collect()
}

/// The three hosts of a log.
const HOSTS: [&str; 3] = ["a", "b", "c"];

#[test]
fn an_append_sent_to_a_store_host_the_moment_it_is_configured_is_acknowledged() {
    let cluster = Cluster::new(&["a"], &["a"], true);
    let notes = topic("test:notes");
    let appended = cluster.run(cluster.log().append(vec![put(&notes, "k", "1", None)]));
    let appended = appended.expect("the store waits for its leader");
    let log = cluster.local("a");
    let events = cluster.events(&log, &notes);
    assert_eq!(offsets(&events), [u64::from(appended.start)]);
}

#[test]
fn a_client_that_reaches_only_a_follower_has_its_append_acknowledged() {
    let cluster = Cluster::new(&HOSTS, &HOSTS, true);
    let notes = topic("test:notes");
    // One store leads, so at least two of the three are followers.
    for host in HOSTS {
        let log = cluster.reaching(host);
        let appended = cluster.run(log.append(vec![put(&notes, host, "1", None)]));
        assert!(appended.is_ok(), "through `{host}`: {appended:?}");
    }
    let log = cluster.log();
    assert_eq!(cluster.events(&log, &notes).len(), HOSTS.len());
}

#[test]
fn events_of_every_topic_share_one_order_and_a_batch_is_stored_whole() {
    let cluster = Cluster::new(&HOSTS, &HOSTS, true);
    let log = cluster.log();
    let (notes, marks) = (topic("test:notes"), topic("test:marks"));
    let first = cluster.append(&log, vec![put(&notes, "n", "1", None)]);
    let batch = vec![
        put(&marks, "m", "1", None),
        put(&notes, "n", "2", None),
        put(&marks, "m", "2", None),
    ];
    let second = cluster.append(&log, batch);
    assert_eq!(u64::from(second.start), u64::from(first.end));
    assert_eq!(u64::from(second.end) - u64::from(second.start), 3);
    let start = u64::from(first.start);
    assert_eq!(offsets(&cluster.events(&log, &notes)), [start, start + 2]);
    assert_eq!(
        offsets(&cluster.events(&log, &marks)),
        [start + 1, start + 3]
    );
    let stale = vec![
        put(&marks, "m", "3", None),
        put(&notes, "n", "3", Some(When::Absent)),
    ];
    let refused = cluster.run(log.append(stale));
    assert!(
        matches!(refused, Err(Error::Conflict { index: 1, .. })),
        "{refused:?}"
    );
    assert_eq!(
        offsets(&cluster.events(&log, &marks)),
        [start + 1, start + 3]
    );
}

#[test]
fn an_append_conditional_on_absent_or_at_holds_only_while_the_key_s_newest_event_is_that() {
    let cluster = Cluster::new(&HOSTS, &HOSTS, true);
    let log = cluster.log();
    let runs = topic("test:runs");
    let claimed = cluster.append(&log, vec![put(&runs, "job", "a", Some(When::Absent))]);
    let again = cluster.run(log.append(vec![put(&runs, "job", "b", Some(When::Absent))]));
    let newest = Some(claimed.start);
    assert!(matches!(again, Err(Error::Conflict { index: 0, newest: found }) if found == newest));
    let at = |offset| Some(When::At(offset));
    let moved = cluster.append(&log, vec![put(&runs, "job", "c", at(claimed.start))]);
    let stale = cluster.run(log.append(vec![put(&runs, "job", "d", at(claimed.start))]));
    assert!(
        matches!(stale, Err(Error::Conflict { index: 0, .. })),
        "{stale:?}"
    );
    let removal = Put {
        value: None,
        ..put(&runs, "job", "", at(moved.start))
    };
    cluster.append(&log, vec![removal]);
    cluster.append(&log, vec![put(&runs, "job", "e", Some(When::Absent))]);
    let newest = cluster.until(|| cluster.run(log.by(reader(&log)).get(&runs, "job")));
    assert_eq!(newest.and_then(|event| event.value), Some(b"e".to_vec()));
}

#[test]
fn an_acknowledged_event_survives_the_leader_s_loss_and_a_new_leader_is_chosen_without_help() {
    let cluster = Cluster::new(&HOSTS, &HOSTS, true);
    let log = cluster.log();
    let notes = topic("test:notes");
    let mut acknowledged = Vec::new();
    // Each store is lost in turn, so the store that leads is lost at least once.
    for host in HOSTS {
        let offsets = cluster.append(&log, vec![put(&notes, host, "before", None)]);
        acknowledged.push(u64::from(offsets.start));
        cluster.stop(host);
        let offsets = cluster.append(&log, vec![put(&notes, host, "after", None)]);
        acknowledged.push(u64::from(offsets.start));
        assert_eq!(offsets_of(&cluster, &log, &notes), acknowledged);
        cluster.restart(host);
    }
}

/// Returns the offsets of the events of `topic` through `log`.
fn offsets_of(cluster: &Cluster, log: &Log, topic: &TopicName) -> Vec<u64> {
    offsets(&cluster.events(log, topic))
}

#[test]
fn a_store_cut_off_answers_a_transient_error_and_holds_every_event_once_healed() {
    let cluster = Cluster::new(&HOSTS, &HOSTS, true);
    let log = cluster.log();
    let notes = topic("test:notes");
    let mut acknowledged = vec![u64::from(
        cluster
            .append(&log, vec![put(&notes, "k", "1", None)])
            .start,
    )];
    cluster.cut("c");
    let cut = cluster.local("c");
    let answer = cluster.run(cut.append(vec![put(&notes, "k", "2", None)]));
    assert!(
        answer.as_ref().is_err_and(Error::is_transient),
        "{answer:?}"
    );
    let read = cluster.run(cut.by(reader(&cut)).range(&notes, Offset::default(), 10));
    assert!(read.as_ref().is_err_and(Error::is_transient), "{read:?}");
    for value in ["3", "4"] {
        acknowledged.push(u64::from(
            cluster
                .append(&log, vec![put(&notes, "k", value, None)])
                .start,
        ));
    }
    cluster.heal("c");
    cluster.eventually(|held| {
        let offsets = held["c"].offsets(&notes);
        acknowledged.iter().all(|offset| offsets.contains(offset))
    });
}

#[test]
fn a_log_of_one_store_grows_to_three_by_configure_and_each_holds_every_event() {
    let cluster = Cluster::new(&HOSTS, &["a"], true);
    let log = cluster.local("a");
    let notes = topic("test:notes");
    let mut acknowledged = Vec::new();
    for value in ["1", "2", "3"] {
        acknowledged.push(u64::from(
            cluster
                .append(&log, vec![put(&notes, "k", value, None)])
                .start,
        ));
    }
    cluster.configure(Configuration {
        members: HOSTS.map(String::from).to_vec(),
        topics: BTreeMap::new(),
        initialise: false,
    });
    acknowledged.push(u64::from(
        cluster
            .append(&log, vec![put(&notes, "k", "4", None)])
            .start,
    ));
    cluster.eventually(|held| {
        HOSTS.iter().all(|host| {
            held.get(*host)
                .is_some_and(|held| held.offsets(&notes) == acknowledged)
        })
    });
}

#[test]
fn a_store_reopened_from_its_directory_holds_what_it_acknowledged() {
    let cluster = Cluster::new(&["a"], &["a"], true);
    let notes = topic("test:notes");
    let mut acknowledged = Vec::new();
    for value in ["1", "2", "3"] {
        let log = cluster.local("a");
        acknowledged.push(u64::from(
            cluster
                .append(&log, vec![put(&notes, "k", value, None)])
                .start,
        ));
    }
    cluster.stop("a");
    cluster.restart("a");
    let log = cluster.local("a");
    let events = cluster.events(&log, &notes);
    assert_eq!(offsets(&events), acknowledged);
    assert_eq!(
        events.last().and_then(|event| event.value.clone()),
        Some(b"3".to_vec())
    );
}

#[test]
fn keep_newest_leaves_each_key_s_newest_event_and_keep_period_leaves_the_events_of_the_period() {
    let cluster = Cluster::new(&HOSTS, &HOSTS, true);
    let log = cluster.log();
    let (states, lines) = (topic("test:states"), topic("test:lines"));
    let x1 = cluster.append(
        &log,
        vec![put(&states, "x", "1", None), put(&states, "y", "1", None)],
    );
    let x2 = cluster.append(&log, vec![put(&states, "x", "2", None)]);
    let old = cluster.append(&log, vec![keyless(&lines, "old")]);
    cluster.clock.fetch_add(10_000, Ordering::SeqCst);
    let new = cluster.append(&log, vec![keyless(&lines, "new")]);
    let mut configuration = cluster
        .configuration
        .lock()
        .expect("the configuration")
        .clone();
    configuration.topics = BTreeMap::from([
        (states.clone(), Retention::Compact),
        (lines.clone(), Retention::Period(5)),
    ]);
    cluster.configure(configuration);
    let y = u64::from(x1.start) + 1;
    assert_eq!(
        offsets_of(&cluster, &log, &states),
        [y, u64::from(x2.start)]
    );
    assert_eq!(offsets_of(&cluster, &log, &lines), [u64::from(new.start)]);
    assert!(old.start < new.start);
    let x3 = cluster.append(
        &log,
        vec![put(&states, "x", "3", None), keyless(&states, "line")],
    );
    let x3 = u64::from(x3.start);
    assert_eq!(offsets_of(&cluster, &log, &states), [y, x3, x3 + 1]);
}

#[test]
fn a_wiped_store_that_returns_under_its_name_rejoins_and_holds_every_event() {
    let cluster = Cluster::new(&HOSTS, &HOSTS, true);
    let log = cluster.log();
    let notes = topic("test:notes");
    let mut acknowledged = Vec::new();
    // The first member is wiped: with no declaration to initialise, it waits to be added.
    for (host, value) in [("a", "1"), ("c", "2")] {
        let offsets = cluster.append(&log, vec![put(&notes, value, value, None)]);
        acknowledged.push(u64::from(offsets.start));
        cluster.wipe(host);
        let offsets = cluster.append(&log, vec![put(&notes, host, value, None)]);
        acknowledged.push(u64::from(offsets.start));
        assert_eq!(offsets_of(&cluster, &log, &notes), acknowledged);
        cluster.eventually(|held| {
            HOSTS.iter().all(|host| {
                held.get(*host)
                    .is_some_and(|held| held.offsets(&notes) == acknowledged)
            })
        });
    }
}

#[test]
fn a_store_that_joins_after_the_log_is_snapshotted_and_purged_holds_every_event_the_topics_keep() {
    let cluster = Cluster::snapshotting(&HOSTS, &["a", "b"], 10);
    let log = cluster.log();
    let (states, notes) = (topic("test:states"), topic("test:notes"));
    let append = |rounds: std::ops::Range<u32>| {
        for round in rounds {
            let (key, value) = ((round % 5).to_string(), round.to_string());
            let puts = vec![
                put(&states, &key, &value, None),
                put(&notes, &value, &value, None),
            ];
            cluster.append(&log, puts);
        }
    };
    append(0..30);
    let mut configuration = cluster
        .configuration
        .lock()
        .expect("the configuration")
        .clone();
    configuration.topics = BTreeMap::from([(states.clone(), Retention::Compact)]);
    cluster.configure(configuration.clone());
    // The leader proposes what a topic keeps in its own round, within a second of `configure`.
    let deadline = Instant::now() + Duration::from_secs(30);
    while offsets_of(&cluster, &log, &states).len() != 5 {
        assert!(Instant::now() < deadline, "the topic never kept the newest");
        std::thread::sleep(Duration::from_millis(100));
    }
    append(30..60);
    let kept_states = offsets_of(&cluster, &log, &states);
    let kept_notes = offsets_of(&cluster, &log, &notes);
    assert_eq!((kept_states.len(), kept_notes.len()), (5, 60));
    configuration.members = HOSTS.map(String::from).to_vec();
    cluster.configure(configuration);
    // A store that installed a snapshot holds its events in a later generation.
    cluster.eventually(|held| {
        let joined = held.get("c").is_some_and(|joined| joined.generation > 0);
        joined
            && HOSTS.iter().all(|host| {
                held.get(*host).is_some_and(|held| {
                    held.offsets(&states) == kept_states && held.offsets(&notes) == kept_notes
                })
            })
    });
}

#[test]
fn a_store_with_an_empty_directory_and_no_initialise_waits_to_be_added() {
    let cluster = Cluster::new(&HOSTS, &HOSTS, false);
    let log = cluster.log();
    let notes = topic("test:notes");
    for _ in 0..3 {
        let waiting = cluster.run(log.append(vec![put(&notes, "k", "1", None)]));
        assert!(
            waiting.as_ref().is_err_and(Error::is_transient),
            "{waiting:?}"
        );
        std::thread::sleep(Duration::from_secs(1));
    }
    let mut configuration = cluster
        .configuration
        .lock()
        .expect("the configuration")
        .clone();
    configuration.initialise = true;
    cluster.configure(configuration);
    let appended = cluster.append(&log, vec![put(&notes, "k", "1", None)]);
    assert_eq!(
        offsets_of(&cluster, &log, &notes),
        [u64::from(appended.start)]
    );
}

#[test]
fn a_subscription_yields_the_events_held_then_live_then_each_event_appended() {
    let cluster = Cluster::new(&HOSTS, &HOSTS, true);
    let log = cluster.log();
    let notes = topic("test:notes");
    let first = cluster.append(&log, vec![put(&notes, "k", "1", None)]);
    let (live, waiting) = {
        let (log, notes) = (log.clone(), notes.clone());
        let (live, told) = tokio::sync::oneshot::channel();
        let waiting = cluster.client.spawn(async move {
            let subscriber = log.by(reader(&log));
            let mut events = std::pin::pin!(subscriber.subscribe(&notes, Offset::default()));
            let mut items = Vec::new();
            let mut live = Some(live);
            while items.len() < 3 {
                let item = events.next().await.expect("an item").expect("no error");
                if item == Item::Live
                    && let Some(live) = live.take()
                {
                    let _told = live.send(());
                }
                items.push(item);
            }
            items
        });
        (told, waiting)
    };
    cluster
        .run(async { tokio::time::timeout(Duration::from_secs(30), live).await })
        .expect("live in time")
        .expect("the subscription");
    assert!(!waiting.is_finished());
    let second = cluster.append(&log, vec![put(&notes, "k", "2", None)]);
    let items = cluster.run(async { tokio::time::timeout(Duration::from_secs(30), waiting).await });
    let items = items.expect("each item in time").expect("the task");
    let offsets: Vec<_> = items
        .iter()
        .map(|item| match item {
            Item::Record(event) => Some(event.offset),
            Item::Live => None,
        })
        .collect();
    assert_eq!(offsets, [Some(first.start), None, Some(second.start)]);
}

#[test]
fn an_author_the_admit_refuses_is_answered_refused() {
    let cluster = Cluster::new(&HOSTS, &HOSTS, true);
    let log = cluster.log();
    let notes = topic("test:notes");
    cluster.append(&log, vec![put(&notes, "k", "1", None)]);
    let append = cluster.run(
        log.by(by(STRANGER))
            .append(vec![put(&notes, "k", "2", None)]),
    );
    assert!(matches!(append, Err(Error::Refused { .. })), "{append:?}");
    let read = cluster.run(log.by(by(STRANGER)).get(&notes, "k"));
    assert!(matches!(read, Err(Error::Refused { .. })), "{read:?}");
}

#[test]
fn two_stores_that_applied_the_same_entries_hold_the_same_events() {
    let cluster = Cluster::new(&HOSTS, &HOSTS, true);
    let log = cluster.log();
    let (notes, marks) = (topic("test:notes"), topic("test:marks"));
    for round in 0..20 {
        let value = round.to_string();
        let batch = vec![
            put(&notes, "k", &value, None),
            put(&marks, &value, &value, None),
        ];
        cluster.append(&log, batch);
        let conflicting = vec![put(&notes, "k", &value, Some(When::Absent))];
        let conflict = cluster.run(log.append(conflicting));
        assert!(
            matches!(conflict, Err(Error::Conflict { .. })),
            "{conflict:?}"
        );
        cluster.clock.fetch_add(100, Ordering::SeqCst);
    }
    let mut configuration = cluster
        .configuration
        .lock()
        .expect("the configuration")
        .clone();
    configuration.topics = BTreeMap::from([(notes.clone(), Retention::Compact)]);
    cluster.configure(configuration);
    let held = cluster.eventually(|held| {
        let applied: HashSet<_> = held.values().map(|held| &held.applied).collect();
        applied.len() == 1
    });
    let first = &held["a"];
    assert_eq!(first.offsets(&marks).len(), 20);
    for host in ["b", "c"] {
        assert_eq!(&held[host], first, "{host}");
    }
}
