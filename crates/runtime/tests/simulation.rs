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
    Answer, AppendError, Argument, Batch, Connected, Digest, Encoded, Event, Handled, Key, Log,
    Page, Position, Record, Request,
};
use locket_log::{Durable, Ordered};
use locket_runtime::{Outside, Runtime};
use rand::{RngExt, SeedableRng, rngs::StdRng};
use tokio::{
    io::AsyncRead,
    runtime::Builder,
    time::{sleep, timeout},
};

use stand::{Count, Locket, Order, Receipt, Sale, Stock, account, app, host, key};

const HOSTS: [&str; 3] = ["a", "b", "c"];

/// The visitors of each of the two hosts of the counter.
const VISITORS: u32 = 5;

type Random = Arc<Mutex<StdRng>>;

fn within(random: &Random, range: std::ops::Range<u64>) -> u64 {
    random.lock().expect("no panic").random_range(range)
}

/// A log whose operations take a random time before and after they happen.
struct Slow<L>(L, Random);

impl<L> Slow<L> {
    async fn pass(&self) {
        let time = within(&self.1, 0..8);
        if time > 0 {
            sleep(Duration::from_millis(time)).await;
        }
    }
}

impl<L: Log> Log for Slow<L> {
    async fn read(&self, prefixes: &[Key], after: Option<Position>) -> Page {
        self.pass().await;
        let page = self.0.read(prefixes, after).await;
        self.pass().await;
        page
    }

    async fn append(&self, batch: Batch) -> Result<Position, AppendError> {
        self.pass().await;
        let position = self.0.append(batch).await;
        self.pass().await;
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
        [0; 32]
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
    /// The idempotency keys of the requests that the service has performed.
    performed: BTreeSet<String>,
    visitors: Visitors,
}

/// The visitors of the counter.
#[derive(Clone, Copy, Default)]
struct Visitors {
    /// Those who have a response.
    answered: u32,
    /// Those who have left before, whose visit may be counted.
    left: u32,
}

/// Runs a locket until every order is settled and every visitor is gone.
async fn simulate(seed: u64) -> Ended {
    let random: Random = Arc::new(Mutex::new(StdRng::seed_from_u64(seed)));
    let performed = Arc::default();
    let visitors = Mutex::new(Visitors::default());
    let mut locket = Locket::new().await;
    let address = ("address", Argument::Setting("example.org".into()));
    let apps = BTreeMap::from([
        (
            app("sales"),
            locket.app("sales", &["a", "b"], [("payments", account(&["a", "b"]))]).await,
        ),
        (app("supply"), locket.app("supply", &["b", "c"], []).await),
        (app("counter"), locket.app("counter", &["a", "c"], [address]).await),
    ]);
    let configuration = locket.deploy(&apps).await;

    let run = async |name: &'static str| {
        let author = locket_core::Author::Host(host(name));
        let log: Slow<Ordered> = Slow(locket.store.ordered(author.clone()), random.clone());
        let durable: Slow<Durable> = Slow(locket.store.durable(author), random.clone());
        let outside = Service { random: random.clone(), performed: Arc::clone(&performed) };
        let runtime = Runtime::new(host(name), key(&host(name)), log, durable, outside)
            .expect("the runtime starts");
        let mut running = Vec::new();
        for (app, state) in &apps {
            if state.hosts.contains(&host(name)) {
                running.push(runtime.load(app.clone(), state).await.expect("the app is linked"));
            }
        }
        let runs = || join_all(running.iter().map(|app| app.run(configuration)));
        let restarts = async {
            for _ in 0..within(&random, 0..6) {
                locket.publish(name, Some(&Connected::Connected)).await;
                killed_after(within(&random, 1..400), runs()).await;
                locket.publish::<Connected>(name, None).await;
                sleep(Duration::from_millis(within(&random, 1..200))).await;
            }
            locket.publish(name, Some(&Connected::Connected)).await;
            runs().await;
        };
        // The counter is the first app of the hosts that have it.
        let counter = &running[0];
        let visits = (0..if name == "b" { 0 } else { VISITORS }).map(|_| async {
            sleep(Duration::from_millis(within(&random, 0..100))).await;
            let polls = if within(&random, 0..4) == 0 { within(&random, 1..12) } else { u64::MAX };
            let response = killed_after(polls, counter.respond(http::Request::default())).await;
            let mut visitors = visitors.lock().expect("no panic");
            match response {
                Some(response) => {
                    assert_eq!(response.status(), 200);
                    visitors.answered += 1;
                }
                None => visitors.left += 1,
            }
        });
        join(restarts, join_all(visits)).await;
    };
    let orders = async {
        for order in 0..12 {
            sleep(Duration::from_millis(within(&random, 0..60))).await;
            let item = ["apple", "pear"][usize::from(within(&random, 0..2) == 1)].to_owned();
            if within(&random, 0..4) == 0 {
                let quantity = u32::try_from(within(&random, 0..6)).expect("it is small");
                // A person counts the stock while the apps change it.
                locket.publish(&item, Some(&Stock { quantity })).await;
            }
            let quantity = u32::try_from(within(&random, 0..4)).expect("it is small");
            locket.publish(&format!("{order:02}"), Some(&Order { item, quantity })).await;
        }
        let mut after = None;
        let is_gone = |visitors: Visitors| visitors.answered + visitors.left == 2 * VISITORS;
        while !(is_settled(&locket.events().await) && is_gone(*visitors.lock().expect("no panic")))
        {
            after = Some(locket.log("a").read(&[Key::ALL], after).await.position);
        }
    };
    let hosts = pin!(join_all(HOSTS.map(run)));
    let settled = timeout(Duration::from_secs(3600), select(pin!(orders), hosts)).await.is_ok();
    assert!(settled, "an event is not handled, or a request not answered");
    let performed = performed.lock().expect("no panic").clone();
    let visitors = *visitors.lock().expect("no panic");
    Ended { events: locket.events().await, performed, visitors }
}

/// The event types that an app handles.
fn handles(app: &str, key: &Key) -> bool {
    match app {
        "sales" => matches!(key.type_name(), "order@1" | "answer@1"),
        _ => key.type_name() == "sale@1",
    }
}

/// Returns whether every event has been handled, and every request answered.
fn is_settled(events: &[Event]) -> bool {
    let last = |found: &dyn Fn(&Event) -> bool| events.iter().rfind(|event| found(event));
    let handled = ["sales", "supply"].into_iter().all(|app| {
        let Some(last_event) = last(&|event| handles(app, &event.key)) else { return true };
        let handled = last(&|event| event.key == Key::of::<Handled>(app));
        let handled = handled.and_then(|event| event.decode::<Handled>().ok()?);
        handled.is_some_and(|handled| handled.position == u64::from(last_event.position))
    });
    let mut requests = BTreeMap::new();
    for event in events.iter().filter(|event| event.key.type_name() == Request::TYPE) {
        requests.insert(&event.key, event.value.is_some());
    }
    handled && requests.values().all(|open| !open)
}

type State = BTreeMap<Key, Encoded>;

/// Returns what `app` publishes for `event` if the log has the values of `state`.
fn call(app: &str, event: &Event, state: &State) -> BTreeMap<Key, Option<Encoded>> {
    let mut batch = Batch::after(event.position);
    let stock = |item: &String| {
        let stock = state.get(&Key::of::<Stock>(item)).map(Encoded::decode::<Stock>);
        stock.map_or(0, |stock| stock.expect("a stock").quantity)
    };
    batch.publish(app, Some(&Handled { position: event.position.into() }));
    let id = event.key.id();
    if let Ok(Some(Order { item, quantity })) = event.decode() {
        if let Some(left) = stock(&item).checked_sub(quantity) {
            batch.publish(&item, Some(&Stock { quantity: left }));
            let request = Request {
                method: "POST".into(),
                path: format!("/payments/{id}"),
                headers: vec![("authorization".into(), "none".into())],
                body: quantity.to_string().into(),
            };
            batch.publish(format!("sales/payments/{id}"), Some(&request));
            batch.publish(id, Some(&Sale { item, quantity }));
        }
    } else if let Ok(Some(Answer { status, .. })) = event.decode() {
        batch.publish(id.rsplit('/').next().unwrap_or_default(), Some(&Receipt { status }));
    } else if let Ok(Some(Sale { item, .. })) = event.decode()
        && stock(&item) < 3
    {
        batch.publish(&item, Some(&Stock { quantity: stock(&item) + 5 }));
    }
    batch.events
}

/// Checks that the log is as if the calls had run one after another, each once.
fn check(Ended { events, performed, visitors }: &Ended) {
    let mut state = State::new();
    let mut handled = BTreeMap::<String, Position>::new();
    let mut rest = &events[..];
    while let Some(first) = rest.first() {
        let mut length = 1;
        if let Ok(Some(Handled { position })) = first.decode() {
            // The keys of a batch are sorted, so `handled` is the first of a call.
            let (app, position) = (first.key.id(), Position::from(position));
            if let Some(before) = handled.insert(app.to_owned(), position) {
                let next = events.iter().find(|it| it.position > before && handles(app, &it.key));
                let event = next.expect("the event has been handled");
                assert_eq!(event.position, position, "`{app}` has skipped or repeated an event");
                let expected = call(app, event, &state);
                length = expected.len();
                let batch = rest.iter().take(length);
                let batch = batch.map(|event| (event.key.clone(), event.value.clone()));
                assert_eq!(batch.collect::<BTreeMap<_, _>>(), expected, "`{app}` at {position}");
            }
        }
        let (batch, following) = rest.split_at(length);
        for Event { key, value, .. } in batch {
            match value {
                Some(value) => state.insert(key.clone(), value.clone()),
                None => state.remove(key),
            };
        }
        rest = following;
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
    assert!(events.iter().all(|event| event.key.type_name() != "failed@1"), "an app has failed");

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

// r[app.atomic] r[app.consistent] r[effect.key] r[log.order]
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
        let values = |events: &[Event]| {
            let values = events.iter().map(|it| (it.key.clone(), it.value.clone(), it.position));
            values.collect::<Vec<_>>()
        };
        assert!(values(&first.events) == values(&again.events), "the seed gives another log");
    }
}
