//! Runs a locket of three hosts and six apps under faults that a seed determines. One of the hosts
//! serves the log, and the service and the visitors outside remember what they have observed.
//!
//! `SEED=7` runs one seed, and `SEEDS=1000` runs that many.

mod stand;

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    pin::pin,
    sync::{Arc, Mutex},
    task::Poll,
    time::Duration,
};

use bytes::Bytes;
use futures::{
    future::{join, join_all, pending, poll_fn, select},
    stream,
};
use jiff::Timestamp;
use locket_core::{
    self as core, Answer, AppName, AppendError, Argument, Author, Batch, Command, Connected,
    Digest, Event, Failed, FailedUnit, Handled, Key, Log, Output, Page, Position, Record, Request,
};
use locket_runtime::{App, Body, Outside, Runtime};
use rand::{RngExt, SeedableRng, rngs::StdRng};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    runtime::Builder,
    sync::watch,
    time::{sleep, timeout},
};
use tokio_util::io::StreamReader;

use stand::{
    Count, Due, Job, Locket, Memory, Order, Probe, Script, Stock, Timer, account, app, deploy,
    full, host, key, receive, repeat, seeds,
};

/// One of them has the name of an app.
const HOSTS: [&str; 3] = ["sales", "b", "c"];

/// The host that serves the log, and loses the events that are not durable when it is killed.
const LOG_HOST: &str = "sales";

/// The visitors of each of the two hosts of the counter.
const VISITORS: u32 = 10;

/// The random numbers of a simulation, and what has happened in it.
type Random = Arc<Mutex<(StdRng, Vec<String>)>>;

fn within(random: &Random, range: std::ops::Range<u64>) -> u64 {
    random.lock().expect("no panic").0.random_range(range)
}

fn step(random: &Random, step: String) {
    random.lock().expect("no panic").1.push(step);
}

/// A log whose operations take a random time before and after they happen, whose pages are short at
/// times, and whose blobs break off at times.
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
        let digest = self.0.store(contents).await?;
        self.pass(format!("stored {digest}")).await;
        Ok(digest)
    }

    async fn load(&self, digest: Digest, offset: u64) -> Option<impl AsyncRead + Send> {
        self.pass(format!("load {digest}")).await;
        let mut contents = Vec::new();
        let read = pin!(self.0.load(digest, offset).await?).read_to_end(&mut contents).await;
        read.expect("memory can be read");
        let is_broken = within(&self.1, 0..4) == 0;
        if is_broken {
            step(&self.1, "the connection is lost".to_owned());
            let length = within(&self.1, 0..contents.len() as u64 + 1);
            contents.truncate(usize::try_from(length).expect("it is small"));
        }
        let end = is_broken.then(|| Err(io::Error::from(io::ErrorKind::ConnectionReset)));
        let parts = [Ok(Bytes::from(contents))].into_iter().chain(end);
        Some(StreamReader::new(stream::iter(parts)))
    }
}

/// What people and the service outside have observed.
#[derive(Clone, Default)]
struct Observed {
    /// The path and the body of each request that the service has received, by its idempotency key.
    received: BTreeMap<String, (String, Bytes)>,
    /// The visitors who have a response.
    answered: u32,
    /// The visitors who have left before, whose visit may be counted.
    left: u32,
    /// The visitors who only looked at the count.
    looked: u32,
    /// The greatest count in a response.
    count: u32,
    /// What contradicts the guarantees.
    faults: Vec<String>,
}

/// A service that fails before or after it has performed a request.
struct Service {
    random: Random,
    observed: Arc<Mutex<Observed>>,
    log: Memory,
}

impl Service {
    /// Compares a request with those before it, and with the events that can't be lost anymore.
    fn receive(&self, request: http::Request<Bytes>) -> String {
        let key = request.headers()["idempotency-key"].to_str().expect("text").to_owned();
        let (path, body) = (request.uri().path().to_owned(), request.into_body());
        let requests =
            self.log.durable().into_iter().filter_map(|it| it.decode::<Request>().ok()?);
        let digest = blake3::hash(&body).into();
        let is_durable = requests.into_iter().any(|it| it.path == path && it.body.digest == digest);
        let mut observed = self.observed.lock().expect("no panic");
        let content = (path.clone(), body);
        if !is_durable {
            observed.faults.push(format!("{path} is sent before its event is durable"));
        }
        let first = observed.received.entry(key).or_insert_with(|| content.clone()).clone();
        if first != content {
            observed.faults.push(format!("{path} has the idempotency key of {}", first.0));
        }
        path
    }
}

impl Outside for Service {
    async fn send(&self, request: http::Request<Body>) -> io::Result<http::Response<Body>> {
        let path = self.receive(receive(request).await?);
        sleep(Duration::from_millis(within(&self.random, 1..50))).await;
        let fault = within(&self.random, 0..6);
        step(&self.random, format!("perform {path} {fault}"));
        let status = match fault {
            0 => return Err(io::ErrorKind::ConnectionRefused.into()),
            1 => return Err(io::ErrorKind::ConnectionReset.into()),
            2 => 503,
            3 => 422,
            _ => 200,
        };
        Ok(http::Response::builder().status(status).body(full(path)).expect("a response"))
    }

    async fn run(&self, _: Command) -> Output {
        // No app has the parameter.
        pending().await
    }

    fn now(&self) -> Timestamp {
        self.log.now()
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
    observed: Observed,
    steps: Vec<String>,
}

/// Asks the counter for a page, and leaves at times before there is a response, or if the host fails.
///
/// `counter` returns the app under the configuration that is the current one when it begins.
async fn visit(
    counter: impl AsyncFn() -> App<Slow<Memory>, Service>,
    log: &Memory,
    is_local: bool,
    random: &Random,
    observed: &Mutex<Observed>,
) {
    sleep(Duration::from_millis(within(random, 0..300))).await;
    let is_look = within(random, 0..2) == 0;
    let polls = if within(random, 0..4) == 0 { within(random, 1..16) } else { u64::MAX };
    let before = observed.lock().expect("no panic").count;
    let answered = async {
        loop {
            let counter = counter().await;
            sleep(Duration::from_millis(within(random, 0..100))).await;
            let mut request = http::Request::default();
            *request.uri_mut() = if is_look { "/count" } else { "/" }.parse().expect("a URL");
            let response = counter.respond(request).await;
            // There is a later configuration.
            if response.status() != 503 {
                return response;
            }
        }
    };
    let failed = async {
        log.failed().await;
        if !is_local {
            pending::<()>().await;
        }
    };
    let response = tokio::select! {
        biased;
        () = failed => None,
        response = killed_after(polls, answered) => response,
    };
    let durable = log.durable();
    let mut observed = observed.lock().expect("no panic");
    let Some(response) = response else {
        *(if is_look { &mut observed.looked } else { &mut observed.left }) += 1;
        return;
    };
    *(if is_look { &mut observed.looked } else { &mut observed.answered }) += 1;
    let text = std::str::from_utf8(response.body()).expect("text");
    let counts = text.split(' ').map(str::parse).collect::<Result<Vec<u32>, _>>();
    let Ok([count, copy]) = counts.as_deref() else { panic!("{} {text}", response.status()) };
    if count != copy {
        observed.faults.push(format!("a response has parts of two states: {text}"));
    }
    if *count < before {
        observed.faults.push(format!("a response has the count {count} after one of {before}"));
    }
    let mut counts = durable.iter().filter_map(|event| event.decode::<Count>().ok()?);
    if *count > 0 && !counts.any(|it| it.visits == *count) {
        observed.faults.push(format!("the count {count} is in a response and not durable"));
    }
    observed.count = observed.count.max(*count);
}

/// The parts of each job.
const PARTS: u32 = 4;

/// Sets, replaces or cancels a timer, and at times starts a job.
async fn schedule(locket: &Locket, random: &Random, number: u32) {
    let id = (number % 4).to_string();
    let time = locket.log.now() + Duration::from_millis(within(random, 0..400));
    let time = time.as_millisecond().try_into().expect("it is after 1970");
    let timer = (within(random, 0..5) > 0).then_some(Timer { time });
    locket.publish(&id, timer.as_ref()).await;
    if within(random, 0..4) == 0 {
        locket.publish(&number.to_string(), Some(&Job { parts: PARTS, sum: 0 })).await;
    }
}

/// Orders an item. At times, a person has counted its stock just before, or then sends a
/// task to `mailer`.
async fn order(locket: &Locket, random: &Random, number: u32) {
    let small = |range| u32::try_from(within(random, range)).expect("it is small");
    let item = if small(0..2) == 0 { "apple" } else { "pear" };
    if small(0..4) == 0 {
        locket.publish(item, Some(&Stock { quantity: small(0..6) })).await;
    }
    let order = Order { item: item.to_owned(), quantity: small(0..4) };
    let id = format!("{number:02}");
    locket.publish(&id, Some(&order)).await;
    let task = match small(0..3) {
        0 => return,
        // The app publishes its clock and a random number.
        1 => Probe::Inputs,
        // The notice can replace an earlier one that is not answered.
        _ => Probe::Send(format!("/notices/{number}")),
    };
    locket.publish(&(number % 3).to_string(), Some(&task)).await;
}

/// Returns the apps of two configurations, between which `supply` and `mailer` have other versions.
///
/// The first version of `supply` fails at times. The second does not, and handles one more event
/// type. The first version of `mailer` sends notices to an account, which the second does not have.
async fn apps(locket: &Locket) -> [BTreeMap<AppName, core::App>; 2] {
    let payments = ("payments", account(&["b", "sales"]));
    let service = ("service", account(&["b", "c"]));
    let address = || ("address", Argument::Setting("example.org".into()));
    let sales = locket.app("sales", &["b", "sales"], [payments]).await;
    let counter = locket.app("counter", &["c", "sales"], [address()]).await;
    let clock = locket.app("clock", &["b", "c"], []).await;
    let worker = locket.app("worker", &["b", "sales"], []).await;
    let first = [
        locket.app("supply", &["b", "c"], []).await,
        locket.app("probe", &["b", "c"], [service]).await,
    ];
    let second = [
        locket.app("buyer", &["b", "c"], []).await,
        locket.app("counter", &["b", "c"], [address()]).await,
    ];
    [first, second].map(|[supply, mailer]| {
        let apps = [
            ("sales", sales.clone()),
            ("counter", counter.clone()),
            ("clock", clock.clone()),
            ("worker", worker.clone()),
            ("supply", supply),
            ("mailer", mailer),
        ];
        apps.map(|(name, state)| (app(name), state)).into()
    })
}

/// Orders twelve times, and at times deploys the other version, and at the end the second.
async fn order_and_deploy(
    locket: &Locket,
    random: &Random,
    versions: &[BTreeMap<AppName, core::App>; 2],
    deployed: &watch::Sender<(Position, usize)>,
    deployments: &mut Vec<(Position, usize)>,
) {
    for number in 0..13 {
        let (_, version) = *deployments.last().expect("the first");
        let is_deployed = if number < 12 {
            sleep(Duration::from_millis(within(random, 0..60))).await;
            order(locket, random, number).await;
            schedule(locket, random, number).await;
            within(random, 0..4) == 0
        } else {
            // The first version could stop at a sale for ever.
            version == 0
        };
        if is_deployed {
            let log = Slow(locket.log.of(Author::Locket), random.clone());
            let position = deploy(&log, &versions[1 - version]).await.position;
            deployments.push((position, 1 - version));
            deployed.send_replace((position, 1 - version));
        }
    }
}

/// Returns the apps on one host. While they exist, no simulation has to compile them.
async fn compiled() -> Vec<App<Memory, Script>> {
    let locket = Locket::new();
    let versions = apps(&locket).await;
    let event = locket.deploy(&versions[0]).await;
    let runtime = locket.runtime("b", Script::default());
    let apps = versions.iter().flatten().map(|(name, app)| runtime.load(name.clone(), app, &event));
    join_all(apps).await.into_iter().map(|app| app.expect("the app is linked")).collect()
}

/// Runs a locket until every order is settled and every visitor is gone.
async fn simulate(seed: u64) -> Ended {
    let random: Random = Arc::new(Mutex::new((StdRng::seed_from_u64(seed), Vec::new())));
    let observed = Arc::<Mutex<Observed>>::default();
    let locket = Locket::new();
    let versions = apps(&locket).await;
    let unit = FailedUnit { reason: "it is broken".into() };
    locket.publish("sales/mail.service", Some(&unit)).await;
    let configuration = locket.deploy(&versions[0]).await.position;
    let (deployed, current) = watch::channel((configuration, 0));
    let mut deployments = vec![(configuration, 0)];
    locket.log.lag();

    let run = async |name: &'static str| {
        let is_local = name == LOG_HOST;
        let log = if is_local { locket.log(name).local() } else { locket.log(name) };
        let log = Slow(log, random.clone());
        let outside = Service {
            random: random.clone(),
            observed: Arc::clone(&observed),
            log: locket.log.clone(),
        };
        let runtime = Runtime::new(host(name), key(&host(name)), log, outside);
        let load = async |app: &AppName, (configuration, version): (Position, usize)| {
            let events = locket.log.events();
            let event = events.iter().find(|event| event.position == configuration);
            let event = event.expect("the configuration is published");
            let loaded = runtime.load(app.clone(), &versions[version][app], event).await;
            loaded.expect("the app is linked")
        };
        let runs = async |own: (Position, usize)| {
            let apps = versions[own.1].iter().filter(|(_, app)| app.hosts.contains(&host(name)));
            let loaded = join_all(apps.map(|(app, _)| load(app, own))).await;
            join_all(loaded.iter().map(App::run)).await;
        };
        let latest = current.clone();
        let counter = async || {
            let latest = *latest.borrow();
            load(&app("counter"), latest).await
        };
        let mut current = current.clone();
        let restarts = async {
            let mut own = *current.borrow_and_update();
            for _ in 0..within(&random, 0..6) {
                locket.publish(name, Some(&Connected::Connected)).await;
                // An idle host is not polled, and ends after a second.
                let life = killed_after(within(&random, 1..400), runs(own));
                let _ = timeout(Duration::from_secs(1), life).await;
                if is_local {
                    locket.log.fail();
                }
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
        let count = if name == "b" { 0 } else { VISITORS };
        let visits = (0..count).map(|_| visit(&counter, &locket.log, is_local, &random, &observed));
        join(restarts, join_all(visits)).await;
    };
    let people = async {
        order_and_deploy(&locket, &random, &versions, &deployed, &mut deployments).await;
        let are_gone = || {
            let Observed { answered, left, looked, .. } = *observed.lock().expect("no panic");
            answered + left + looked == 2 * VISITORS
        };
        while !(is_settled(&locket.log.durable(), &deployments) && are_gone()) {
            sleep(Duration::from_millis(50)).await;
        }
    };
    let writes = async {
        loop {
            sleep(Duration::from_millis(within(&random, 1..30))).await;
            locket.log.write();
            if within(&random, 0..20) == 0 {
                locket.log.compact();
            }
        }
    };
    let hosts = pin!(join(join_all(HOSTS.map(run)), writes));
    let settled = timeout(Duration::from_secs(3600), select(pin!(people), hosts)).await.is_ok();
    assert!(settled, "it does not end: {}", describe(&locket.log, &random));
    locket.log.fail();
    let observed = observed.lock().expect("no panic").clone();
    let steps = std::mem::take(&mut random.lock().expect("no panic").1);
    let events = locket.log.events();
    repeat(&locket.log).await.expect("each call can run again");
    Ended { events, deployments, observed, steps }
}

/// Returns the events and the last steps of a simulation.
fn describe(log: &Memory, random: &Random) -> String {
    let events = log.events();
    let events = events.iter().map(|it| format!("{} {} {:?}", it.position, it.key, it.author));
    let steps = random.lock().expect("no panic").1.clone();
    let steps = steps.into_iter().rev().take(200).rev();
    events.chain(steps).collect::<Vec<_>>().join("\n")
}

/// The event types that a version of an app handles.
fn types(app: &str, version: usize) -> &'static [&'static str] {
    match (app, version) {
        ("sales", _) => &["answer@1", "order@1"],
        ("supply", 0) => &["sale@1"],
        ("supply", _) => &["order@1", "sale@1"],
        ("mailer", 0) => &["task@1"],
        ("clock", _) => &["timer@1"],
        ("worker", _) => &["job@1"],
        _ => &[],
    }
}

/// Returns the position that `event` gives to an app for a type, or `None` if it removes it.
fn position(event: &Event) -> Option<Position> {
    let handled = event.decode::<Handled>().expect("a position")?;
    Some(handled.position.map_or(event.position, Position::from))
}

/// Returns whether `app` receives `event` if it handles `ty`.
fn is_received(app: &str, ty: &str, event: &Event) -> bool {
    let is_own = ty != Answer::TYPE || event.key.starts_with(&Answer::key(app));
    event.key.type_name() == ty && is_own
}

/// Returns whether every event has been handled, and every request answered.
fn is_settled(events: &[Event], deployments: &[(Position, usize)]) -> bool {
    let (_, version) = deployments.last().expect("the first");
    let handled = ["clock", "mailer", "sales", "supply", "worker"].into_iter().all(|app| {
        let types_of_all = ["answer@1", "job@1", "order@1", "sale@1", "task@1", "timer@1"];
        types_of_all.into_iter().all(|ty| {
            let key = Handled::key(format_args!("{app}/{ty}"));
            let handled = events.iter().rfind(|event| event.key == key).and_then(position);
            let last = events.iter().rfind(|event| is_received(app, ty, event));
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
fn check(Ended { events, deployments, observed, .. }: &Ended) {
    assert_eq!(observed.faults, [""; 0]);
    // The position of each type of each app.
    let mut handled = BTreeMap::<(&str, &str), Position>::new();
    let ids: Vec<_> = events.iter().map(|event| event.key.id()).collect();
    for (first, id) in events.iter().zip(&ids) {
        let current = deployments.iter().rfind(|(position, _)| *position < first.position);
        // r[app.configuration]
        if let Author::App(call, _) = &first.author {
            let (configuration, _) = current.expect("the first");
            assert_eq!(call.configuration, *configuration, "{call:?} is of an earlier version");
        }
        if first.key.type_name() == Handled::TYPE {
            let (app, ty) = id.split_once('/').expect("an app and a type");
            let position = position(first);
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
                        let next = |it: &&Event| it.position > before && is_received(app, ty, it);
                        events.iter().find(next).filter(|it| it.position < first.position)
                    };
                    let types = handled.iter().filter(|((other, _), _)| *other == app);
                    let next = types.filter_map(|((_, ty), before)| is_next(ty, *before));
                    let event = next.min_by_key(|event| event.position).expect("an event");
                    assert_eq!(
                        event.position, position,
                        "`{app}` has skipped or repeated an event"
                    );
                    assert!(matches!(first.author, Author::App(..)), "this is a call");
                    handled.insert((app, ty), position);
                }
                (None, None) => panic!("a position is removed twice"),
            }
        }
    }
    check_requests(events, observed);
    check_timers_and_jobs(events);
    // r[app.failure]
    let failures = events.iter().filter(|it| it.key.type_name() == Failed::TYPE);
    let mut failed = BTreeSet::new();
    for event in failures.filter(|event| event.value.is_some()) {
        let Author::App(call, _) = &event.author else { panic!("no call has failed") };
        assert_eq!(call.app, app("supply"), "{:?}", event.decode::<Failed>());
        assert!(failed.insert(call.configuration), "{call:?} is repeated after a failure");
    }

    let counts = events.iter().filter(|event| event.key == Count::key(""));
    let counts = counts.map(|event| event.decode::<Count>().expect("a count").map(|it| it.visits));
    let counts = counts.collect::<Vec<_>>();
    assert!(counts.iter().copied().eq((1..).map(Some).take(counts.len())), "{counts:?}");
    let Observed { answered, left, .. } = *observed;
    let counted = u32::try_from(counts.len()).expect("it is small");
    assert!(
        (answered..=answered + left).contains(&counted),
        "{counted} visits are counted, {answered} are answered, and {left} visitors have left"
    );
}

// r[app.wait]
/// Checks that each timer that remains until its time is due once, and not before, and that each job
/// is computed to its end.
fn check_timers_and_jobs(events: &[Event]) {
    let (mut timers, mut jobs) = (BTreeMap::new(), BTreeMap::new());
    for event in events {
        let id = event.key.id();
        if let Ok(timer) = event.decode::<Timer>() {
            timers.insert(id, timer);
        } else if let Ok(Some(Due { time })) = event.decode::<Due>() {
            assert_eq!(timers.remove(&id), Some(Some(Timer { time })), "`{id}` has another time");
            let now = event.time.as_millisecond();
            assert!(i64::try_from(time).is_ok_and(|time| time <= now), "`{id}` is due too early");
        } else if let Ok(Some(job)) = event.decode::<Job>() {
            let before = jobs.insert(id, job.clone());
            let next = before
                .map(|it: Job| Job { parts: it.parts - 1, sum: it.sum + u64::from(it.parts) });
            assert_eq!(job, next.unwrap_or(Job { parts: PARTS, sum: 0 }));
        }
    }
    assert!(timers.values().all(Option::is_none), "{timers:?}");
    assert!(jobs.values().all(|job| job.parts == 0), "{jobs:?}");
}

/// Checks that each request is answered, replaced or removed once, and that the service has received
/// each under one idempotency key.
fn check_requests(events: &[Event], observed: &Observed) {
    let mut open = BTreeMap::new();
    let (mut requests, mut answers) = (0, 0);
    for event in events {
        let id = event.key.id();
        if let Ok(answer) = event.decode::<Answer>() {
            let answer = answer.expect("an answer remains");
            let request: Request = open.remove(&id).expect("a request is answered once");
            let digest = blake3::hash(request.path.as_bytes()).into();
            assert_eq!(answer.body.digest, digest, "the answer is of another request");
            assert!([200, 422].contains(&answer.status), "{} is temporary", answer.status);
            answers += 1;
        } else if let Ok(request) = event.decode::<Request>() {
            let is_open = open.contains_key(&id);
            if let Some(request) = request {
                assert!(!is_open || id.starts_with("mailer/"), "{id} is replaced");
                open.insert(id, request);
                requests += 1;
            } else if event.author == Author::Locket {
                assert!(is_open && id.starts_with("mailer/"), "{id} is removed");
                open.remove(&id);
            } else {
                assert!(!is_open, "{id} is removed without an answer");
            }
        }
    }
    assert!(open.is_empty(), "{open:?}");
    let contents = observed.received.values().collect::<BTreeSet<_>>();
    assert_eq!(contents.len(), observed.received.len(), "a request has two idempotency keys");
    assert!((answers..=requests).contains(&contents.len()));
}

fn run(seed: u64) -> Ended {
    let runtime = Builder::new_current_thread().enable_all().start_paused(true).build();
    runtime.expect("a runtime").block_on(simulate(seed))
}

// r[app.atomic] r[app.position] r[app.order] r[app.consistent] r[app.repeatable] r[effect.key] r[log.order]
#[test]
fn the_log_is_as_if_the_calls_had_run_one_after_another() {
    let _compiled = Builder::new_current_thread().build().expect("a runtime").block_on(compiled());
    for seed in seeds(100) {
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
