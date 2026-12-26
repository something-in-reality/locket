//! The runtime on the real log, in a process that is killed at random, compared with real time.
//!
//! Each visit of the counter returns another number, so the numbers in the responses show whether
//! the calls are strictly serializable. `SEED=7` runs one history, and `SEEDS=100` runs that many.

#![expect(clippy::unwrap_used, reason = "a test panics if it fails")]

#[expect(dead_code, reason = "no months pass here")]
#[path = "../../log/tests/support/mod.rs"]
mod bucket;
mod stand;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::future::join_all;
use locket_core::{App, AppName, Argument, Author, Configuration, Event, Key, Log, Signed};
use locket_log::{Local, Store};
use locket_runtime::Runtime;
use rand::{RngExt as _, SeedableRng as _, rngs::SmallRng};
use tokio::{runtime::Builder, select, time::sleep};

use bucket::{Bucket, Objects};
use stand::{Script, app, component, deploy, host, key, seeds};

/// What the visitors know.
#[derive(Default)]
struct History {
    /// The number of visits that have begun.
    begun: u32,
    responses: usize,
    /// The numbers in the responses to visits.
    visits: BTreeSet<u32>,
    /// The greatest number in a response.
    last: u32,
}

/// Visits the counter, or only looks at it, again and again.
async fn visit(
    counter: &locket_runtime::App<Local, Script>,
    history: &Mutex<History>,
    mut rng: SmallRng,
) {
    loop {
        sleep(Duration::from_millis(rng.random_range(0..60))).await;
        let is_look = rng.random_bool(0.6);
        let before = {
            let mut history = history.lock().unwrap();
            history.begun += u32::from(!is_look);
            history.last
        };
        let mut request = http::Request::default();
        *request.uri_mut() = if is_look { "/count" } else { "/" }.parse().unwrap();
        let response = counter.respond(request).await;
        assert_eq!(response.status(), 200);
        let text = std::str::from_utf8(response.body()).unwrap();
        let (count, copy) = text.split_once(' ').unwrap();
        assert_eq!(count, copy, "a response has parts of two states");

        let count = count.parse::<u32>().unwrap();
        let mut history = history.lock().unwrap();
        history.responses += 1;
        assert!(count <= history.begun, "the visit {count} has not begun");
        if is_look {
            assert!(count >= before, "the count is {count} after a response with {before}");
        } else {
            assert!(count > before, "the visit {count} began after a response with {before}");
            assert!(history.visits.insert(count), "two visits have the number {count}");
        }
        history.last = history.last.max(count);
    }
}

/// Opens the log, and serves visitors until the process is killed.
async fn process(bucket: &Bucket, declared: &App, history: &Mutex<History>, mut rng: SmallRng) {
    let store = loop {
        match Store::open(Arc::new(bucket.clone())).await {
            Ok(store) => break store,
            Err(_) => sleep(Duration::from_millis(100)).await,
        }
    };
    let counter = load(&store, declared).await;
    let visitors = (0..5).map(|_| visit(&counter, history, SmallRng::seed_from_u64(rng.random())));
    select! {
        _ = join_all(visitors.collect::<Vec<_>>()) => {}
        // The storage has failed.
        _ = store.closed() => {}
    }
}

async fn load(store: &Store, declared: &App) -> locket_runtime::App<Local, Script> {
    let log = store.log(Author::Host(host("server")));
    let configuration: Event =
        log.read(&[Key::of::<Signed<Configuration>>("")], None).await.events.remove(0);
    let runtime = Runtime::new(host("server"), key(&host("server")), log, Script::default());
    runtime.load(app("counter"), declared, &configuration).await.unwrap()
}

/// Deploys the counter, serves it by a few processes, one after another, and counts at the end.
/// Returns the number of responses, which is 0 if each process has ended too early.
async fn run(seed: u64) -> usize {
    let mut rng = SmallRng::seed_from_u64(seed);
    let objects = Arc::new(Objects::default());
    let store = Store::open(Arc::new(Bucket::new(&objects, 0..1, 0))).await.unwrap();
    let log = store.log(Author::Locket);
    let declared = App {
        hosts: [host("server")].into(),
        component: log.store(component("counter")).await.unwrap(),
        arguments: [("address".to_owned(), Argument::Setting("example.org".into()))].into(),
    };
    deploy(&log, &BTreeMap::<AppName, _>::from([(app("counter"), declared.clone())])).await;

    // The component remains compiled.
    let _counter = load(&store, &declared).await;

    let history = Mutex::default();
    for _ in 0..rng.random_range(2..5) {
        let bucket = Bucket::new(&objects, 5..60, rng.random());
        let rng_of_process = SmallRng::seed_from_u64(rng.random());
        select! {
            () = process(&bucket, &declared, &history, rng_of_process) => {}
            () = sleep(Duration::from_millis(rng.random_range(500..3000))) => {}
        }
        bucket.killed.set(()).unwrap();
    }

    let store = Store::open(Arc::new(Bucket::new(&objects, 0..1, 0))).await.unwrap();
    let counter = load(&store, &declared).await;
    let response = counter.respond(http::Request::default()).await;
    let text = std::str::from_utf8(response.body()).unwrap();
    let count = text.split(' ').next().unwrap().parse::<u32>().unwrap() - 1;
    let history = history.into_inner().unwrap();
    assert!((history.last..=history.begun).contains(&count), "{count} visits are in the log");
    history.responses
}

// r[log.durable] r[app.consistent]
#[test]
fn web_requests_are_strictly_serializable_when_the_log_host_fails() {
    let run = |seed| {
        let runtime = Builder::new_current_thread().enable_all().start_paused(true).build();
        runtime.unwrap().block_on(run(seed))
    };
    let responses = seeds(30).map(run).collect::<Vec<_>>();
    let empty = responses.iter().filter(|responses| **responses == 0).count();
    let (histories, responses) = (responses.len(), responses.iter().sum::<usize>());
    println!("{responses} responses in {histories} histories, of which {empty} are empty");
    assert!(histories < 30 || responses > 10 * histories, "there are {responses} responses");
}
