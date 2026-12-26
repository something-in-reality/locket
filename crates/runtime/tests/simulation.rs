//! Runs a locket of three hosts and three apps under faults that a seed determines.
//!
//! `SEED=7` runs one seed, and `SEEDS=1000` runs that many.

mod stand;

use std::{
    collections::{BTreeMap, BTreeSet},
    env, io,
    pin::pin,
    sync::{Arc, Mutex},
    task::Poll,
    time::Duration,
};

use bytes::Bytes;
use futures::future::{join, join_all, poll_fn, select};
use jiff::Timestamp;
use locket_core::{
    self as core, AppName, AppendError, Argument, Author, Batch, Connected, Digest, Event, Failed,
    FailedUnit, Handled, Key, Log, Page, Position, Record, Request,
};
use locket_runtime::{App, Outside, Runtime};
use rand::{RngExt, SeedableRng, rngs::StdRng};
use tokio::{
    io::AsyncRead,
    runtime::Builder,
    sync::watch,
    time::{sleep, timeout},
};

use stand::{Count, Locket, Memory, Order, Stock, account, app, host, key, repeat};

/// One of them has the name of an app.
const HOSTS: [&str; 3] = ["sales", "b", "c"];

/// The visitors of each of the two hosts of the counter.
const VISITORS: u32 = 5;

/// The random numbers of a simulation, and what has happened in it.
type Random = Arc<Mutex<(StdRng, Vec<String>)>>;

fn within(random: &Random, range: std::ops::Range<u64>) -> u64 {
    random.lock().expect("no panic").0.random_range(range)
}

fn step(random: &Random, step: String) {
    random.lock().expect("no panic").1.push(step);
}

/// A log whose operations take a random time before and after they happen, and whose pages are
/// short at times.
struct Slow<L>(L, Random);

impl<L> Slow<L> {
    async fn pass(&self, what: String) {
        let time = within(&self.1, 0..8);
        step(&self.1, what);
        if time > 0 {
            sleep(Duration::from_millis(time)).await;
        }
    }
}

impl<L: Log> Log for Slow<L> {
    fn ordered(&self) -> Self {
        Self(self.0.ordered(), self.1.clone())
    }

    async fn read(&self, prefixes: &[Key], after: Option<Position>) -> Page {
        self.pass(format!("read {prefixes:?} after {after:?}")).await;
        let mut page = self.0.read(prefixes, after).await;
        // The log can return the first of many events.
        let first = usize::try_from(within(&self.1, 1..10)).expect("it is small");
        if after.is_some() && first < page.events.len() {
            page.events.truncate(first);
            page.position = page.events[first - 1].position;
        }
        self.pass(format!("a page of {} up to {}", page.events.len(), page.position)).await;
        page
    }

    async fn append(&self, batch: Batch) -> Result<Position, AppendError> {
        self.pass(format!("append {:?}", batch.events.keys())).await;
        let position = self.0.append(batch).await;
        self.pass(format!("appended {position:?}")).await;
        position
    }

    async fn store(&self, contents: impl AsyncRead + Send) -> io::Result<Digest> {
        self.0.store(contents).await
    }

    async fn load(&self, digest: Digest) -> Option<impl AsyncRead + Send> {
        self.0.load(digest).await
    }
}

/// A service that fails before or after it has performed a request.
struct Service {
    random: Random,
    performed: Arc<Mutex<BTreeSet<String>>>,
}

impl Outside for Service {
    async fn send(&self, request: http::Request<Bytes>) -> io::Result<http::Response<Bytes>> {
        sleep(Duration::from_millis(within(&self.random, 1..50))).await;
        let fault = within(&self.random, 0..6);
        if fault == 0 {
            return Err(io::ErrorKind::ConnectionRefused.into());
        }
        step(&self.random, format!("perform {} {fault}", request.uri()));
        let key = request.headers()["idempotency-key"].to_str().expect("text").to_owned();
        self.performed.lock().expect("no panic").insert(key);
        let status = match fault {
            1 => return Err(io::ErrorKind::ConnectionReset.into()),
            2 => 503,
            3 => 422,
            _ => 200,
        };
        Ok(http::Response::builder().status(status).body(Bytes::new()).expect("a response"))
    }

    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn seed(&self) -> [u8; 32] {
        let seed = [0; 32].map(|_: u64| within(&self.random, 0..256));
        seed.map(|byte| u8::try_from(byte).expect("it is a byte"))
    }
}

/// Runs `future` until it has been polled `polls` times, and drops it. Returns its output if it
/// has completed before.
async fn killed_after<T>(polls: u64, future: impl Future<Output = T>) -> Option<T> {
    let mut future = pin!(future);
    let mut left = polls;
    let killed = poll_fn(|context| {
        left -= 1;
        if left == 0 { Poll::Ready(None) } else { future.as_mut().poll(context).map(Some) }
    });
    killed.await
}

/// The end of a simulation.
struct Ended {
    events: Vec<Event>,
    /// The position of each configuration, and the version of `supply` that it contains.
    deployments: Vec<(Position, usize)>,
    /// The idempotency keys of the requests that the service has performed.
    performed: BTreeSet<String>,
    visitors: Visitors,
    steps: Vec<String>,
}

/// The visitors of the counter.
#[derive(Clone, Copy, Default)]
struct Visitors {
    /// Those who have a response.
    answered: u32,
    /// Those who have left before, whose visit may be counted.
    left: u32,
}

/// Asks the counter for a page, and leaves it at times before there is a response.
async fn visit(counter: &App<Slow<Memory>, Service>, random: &Random, visitors: &Mutex<Visitors>) {
    sleep(Duration::from_millis(within(random, 0..100))).await;
    let polls = if within(random, 0..4) == 0 { within(random, 1..12) } else { u64::MAX };
    let response = killed_after(polls, counter.respond(http::Request::default())).await;
    let mut visitors = visitors.lock().expect("no panic");
    match response {
        Some(response) => {
            assert_eq!(response.status(), 200);
            visitors.answered += 1;
        }
        None => visitors.left += 1,
    }
}

/// Orders an item. At times, a person has counted its stock just before.
async fn order(locket: &Locket, random: &Random, number: u32) {
    let small = |range| u32::try_from(within(random, range)).expect("it is small");
    let item = if small(0..2) == 0 { "apple" } else { "pear" };
    if small(0..4) == 0 {
        locket.publish(item, Some(&Stock { quantity: small(0..6) })).await;
    }
    let order = Order { item: item.to_owned(), quantity: small(0..4) };
    locket.publish(&format!("{number:02}"), Some(&order)).await;
}

/// Returns the apps of two configurations, between which `supply` has another version.
///
/// The first version fails at times. The second does not, and handles one more event type.
async fn apps(locket: &Locket) -> [BTreeMap<AppName, core::App>; 2] {
    let payments = ("payments", account(&["b", "sales"]));
    let address = ("address", Argument::Setting("example.org".into()));
    let apps = [
        (app("sales"), locket.app("sales", &["b", "sales"], [payments]).await),
        (app("counter"), locket.app("counter", &["c", "sales"], [address]).await),
    ];
    let supply = ["supply", "buyer"].map(async |version| {
        let supply = (app("supply"), locket.app(version, &["b", "c"], []).await);
        apps.clone().into_iter().chain([supply]).collect()
    });
    let [first, second] = supply;
    [first.await, second.await]
}

/// Runs a locket until every order is settled and every visitor is gone.
async fn simulate(seed: u64) -> Ended {
    let random: Random = Arc::new(Mutex::new((StdRng::seed_from_u64(seed), Vec::new())));
    let performed = Arc::default();
    let visitors = Mutex::new(Visitors::default());
    let locket = Locket::new();
    let versions = apps(&locket).await;
    let unit = FailedUnit { reason: "it is broken".into() };
    locket.publish("sales/mail.service", Some(&unit)).await;
    let configuration = locket.deploy(&versions[0]).await.position;
    let (deployed, current) = watch::channel((configuration, 0));
    let mut deployments = vec![(configuration, 0)];

    let run = async |name: &'static str| {
        let log: Slow<Memory> = Slow(locket.log(name), random.clone());
        let outside = Service { random: random.clone(), performed: Arc::clone(&performed) };
        let runtime =
            Runtime::new(host(name), key(&host(name)), log, outside).expect("the runtime starts");
        let load = async |(configuration, version): (Position, usize)| {
            let mut loaded = Vec::new();
            let events = locket.log.events();
            let event = events.iter().find(|event| event.position == configuration);
            let event = event.expect("the configuration is published");
            for (app, state) in &versions[version] {
                if state.hosts.contains(&host(name)) {
                    let app = runtime.load(app.clone(), state, event).await;
                    loaded.push(app.expect("the app is linked"));
                }
            }
            loaded
        };
        let runs = async |own| {
            join_all(load(own).await.iter().map(App::run)).await;
        };
        let mut current = current.clone();
        let restarts = async {
            let mut own = *current.borrow_and_update();
            for _ in 0..within(&random, 0..6) {
                locket.publish(name, Some(&Connected::Connected)).await;
                // An idle host is not polled, and ends after a second.
                let life = killed_after(within(&random, 1..400), runs(own));
                let _ = timeout(Duration::from_secs(1), life).await;
                locket.publish::<Connected>(name, None).await;
                sleep(Duration::from_millis(within(&random, 1..200))).await;
                // A host that has not switched runs the previous versions again.
                if within(&random, 0..2) == 0 {
                    own = *current.borrow_and_update();
                }
            }
            locket.publish(name, Some(&Connected::Connected)).await;
            loop {
                let next = async {
                    while *current.borrow_and_update() == own {
                        current.changed().await.expect("the deployments go on");
                    }
                    sleep(Duration::from_millis(within(&random, 0..200))).await;
                };
                select(pin!(next), pin!(runs(own))).await;
                own = *current.borrow_and_update();
            }
        };
        // The counter is the first app of the hosts that have it.
        let counter = &load((configuration, 0)).await[0];
        let count = if name == "b" { 0 } else { VISITORS };
        let visits = (0..count).map(|_| visit(counter, &random, &visitors));
        join(restarts, join_all(visits)).await;
    };
    let orders = async {
        for number in 0..12 {
            sleep(Duration::from_millis(within(&random, 0..60))).await;
            order(&locket, &random, number).await;
            if within(&random, 0..4) == 0 {
                let version = 1 - deployments.last().expect("the first").1;
                deployments.push((locket.deploy(&versions[version]).await.position, version));
                deployed.send_replace(*deployments.last().expect("the last"));
            }
        }
        // The first version could stop at a sale for ever.
        if deployments.last().expect("the first").1 == 0 {
            deployments.push((locket.deploy(&versions[1]).await.position, 1));
            deployed.send_replace(*deployments.last().expect("the last"));
        }
        let mut after = None;
        let is_gone = |visitors: Visitors| visitors.answered + visitors.left == 2 * VISITORS;
        while !(is_settled(&locket.log.events(), &deployments)
            && is_gone(*visitors.lock().expect("no panic")))
        {
            after = Some(locket.log("b").read(&[Key::ALL], after).await.position);
        }
    };
    let hosts = pin!(join_all(HOSTS.map(run)));
    let settled = timeout(Duration::from_secs(3600), select(pin!(orders), hosts)).await.is_ok();
    assert!(settled, "an event is not handled, or a request not answered");
    let performed = performed.lock().expect("no panic").clone();
    let visitors = *visitors.lock().expect("no panic");
    let steps = std::mem::take(&mut random.lock().expect("no panic").1);
    let events = locket.log.events();
    repeat(&locket.log).await.expect("each call can run again");
    Ended { events, deployments, performed, visitors, steps }
}

/// The event types that a version of an app handles.
fn types(app: &str, version: usize) -> &'static [&'static str] {
    match (app, version) {
        ("sales", _) => &["answer@1", "order@1"],
        ("supply", 0) => &["sale@1"],
        ("supply", _) => &["order@1", "sale@1"],
        _ => &[],
    }
}

/// Returns the position that `event` gives to an app for a type, or `None` if it removes it.
fn position(event: &Event) -> Option<Position> {
    let handled = event.decode::<Handled>().expect("a position")?;
    Some(handled.position.map_or(event.position, Position::from))
}

/// Returns whether every event has been handled, and every request answered.
fn is_settled(events: &[Event], deployments: &[(Position, usize)]) -> bool {
    let (_, version) = deployments.last().expect("the first");
    let handled = ["sales", "supply"].into_iter().all(|app| {
        ["answer@1", "order@1", "sale@1"].into_iter().all(|ty| {
            let key = Key::of::<Handled>(format_args!("{app}/{ty}"));
            let handled = events.iter().rfind(|event| event.key == key).and_then(position);
            let last = events.iter().rfind(|event| event.key.type_name() == ty);
            match handled {
                Some(_) if !types(app, *version).contains(&ty) => false,
                Some(handled) => last.is_none_or(|last| last.position <= handled),
                None => !types(app, *version).contains(&ty),
            }
        })
    });
    let mut requests = BTreeMap::new();
    for event in events.iter().filter(|event| event.key.type_name() == Request::TYPE) {
        requests.insert(&event.key, event.value.is_some());
    }
    handled && requests.values().all(|open| !open)
}

/// Checks that each call has handled the next event, and that the guarantees of the apps hold.
fn check(Ended { events, deployments, performed, visitors, .. }: &Ended) {
    // The position of each type of each app.
    let mut handled = BTreeMap::<(&str, &str), Position>::new();
    for first in events {
        if first.key.type_name() == Handled::TYPE {
            let (app, ty) = first.key.id().split_once('/').expect("an app and a type");
            let position = position(first);
            let current = deployments.iter().rfind(|(position, _)| *position < first.position);
            let (configuration, version) = current.expect("the first");
            let is_handled = types(app, *version).contains(&ty);
            match (handled.get(&(app, ty)).copied(), position) {
                (None, Some(position)) => {
                    assert!(
                        is_handled,
                        "a position of `{app}` for `{ty}`, which it does not handle"
                    );
                    assert_eq!(first.author, Author::Locket, "`{app}` begins with `{ty}`");
                    let between =
                        |it: &&Event| *configuration < it.position && it.position < position;
                    let mut between = events.iter().filter(between);
                    assert!(between.all(|it| it.author == Author::Locket), "it begins too late");
                    handled.insert((app, ty), position);
                }
                (Some(_), None) => {
                    assert!(!is_handled, "`{app}` has lost its position for `{ty}`");
                    handled.remove(&(app, ty));
                }
                (Some(_), Some(position)) => {
                    let is_next = |ty: &str, before: Position| {
                        let next = |it: &&Event| it.position > before && it.key.type_name() == ty;
                        events.iter().find(next).filter(|it| it.position < first.position)
                    };
                    let types = handled.iter().filter(|((other, _), _)| *other == app);
                    let next = types.filter_map(|((_, ty), before)| is_next(ty, *before));
                    let event = next.min_by_key(|event| event.position).expect("an event");
                    assert_eq!(
                        event.position, position,
                        "`{app}` has skipped or repeated an event"
                    );
                    let Author::App(call, _) = &first.author else { panic!("this is a call") };
                    assert_eq!(call.configuration, *configuration, "a version is superseded");
                    handled.insert((app, ty), position);
                }
                (None, None) => panic!("a position is removed twice"),
            }
        }
    }
    let count = |ty: &str| {
        let events = events.iter().filter(|it| it.key.type_name() == ty && it.value.is_some());
        events.map(|event| event.key.id()).collect::<Vec<_>>()
    };
    let (requests, mut answers) = (count("request@1"), count("answer@1"));
    let mut sorted = requests.clone();
    sorted.sort_unstable();
    answers.sort_unstable();
    assert_eq!(sorted, answers, "each request has one answer");
    assert_eq!(performed.len(), requests.len(), "a request has one idempotency key");
    // r[app.failure]
    let failures = events.iter().filter(|it| it.key.type_name() == Failed::TYPE);
    let mut failed = BTreeSet::new();
    for event in failures.filter(|event| event.value.is_some()) {
        let Author::App(call, _) = &event.author else { panic!("no call has failed") };
        assert_eq!(call.app, app("supply"), "{:?}", event.decode::<Failed>());
        assert!(failed.insert(call.configuration), "{call:?} is repeated after a failure");
    }

    let counts = events.iter().filter(|event| event.key.type_name() == Count::TYPE);
    let counts = counts.map(|event| event.decode::<Count>().expect("a count").map(|it| it.visits));
    let counts = counts.collect::<Vec<_>>();
    assert!(counts.iter().copied().eq((1..).map(Some).take(counts.len())), "{counts:?}");
    let Visitors { answered, left } = *visitors;
    let counted = u32::try_from(counts.len()).expect("it is small");
    assert!(
        (answered..=answered + left).contains(&counted),
        "{counted} visits are counted, {answered} are answered, and {left} visitors have left"
    );
}

fn run(seed: u64) -> Ended {
    let runtime = Builder::new_current_thread().enable_all().start_paused(true).build();
    runtime.expect("a runtime").block_on(simulate(seed))
}

// r[app.atomic] r[app.position] r[app.order] r[app.consistent] r[app.repeatable] r[effect.key] r[log.order]
#[test]
fn the_log_is_as_if_the_calls_had_run_one_after_another() {
    let number = |name: &str| env::var(name).ok().and_then(|text| text.parse::<u64>().ok());
    let start = number("SEED").unwrap_or_else(rand::random);
    let seeds = number("SEEDS").unwrap_or(if number("SEED").is_some() { 1 } else { 12 });
    for seed in (0..seeds).map(|n| start.wrapping_add(n)) {
        println!("SEED={seed}");
        let first = run(seed);
        check(&first);
        let again = run(seed);
        let steps = first.steps.iter().zip(&again.steps);
        if let Some(at) = steps.clone().position(|(one, other)| one != other) {
            let last = steps.skip(at.saturating_sub(5)).take(6).collect::<Vec<_>>();
            panic!("the seed gives another log from step {at} on: {last:#?}");
        }
        let values = |events: &[Event]| {
            let values = events.iter().map(|it| (it.key.clone(), it.value.clone(), it.position));
            values.collect::<Vec<_>>()
        };
        assert_eq!(first.steps.len(), again.steps.len(), "the seed gives another log");
        assert!(values(&first.events) == values(&again.events), "the seed gives another log");
    }
}
