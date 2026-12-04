//! The log's seat in a locket in one process ([`Locket`]): hosts `a` and `b` hold the store, the
//! first named holds the log, and `a` builds. Each scenario declares the locket as `deploy` does
//! ([`Published`]): it composes each host's system, adds its derivation's closure to a store in
//! memory that it serves, and appends the `Declaration` conditional on the newest.

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::time::Duration;

use identity::{EndpointId, Name};
use iroh::protocol::Router;
use iroh_blobs::api::TempTag;
use log::server::{Asked, Mode, Server};
use log::{Batch, Log, Payload, Record};
use nix::Daemon;
use nix::test_utils::Store;
use protocol::admission::Client;
use protocol::process::Process;
use protocol::{Build, Declaration, Deploy, Roles, Status, Topology};

use crate::test_utils::{BACKOFF, Composed, Locket, WAIT, eventually, loopback, scenario, settle};

/// The locket's name.
const LOCKET: &str = "test";

/// Returns the topology of the locket with `log` named first in `store`, so it holds the log, and
/// what each host's system is composed of: `b`'s lists the module `extra` when `extra` holds.
fn declared(locket: &Locket, log: &str, extra: bool) -> (Topology, BTreeMap<Name, Composed>) {
    let name = |host: &str| host.parse::<Name>().expect("a name");
    let ids = (locket.hosts.iter()).map(|(host, node)| (name(host), node.id));
    let other = if log == "a" { "b" } else { "a" };
    let roles = Roles::new(vec![name(log), name(other)], vec![name("a")]).expect("the roles");
    let topology = Topology::new(ids.collect(), roles).expect("a topology");
    let composed = topology.hosts().keys().map(|host| {
        let listed = extra && host.as_str() == "b";
        let composed = Composed {
            host: host.to_string(),
            modules: listed
                .then(|| "modules/extra/extra".to_owned())
                .into_iter()
                .collect(),
            process: Process {
                roles: topology.roles().held(host).collect(),
                log: (host.as_str() == log).then(|| locket.seed().seal_log(host)),
                ..Process::default()
            },
        };
        (host.clone(), composed)
    });
    let composed = composed.collect();
    (topology, composed)
}

/// A `Declaration` appended, with the router that serves its closures, from a store in memory
/// that holds them, until the hosts hold them.
struct Published {
    _held: Vec<TempTag>,
    router: Router,
}

impl Published {
    /// Declares `locket` as [`declared`] says, each system composed into `nix`, each derivation's
    /// closure added to a store in memory that an endpoint of the locket's serves, and appends the
    /// `Declaration` conditional on the newest.
    async fn new(locket: &Locket, nix: &Store, log: &str, extra: bool) -> Published {
        let (topology, composed) = declared(locket, log, extra);
        let ids = topology.hosts();
        let endpoint = loopback(&locket.lookup, (Ipv4Addr::LOCALHOST, 0).into());
        let admitted = ids.values().map(|id| EndpointId::from(*id));
        let client = Client::bind(endpoint, locket.seed(), admitted).await;
        let client = client.expect("a client");
        locket.lookup.set_endpoint_info(client.endpoint().addr());
        let store = object::Store::memory(client.endpoint());
        let mut daemon = Daemon::connect(nix.socket()).await.expect("the store");
        let mut builds = BTreeMap::new();
        let mut held = Vec::new();
        for (host, composed) in composed {
            let derivation = composed.derivation(nix);
            let added = closure::add(&store, derivation.drv_path(), &mut daemon).await;
            let (closure, tag) = added.expect("the closure");
            held.push(tag);
            let builder = Some(ids[&"a".parse::<Name>().expect("a name")]);
            let build = Build {
                derivation,
                closure,
                builder,
            };
            builds.insert(ids[&host], build);
        }
        let router = Router::builder(client.endpoint().clone())
            .accept(object::ALPN, store)
            .spawn();
        let record = Declaration::new(topology, builds).expect("a declaration");
        let newest = locket
            .records::<Declaration>()
            .await
            .last()
            .map(|newest| newest.offset);
        // The publisher appends it, so the hosts fetch the closures from it, the author.
        let log = Log::new(client.endpoint().clone(), locket.log().1);
        let committed = log
            .writer()
            .commit(Batch::new().put_after(&record, newest))
            .await;
        committed.expect("the declaration appended");
        Published {
            _held: held,
            router,
        }
    }

    /// Stops serving the closures.
    async fn end(self) {
        self.router.shutdown().await.ok();
    }
}

/// The locket of the seat's scenarios and the store its declarations are composed into.
struct Seat {
    locket: Locket,
    store: Store,
}

impl Seat {
    /// Starts the locket's hosts: `a`, the bootstrap host, on the system that holds the log, as
    /// its own image boots it, and `b` on the base system.
    async fn new(locket: Locket) -> Seat {
        let (_, composed) = declared(&locket, "a", false);
        let a = &locket.hosts["a"];
        let derivation = composed[&"a".parse::<Name>().expect("a name")].derivation(&a.store);
        let mut daemon = Daemon::connect(a.store.socket()).await.expect("a's store");
        let image = derivation
            .build(&mut daemon, &a.dir.join("image"), |_| {})
            .await;
        locket.boot("a", &image.expect("a's own system"));
        locket.boot("b", &Composed::base(&locket.hosts["b"].store));
        locket.start().await;
        let store = Store::serve(&locket.dir().join("nix.sock"));
        Seat { locket, store }
    }

    /// Declares the locket with `log` holding the log, `b` listing `extra` when `extra` holds.
    async fn declare(&self, log: &str, extra: bool) -> Published {
        Published::new(&self.locket, &self.store, log, extra).await
    }

    /// Declares the locket with `log` holding the log, and waits until it converges.
    async fn converge(&self, log: &str, extra: bool) {
        let published = self.declare(log, extra).await;
        self.locket.converged().await;
        published.end().await;
    }

    /// Returns how the log's id answers the test's reader as a follower, within a second.
    async fn asked(&self) -> Asked {
        let log = self.locket.log().1;
        log::server::ask(self.locket.endpoint(), log, Duration::from_secs(1)).await
    }

    /// Returns the mode of the log's store of `host`, whose process is stopped.
    fn mode(&self, host: &str) -> Mode {
        let dir = self.locket.hosts[host].dir.join("state").join("log");
        Server::open(dir, |_, _| true).expect("the store").mode()
    }

    /// Requires `b` to lead the log and `a` to run without the log's seed: once `a` runs without
    /// it, the hand-over over, the locket converges with `b`'s system carrying it, and the log
    /// answers with `a` stopped, holding every record of `before`; `a`'s store follows `b`'s log.
    /// `a` starts again.
    async fn moved_to_b(&self, before: &Held) {
        let hosts = &self.locket.hosts;
        eventually("a to hand the log over", || {
            hosts["a"].composed().process.log.is_none()
        })
        .await;
        self.locket.converged().await;
        assert!(hosts["b"].composed().process.log.is_some());
        hosts["a"].stop().await;
        before.kept_in(&Held::of(&self.locket.log().0).await);
        assert_eq!(self.mode("a"), Mode::Replica);
        hosts["a"].start().await;
    }

    /// Waits until `host`'s store holds every `Declaration`, `Deploy` and `Status` of the log,
    /// each at its offset, with its time and author: `host` stops while its store is read, and
    /// starts again.
    async fn replicated(&self, host: &str) {
        let node = &self.locket.hosts[host];
        let dir = node.dir.join("state").join("log");
        let copied = async {
            loop {
                let held = Held::of(&self.locket.log().0).await;
                node.stop().await;
                let store = Server::open(&dir, |_, _| true).expect("the store");
                let copy = Held::of(&store.client(self.locket.endpoint())).await;
                drop(store);
                node.start().await;
                if copy == held {
                    return;
                }
                tokio::time::sleep(BACKOFF).await;
            }
        };
        tokio::time::timeout(WAIT, copied)
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for `{host}` to hold the log"));
    }
}

/// Runs `scenario` on a converged locket of `a` and `b`, the log on `a`, with the records its log
/// then holds.
async fn seat<F: Future<Output = ()>>(scenario: impl FnOnce(Seat, Held) -> F) {
    self::scenario(async |warnings| {
        let seat = Seat::new(Locket::new(LOCKET, &["a", "b"], &warnings).await).await;
        seat.converge("a", false).await;
        let before = Held::of(&seat.locket.log().0).await;
        scenario(seat, before).await;
    })
    .await;
}

/// The `Declaration`s, `Deploy`s and `Status`es a log holds.
#[derive(Debug, PartialEq)]
struct Held {
    declarations: Vec<Record<Declaration>>,
    deploys: Vec<Record<Deploy>>,
    statuses: Vec<Record<Status>>,
}

impl Held {
    /// Returns every `Declaration`, `Deploy` and `Status` `log` holds.
    async fn of(log: &Log) -> Held {
        async fn all<T: Payload + Clone + Send + Sync + 'static>(log: &Log) -> Vec<Record<T>> {
            let records = log.fold(Vec::<Record<T>>::push).await.expect("the records");
            records.borrow().clone()
        }
        Held {
            declarations: all(log).await,
            deploys: all(log).await,
            statuses: all(log).await,
        }
    }

    /// Requires `after` to hold every record this holds, each at its offset, with its time and
    /// author.
    fn kept_in(&self, after: &Held) {
        assert!(after.declarations.starts_with(&self.declarations));
        assert!(after.deploys.starts_with(&self.deploys));
        assert!(after.statuses.starts_with(&self.statuses));
    }
}

// Each store host after the first keeps a copy of the log: `b` holds every record `a`'s log
// holds; once `a`'s process ends and starts again, `b` follows it again and holds what a second
// declaration appends; naming `b` first then moves the log to it from the copy it holds, and `a`
// keeps a copy of `b`'s.
#[tokio::test]
async fn store_hosts_replicate_the_log() {
    seat(async |seat, _| {
        seat.replicated("b").await;
        seat.locket.hosts["a"].stop().await;
        seat.locket.hosts["a"].start().await;
        seat.converge("a", true).await;
        seat.replicated("b").await;
        let before = Held::of(&seat.locket.log().0).await;
        let published = seat.declare("b", true).await;
        seat.moved_to_b(&before).await;
        published.end().await;
        seat.replicated("a").await;
        seat.locket.quiet(&[]);
    })
    .await;
}

// A declaration that names `b` for the log moves it there: `b` follows `a`'s log into its own
// store, `a` keeps its system until it has handed the log over, and `b` leads it from the end
// marker; every record is on `b` at its offset, every host reports on `b`'s log, and a later
// declaration is appended through it.
#[tokio::test]
async fn moving_the_log() {
    seat(async |seat, before| {
        let published = seat.declare("b", false).await;
        seat.moved_to_b(&before).await;
        published.end().await;
        seat.converge("b", true).await;
        assert!(seat.locket.hosts["b"].composed().lists("extra"));
        seat.locket.quiet(&[]);
    })
    .await;
}

// A move to `b` while `b` is down changes nothing: `a` keeps the log and its system, across a
// restart of its own. Once `b` comes up, the move completes.
#[tokio::test]
async fn moving_the_log_to_a_host_that_is_down() {
    seat(async |seat, before| {
        let a = &seat.locket.hosts["a"];
        let system = a.running();
        seat.locket.hosts["b"].stop().await;
        let published = seat.declare("b", false).await;
        for restarted in [false, true] {
            if restarted {
                a.stop().await;
                a.start().await;
            }
            settle().await;
            assert_eq!(a.running(), system, "restarted: {restarted}");
            assert_eq!(seat.locket.records::<Declaration>().await.len(), 2);
        }
        seat.locket.hosts["b"].start().await;
        seat.moved_to_b(&before).await;
        published.end().await;
        seat.locket.quiet(&[]);
    })
    .await;
}

// `a` is down when `b` first starts on the system that gives it the log's seed: `b`'s store,
// which its process made a replica before switching, waits for the log, so nothing serves it,
// across a restart of `b`; once `a` returns, `b` follows it and the move completes.
#[tokio::test]
async fn moving_the_log_while_its_leader_is_down() {
    seat(async |seat, before| {
        let (a, b) = (&seat.locket.hosts["a"], &seat.locket.hosts["b"]);
        b.pause_next_restart();
        let published = seat.declare("b", false).await;
        eventually("b to switch to the system with the log's seed", || {
            !b.serving() && b.composed().process.log.is_some()
        })
        .await;
        a.stop().await;
        for _ in 0..2 {
            b.start().await;
            settle().await;
            assert_eq!(seat.asked().await, Asked::Unanswered);
            b.stop().await;
        }
        assert_eq!(seat.mode("b"), Mode::Replica);
        b.start().await;
        a.start().await;
        seat.moved_to_b(&before).await;
        published.end().await;
        seat.locket.quiet(&[]);
    })
    .await;
}

// `b` crashes once it leads from the end marker and before it acknowledges it: `a`, whose log has
// ended, serves it to `b` alone and takes no append; `b` starts again, follows `a` to the marker,
// acknowledges it again, and leads, and `a` hands the log over.
#[tokio::test]
async fn follower_crashes_before_it_acknowledges_the_end() {
    seat(async |seat, before| {
        seat.locket.hosts["b"].crash_at("leading from end of log");
        let published = seat.declare("b", false).await;
        seat.moved_to_b(&before).await;
        published.end().await;
        assert!(seat.locket.hosts["b"].crashed());
        seat.locket.quiet(&[
            ("b", "the process crashed"),
            ("b", "Endpoint dropped without calling `Endpoint::close`"),
        ]);
    })
    .await;
}
