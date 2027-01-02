//! A locket in memory, with a service that answers from a script.

#![allow(dead_code, reason = "each test uses a part of it")]

use std::{
    collections::{BTreeMap, VecDeque},
    env, fs,
    future::pending,
    io::{self, Cursor, ErrorKind::InvalidData},
    path::Path,
    pin::pin,
    slice,
    sync::{Arc, LazyLock, Mutex, MutexGuard},
    time::Duration,
};

use bytes::Bytes;
use futures::stream;
use http_body_util::{BodyExt, Full};
use jiff::Timestamp;
use locket_core::{
    App, AppName, AppendError, Argument, Author, Batch, Blob, Call, Command, Configuration,
    Declared, Digest, Encoded, Encrypted, Event, Failed, HostName, Input, Key, Log, Output, Page,
    Position, Record, SecretKey, Signed,
};
use locket_runtime::{Body, Outside, Result, Runtime, World, begin};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    sync::Notify,
    task::yield_now,
    time::{Instant, sleep, timeout},
};
use tokio_util::io::StreamReader;

/// Declares the Rust types of the events of the test apps.
macro_rules! records {
    ($($name:ident = $type:literal { $($field:ident: $ty:ty),* })*) => {$(
        #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        pub(crate) struct $name { $(pub(crate) $field: $ty),* }

        impl Record for $name {
            const TYPE: &'static str = $type;
        }
    )*};
}

records! {
    Order = "order@1" { item: String, quantity: u32 }
    Stock = "stock@1" { quantity: u32 }
    Sale = "sale@1" { item: String, quantity: u32 }
    Receipt = "receipt@1" { status: u16 }
    Comment = "comment@1" { author: String, text: String }
    Note = "note@1" { text: String }
    Count = "count@1" { visits: u32 }
    Tally = "tally@1" { orders: u32 }
    Job = "job@1" { parts: u32, sum: u64 }
    File = "file@1" { contents: Blob }
    Timer = "timer@1" { time: u64 }
    Due = "due@1" { time: u64 }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Probe {
    Inputs,
    Notes,
    Panic,
    Endless,
    Send(String),
    Numbers,
    Memory,
    Copy(Blob),
    Forge,
    Race(Blob, Blob),
}

impl Record for Probe {
    const TYPE: &'static str = "task@1";
}

/// The components by their names, built once for each test program.
static COMPONENTS: LazyLock<BTreeMap<&str, Vec<u8>>> = LazyLock::new(|| {
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("apps");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let packages = [
        (
            "tests/apps",
            "--examples",
            "examples",
            &["sales", "supply", "probe", "counter", "buyer", "worker", "operator"][..],
        ),
        ("../switch", "--lib", "", &["locket_switch"]),
        ("../../example/alerts", "--lib", "", &["alerts"]),
        ("../../example/clock", "--lib", "", &["clock"]),
        ("../../example/comments", "--lib", "", &["comments"]),
        ("../../example/connections", "--lib", "", &["connections"]),
        ("../../example/forecast", "--lib", "", &["forecast"]),
        ("../../example/simulation", "--lib", "", &["simulation"]),
    ];
    let mut components = BTreeMap::new();
    for (package, targets, folder, names) in packages {
        let status = std::process::Command::new(env!("CARGO"))
            .args(["build", "--release", "--locked", "--target", "wasm32-wasip3", targets])
            .arg("--manifest-path")
            .arg(root.join(package).join("Cargo.toml"))
            .arg("--target-dir")
            .arg(&target)
            .status();
        assert!(status.expect("cargo can be started").success(), "{package} can't be built");
        for name in names {
            let folder = target.join("wasm32-wasip3/release").join(folder);
            let bytes = fs::read(folder.join(format!("{name}.wasm")));
            components.insert(*name, bytes.expect("the component has been built"));
        }
    }
    components
});

/// The worlds of the components.
static WORLDS: LazyLock<BTreeMap<Digest, World>> = LazyLock::new(|| {
    let worlds = COMPONENTS.values().map(|bytes| {
        (blake3::hash(bytes).into(), World::of(bytes).expect("the component has a world"))
    });
    worlds.collect()
});

pub(crate) fn component(name: &str) -> &'static [u8] {
    &COMPONENTS[name]
}

pub(crate) fn host(name: &str) -> HostName {
    name.parse().expect("a host name")
}

pub(crate) fn app(name: &str) -> AppName {
    name.parse().expect("an app name")
}

pub(crate) fn key(host: &HostName) -> SecretKey {
    locket_core::derive_key(&SecretKey::from_bytes(&[1; 32]), &host.to_string())
}

/// Returns an account at `https://service.example` for `hosts`.
pub(crate) fn account(hosts: &[&str]) -> Argument {
    let token = |name: &&str| (host(name), Encrypted::new(b"token\n", &key(&host(name))));
    let origin = "https://service.example".to_owned();
    Argument::Account { origin, token: hosts.iter().map(token).collect() }
}

/// A log without a database, so that nothing but the test decides the order of its operations.
#[derive(Clone)]
pub(crate) struct Memory {
    state: Arc<Mutex<State>>,
    /// Notifies of each change of the state.
    changed: Arc<Notify>,
    start: Instant,
    author: Author,
    /// Whether the futures wait until what they return is durable.
    is_durable: bool,
    /// Whether the user runs in the process of the log, so that it can observe an event before.
    is_local: bool,
}

#[derive(Default)]
struct State {
    /// The event with the position `n` has the index `n - 1`.
    events: Vec<Event>,
    /// The position of each batch by its number.
    batches: BTreeMap<u128, Position>,
    blobs: BTreeMap<Digest, Bytes>,
    /// The number of batches that were rejected because of a later event.
    conflicts: usize,
    /// The number of events that are durable. They remain when the log host fails.
    durable: usize,
    /// Whether an event becomes durable only by [`Memory::write`].
    is_lagging: bool,
    /// How often the log host has failed.
    failures: usize,
    /// The end of the last compaction. A batch from before it is a conflict.
    compacted: Option<Position>,
}

impl State {
    fn end(&self) -> Position {
        (self.events.len() as u64).into()
    }

    fn read(&self, prefixes: &[Key], after: Option<Position>) -> Page {
        let is_read = |event: &&Event| prefixes.iter().any(|it| event.key.starts_with(it));
        let events = self.events.iter().filter(is_read).cloned();
        let events = if let Some(after) = after {
            events.filter(|event| event.position > after).collect()
        } else {
            let latest = events.map(|event| (event.key.clone(), event));
            let latest = latest.collect::<BTreeMap<_, _>>().into_values();
            let mut current: Vec<_> = latest.filter(|it| it.value.is_some()).collect();
            current.sort_by_key(|event| event.position);
            current
        };
        Page { events, position: self.end() }
    }

    fn append(
        &mut self,
        batch: &Batch,
        author: &Author,
        time: Timestamp,
    ) -> Result<Position, AppendError> {
        if let Some(position) = self.batches.get(&batch.id) {
            return Ok(*position);
        }
        let conflict = self.events.iter().find(|Event { key, position, .. }| {
            let is_read = batch.reads.iter().any(|it| key.starts_with(it));
            *position > batch.after && (is_read || batch.events.contains_key(key))
        });
        if conflict.is_some() || Some(batch.after) < self.compacted {
            self.conflicts += 1;
            return Err(AppendError::Conflict);
        }
        // Up to 100 bytes are the key and the author.
        let mut size = 0;
        for (key, value) in &batch.events {
            let event = value.as_ref().map_or(0, |value| value.bytes().len());
            size += event + 100;
            if event > (1 << 20) + 1000 || size > 8 << 20 {
                return Err(AppendError::TooLarge(key.clone()));
            }
        }
        let input = match &batch.call {
            Some(Call { input: Input::Request(digest), .. }) => Some(digest),
            _ => None,
        };
        let mut used = batch.events.values().flatten().flat_map(Encoded::blobs).chain(input);
        if let Some(missing) = used.find(|digest| !self.blobs.contains_key(digest)) {
            return Err(AppendError::MissingBlob(*missing));
        }
        let author = match (author, &batch.call) {
            (Author::Host(host), Some(call)) => Author::App(call.clone(), host.clone()),
            (author, _) => author.clone(),
        };
        for (key, value) in batch.events.clone() {
            let position = (self.events.len() as u64 + 1).into();
            self.events.push(Event { key, value, position, time, author: author.clone() });
        }
        if !self.is_lagging {
            self.durable = self.events.len();
        }
        self.batches.insert(batch.id, self.end());
        Ok(self.end())
    }
}

impl Memory {
    pub(crate) fn new() -> Self {
        Self {
            state: Arc::default(),
            changed: Arc::default(),
            start: Instant::now(),
            author: Author::Locket,
            is_durable: true,
            is_local: false,
        }
    }

    /// Returns the log for the events of `author`.
    pub(crate) fn of(&self, author: Author) -> Self {
        Self { author, ..self.clone() }
    }

    /// Returns the log for the process that serves it.
    pub(crate) fn local(&self) -> Self {
        Self { is_local: true, ..self.clone() }
    }

    /// From now on, events are durable only after [`write`](Self::write).
    pub(crate) fn lag(&self) {
        self.state().is_lagging = true;
    }

    /// Compacts the events that are durable.
    pub(crate) fn compact(&self) {
        let mut state = self.state();
        state.compacted = Some((state.durable as u64).into());
    }

    /// Makes every event durable.
    pub(crate) fn write(&self) {
        let mut state = self.state();
        if state.durable < state.events.len() {
            state.durable = state.events.len();
            self.changed.notify_waiters();
        }
    }

    /// Loses the events that are not durable, as if the log host failed and started again.
    pub(crate) fn fail(&self) {
        let mut state = self.state();
        let durable = state.durable;
        state.events.truncate(durable);
        state.batches.retain(|_, position| u64::from(*position) <= durable as u64);
        state.failures += 1;
        self.changed.notify_waiters();
    }

    /// Waits until the log host fails.
    pub(crate) async fn failed(&self) {
        let failures = self.state().failures;
        loop {
            let changed = self.changed.notified();
            if self.state().failures > failures {
                return;
            }
            changed.await;
        }
    }

    /// Returns the time of the log host.
    pub(crate) fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH + self.start.elapsed()
    }

    /// Returns the events that are durable.
    pub(crate) fn durable(&self) -> Vec<Event> {
        let state = self.state();
        state.events[..state.durable].to_vec()
    }

    /// Waits until the first `length` events are durable, if the futures of this log do. Returns
    /// whether the log host has not failed since it had failed `failures` times.
    async fn is_released(&self, length: usize, failures: usize) -> bool {
        loop {
            let changed = self.changed.notified();
            {
                let state = self.state();
                if state.failures > failures {
                    return false;
                }
                if !self.is_durable || state.durable >= length {
                    return true;
                }
            }
            changed.await;
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("no panic")
    }

    pub(crate) fn events(&self) -> Vec<Event> {
        self.state().events.clone()
    }

    pub(crate) fn conflicts(&self) -> usize {
        self.state().conflicts
    }

    fn blob(&self, digest: Digest, offset: u64) -> Option<impl AsyncRead + use<>> {
        let contents = self.state().blobs.get(&digest)?.clone();
        let is_damaged = offset == 0 && Digest::from(blake3::hash(&contents)) != digest;
        let error = || io::Error::new(InvalidData, format!("the blob {digest} is damaged"));
        let mut blob = Cursor::new(contents);
        blob.set_position(offset);
        let error = is_damaged.then(|| Err::<Bytes, _>(error()));
        Some(blob.chain(StreamReader::new(stream::iter(error))))
    }

    /// Replaces the contents of a blob.
    pub(crate) fn damage(&self, digest: Digest) {
        self.state().blobs.insert(digest, "damaged".into());
    }

    /// Returns a log of its own with the first `length` events of this one.
    pub(crate) fn before(&self, length: usize) -> Self {
        let state = self.state();
        let (events, blobs) = (state.events[..length].to_vec(), state.blobs.clone());
        let state = State { events, blobs, durable: length, ..State::default() };
        Self { state: Arc::new(Mutex::new(state)), ..self.clone() }
    }
}

/// A host repeats what the log host has not replied to when it failed.
impl Log for Memory {
    fn ordered(&self) -> Self {
        Self { is_durable: !self.is_local, ..self.clone() }
    }

    async fn read(&self, prefixes: &[Key], after: Option<Position>) -> Page {
        loop {
            let changed = self.changed.notified();
            let (page, length, failures) = {
                let state = self.state();
                (state.read(prefixes, after), state.events.len(), state.failures)
            };
            if after.is_some() && page.events.is_empty() {
                changed.await;
            } else if self.is_released(length, failures).await {
                return page;
            }
        }
    }

    async fn append(&self, batch: Batch) -> Result<Position, AppendError> {
        loop {
            yield_now().await;
            let time = self.now();
            let (position, length, failures) = {
                let mut state = self.state();
                let position = state.append(&batch, &self.author, time);
                (position, state.events.len(), state.failures)
            };
            self.changed.notify_waiters();
            if self.is_released(length, failures).await {
                return position;
            }
        }
    }

    async fn store(&self, contents: impl AsyncRead + Send) -> io::Result<Digest> {
        let mut bytes = Vec::new();
        pin!(contents).read_to_end(&mut bytes).await?;
        let digest = blake3::hash(&bytes).into();
        self.state().blobs.insert(digest, bytes.into());
        Ok(digest)
    }

    async fn load(&self, digest: Digest, offset: u64) -> Option<impl AsyncRead + Send> {
        yield_now().await;
        self.blob(digest, offset)
    }
}

/// A web request as the log keeps it.
#[derive(Clone, Deserialize)]
struct Visit {
    seed: [u8; 32],
    #[serde(with = "jiff::fmt::serde::timestamp::millisecond::required")]
    time: Timestamp,
    #[serde(with = "http_serde::method")]
    method: http::Method,
    #[serde(with = "http_serde::uri")]
    url: http::Uri,
    #[serde(with = "http_serde::header_map")]
    headers: http::HeaderMap,
    body: Bytes,
}

/// What an app has before a call: the log as it was, and the time and the seed of a web request.
/// It catches the batch of the call.
#[derive(Clone)]
struct Past {
    log: Arc<Mutex<Memory>>,
    visit: Arc<Mutex<Option<Visit>>>,
    caught: Arc<Mutex<Option<Batch>>>,
}

impl Past {
    fn log(&self) -> Memory {
        self.log.lock().expect("no panic").clone()
    }
}

impl Log for Past {
    fn ordered(&self) -> Self {
        self.clone()
    }

    async fn read(&self, prefixes: &[Key], after: Option<Position>) -> Page {
        self.log().read(prefixes, after).await
    }

    async fn append(&self, batch: Batch) -> Result<Position, AppendError> {
        if batch.call.is_none() {
            return self.log().append(batch).await;
        }
        self.caught.lock().expect("no panic").get_or_insert(batch);
        pending().await
    }

    async fn store(&self, contents: impl AsyncRead + Send) -> io::Result<Digest> {
        self.log().store(contents).await
    }

    async fn load(&self, digest: Digest, offset: u64) -> Option<impl AsyncRead + Send> {
        yield_now().await;
        self.log().blob(digest, offset)
    }
}

impl Outside for Past {
    async fn send(&self, _: http::Request<Body>) -> io::Result<http::Response<Body>> {
        pending().await
    }

    async fn run(&self, _: Command) -> Output {
        pending().await
    }

    /// Returns the time of the web request, and then one before which no call waits.
    fn now(&self) -> Timestamp {
        self.visit.lock().expect("no panic").take().map_or(Timestamp::MAX, |visit| visit.time)
    }

    fn seed(&self) -> [u8; 32] {
        self.visit.lock().expect("no panic").as_ref().expect("a web request").seed
    }
}

/// Runs every call of a log again on fresh runtimes, from the events before it and the blobs alone,
/// and checks that it publishes the same events. Returns the number of the calls.
pub(crate) async fn repeat(log: &Memory) -> Result<usize> {
    let events = log.events();
    let past = Past {
        log: Arc::new(Mutex::new(log.before(0))),
        visit: Arc::default(),
        caught: Arc::default(),
    };
    let mut runtimes = BTreeMap::new();
    let (mut calls, mut length) = (0, 0);
    for batch in events.chunk_by(|one, other| one.author == other.author) {
        let before = log.before(length);
        length += batch.len();
        let Author::App(call, host) = &batch[0].author else { continue };
        let configuration = &events[usize::try_from(u64::from(call.configuration))? - 1];
        let signed = configuration.decode::<Signed<Configuration>>()?.expect("a configuration");
        let locket = SecretKey::from_bytes(&[1; 32]).public();
        let declared = signed.verify(&locket)?.declared.decode::<Declared>()?;

        *past.log.lock().expect("no panic") = before.of(Author::Host(host.clone()));
        *past.caught.lock().expect("no panic") = None;
        if !runtimes.contains_key(host) {
            let runtime = Runtime::new(host.clone(), key(host), past.clone(), past.clone());
            runtimes.insert(host.clone(), runtime);
        }
        let declared = &declared.apps[&call.app];
        let app = runtimes[host].load(call.app.clone(), declared, configuration).await?;
        let caught = async {
            loop {
                if let Some(batch) = past.caught.lock().expect("no panic").take() {
                    return batch;
                }
                sleep(Duration::from_millis(1)).await;
            }
        };
        let caught = async {
            let caught = timeout(Duration::from_secs(60), caught).await;
            caught.unwrap_or_else(|_| {
                for Event { position, key, value, author, .. } in &events[..length] {
                    println!("{position} {key} {} {author:?}", value.is_some());
                }
                panic!("{call:?} is not repeated on {host}")
            })
        };
        let again = if let Input::Request(digest) = call.input {
            let mut blob = Vec::new();
            let contents = log.load(digest, 0).await.expect("the request is stored");
            pin!(contents).read_to_end(&mut blob).await?;
            let visit = postcard::from_bytes::<Visit>(&blob)?;
            let mut request = http::Request::new(visit.body.clone());
            *request.method_mut() = visit.method.clone();
            *request.uri_mut() = visit.url.clone();
            *request.headers_mut() = visit.headers.clone();
            *past.visit.lock().expect("no panic") = Some(visit);
            tokio::select! { again = caught => again, _ = app.respond(request) => unreachable!() }
        } else {
            *past.visit.lock().expect("no panic") = None;
            tokio::select! { again = caught => again, () = app.run() => unreachable!() }
        };
        assert_eq!(again.call.as_ref(), Some(call));
        let events = batch.iter().map(|event| (event.key.clone(), event.value.clone()));
        assert_eq!(again.events, events.collect(), "{call:?}");
        calls += 1;
    }
    Ok(calls)
}

/// Publishes the next configuration, which has `apps`, and returns its event.
pub(crate) async fn deploy(log: &impl Log, apps: &BTreeMap<AppName, App>) -> Event {
    let key = SecretKey::from_bytes(&[1; 32]);
    let configuration = async || {
        let page = log.read(&[Signed::<Configuration>::key("")], None).await;
        (page.position, page.events.into_iter().next())
    };
    loop {
        let (position, current) = configuration().await;
        let current = current.map(|event| Configuration::accept(&event, &key.public(), 0));
        let number = current.map_or(1, |current| current.expect("it is valid").number + 1);
        let declared = Encoded::new(&Declared { apps: apps.clone(), ..Default::default() });
        let next =
            Configuration { number, hosts: BTreeMap::new(), declared, commit: String::new() };
        let mut batch = Batch::after(position);
        begin(log, &mut batch, apps, &WORLDS).await;
        batch.publish("", Some(&Signed::new(&next, &key)));
        match log.append(batch).await {
            Err(AppendError::Conflict) => {}
            appended => {
                appended.expect("the components are stored");
                return configuration().await.1.expect("it is published");
            }
        }
    }
}

/// Returns the seeds of a test that generates its histories, and prints each before it is used.
///
/// `SEED` is the first one, or a random number, and `SEEDS` is how many there are.
pub(crate) fn seeds(default: u64) -> impl Iterator<Item = u64> {
    let number = |name: &str| env::var(name).ok().and_then(|text| text.parse::<u64>().ok());
    let start = number("SEED").unwrap_or_else(rand::random);
    let seeds = number("SEEDS").unwrap_or(if number("SEED").is_some() { 1 } else { default });
    let seeds = (0..seeds).map(move |n| start.wrapping_add(n));
    seeds.inspect(|seed| println!("SEED={seed}"))
}

/// A locket whose log is in memory.
pub(crate) struct Locket {
    pub(crate) log: Memory,
}

impl Locket {
    pub(crate) fn new() -> Self {
        Self { log: Memory::new() }
    }

    pub(crate) fn log(&self, name: &str) -> Memory {
        self.log.of(Author::Host(host(name)))
    }

    pub(crate) fn runtime<O: Outside>(&self, name: &str, outside: O) -> Arc<Runtime<Memory, O>> {
        Runtime::new(host(name), key(&host(name)), self.log(name), outside)
    }

    /// Stores the component `name`, and returns the app with its arguments.
    pub(crate) async fn app<const N: usize>(
        &self,
        name: &str,
        hosts: &[&str],
        arguments: [(&str, Argument); N],
    ) -> App {
        let component = self.log("server").store(component(name)).await.expect("a blob");
        let hosts = hosts.iter().map(|name| host(name)).collect();
        let arguments = arguments.map(|(name, argument)| (name.to_owned(), argument)).into();
        App { hosts, component, arguments }
    }

    /// Publishes a configuration with `apps`, and returns its event.
    pub(crate) async fn deploy(&self, apps: &BTreeMap<AppName, App>) -> Event {
        deploy(&self.log.of(Author::Locket), apps).await
    }

    pub(crate) async fn publish<T: Record>(&self, id: &str, value: Option<&T>) -> Position {
        let log = self.log("server");
        loop {
            let mut batch = Batch::after(log.read(&[], None).await.position);
            batch.publish(id, value);
            match log.append(batch).await {
                Err(AppendError::Conflict) => {}
                appended => return appended.expect("it has no blobs"),
            }
        }
    }

    pub(crate) async fn current<T: Record>(&self, id: &str) -> Option<T> {
        let key = T::key(id);
        let page = self.log("server").read(slice::from_ref(&key), None).await;
        let event = page.events.into_iter().find(|event| event.key == key)?;
        event.decode().expect("the value has its shape")
    }

    /// Waits until the key has a value.
    pub(crate) async fn wait<T: Record>(&self, id: &str) -> T {
        let found = async {
            let mut after = None;
            loop {
                if let Some(value) = self.current(id).await {
                    return value;
                }
                let page = self.log("server").read(&[Key::ALL], after).await;
                after = Some(page.position);
            }
        };
        let found = timeout(Duration::from_secs(3600), found).await;
        let failures = self.log("server").read(&[Failed::key("")], None).await.events;
        let failures = failures.iter().map(Event::decode::<Failed>).collect::<Vec<_>>();
        found.unwrap_or_else(|_| panic!("nothing has published {}/{id}: {failures:?}", T::TYPE))
    }
}

/// A request, and when it was sent.
type Sent = (Instant, http::Request<Bytes>);

pub(crate) fn full(contents: impl Into<Bytes>) -> Body {
    Body::new(Full::new(contents.into()).map_err(|never| match never {}))
}

/// Receives the body of a request.
pub(crate) async fn receive(request: http::Request<Body>) -> io::Result<http::Request<Bytes>> {
    let (head, body) = request.into_parts();
    Ok(http::Request::from_parts(head, body.collect().await?.to_bytes()))
}

/// An outside whose service returns the statuses of a script, and then 200.
#[derive(Clone)]
pub(crate) struct Script {
    start: Instant,
    pub(crate) statuses: Arc<Mutex<VecDeque<Option<u16>>>>,
    pub(crate) sent: Arc<Mutex<Vec<Sent>>>,
    pub(crate) commands: Arc<Mutex<Vec<Command>>>,
}

impl Script {
    /// `None` is a failed connection.
    pub(crate) fn new(statuses: &[Option<u16>]) -> Self {
        let statuses = Arc::new(Mutex::new(statuses.to_vec().into()));
        Self { start: Instant::now(), statuses, sent: Arc::default(), commands: Arc::default() }
    }

    pub(crate) fn sent(&self) -> Vec<Sent> {
        self.sent.lock().expect("no panic").clone()
    }
}

impl Default for Script {
    fn default() -> Self {
        Self::new(&[])
    }
}

impl Outside for Script {
    async fn send(&self, request: http::Request<Body>) -> io::Result<http::Response<Body>> {
        let request = receive(request).await?;
        let is_long = request.uri().path() == "/long";
        self.sent.lock().expect("no panic").push((Instant::now(), request));
        let status = self.statuses.lock().expect("no panic").pop_front().unwrap_or(Some(200));
        let status = status.ok_or(io::ErrorKind::ConnectionRefused)?;
        let body = if is_long { vec![0; 3_000_000].into() } else { Bytes::from_static(b"done") };
        let response = http::Response::builder().status(status).header("x-id", "7");
        Ok(response.body(full(body)).expect("a response"))
    }

    async fn run(&self, command: Command) -> Output {
        yield_now().await;
        let is_long = command.arguments == ["long"];
        let stdout = if is_long { vec![0; 3_000_000] } else { command.input.clone() };
        self.commands.lock().expect("no panic").push(command);
        Output { status: Some(3), stdout, stderr: Vec::new() }
    }

    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH + self.start.elapsed()
    }

    fn seed(&self) -> [u8; 32] {
        [7; 32]
    }
}
