use std::{
    collections::BTreeMap,
    fmt,
    sync::{Arc, LazyLock, Mutex, PoisonError, Weak},
};

use bytes::Bytes;
use http::{HeaderValue, StatusCode, Uri};
use jiff::Timestamp;
use locket_core::{
    self as core, Answer, AppName, AppendError, Argument, Batch, Call, Command, Configuration,
    Digest, Encoded, Event, Failed, Handled, HostName, Input, Key, Log, Output, Position, Record,
    Request, SecretKey, Signed, load_into,
};
use locket_protocol::app::{self as rules, Handler, Next};
use wasmtime::{
    Config, Engine, Result,
    component::{Component, ComponentExportIndex, InstancePre},
    error::Context,
};
use wasmtime_wasi_http::p3::bindings::ServicePre;

use crate::{
    EventType, Outside, Shape, World,
    call::{State, Transaction, Visit, linker},
    effects::{Account, commands, requests},
};

/// Runs the apps of a host.
///
/// The apps read the [`ordered`](Log::ordered) log. Their effects, which are requests to accounts
/// and web responses, wait until the events before them are durable.
pub struct Runtime<L: 'static, O> {
    host: HostName,
    key: SecretKey,
    log: Arc<L>,
    durable: Arc<L>,
    outside: Arc<O>,
}

static ENGINE: LazyLock<Engine> = LazyLock::new(|| {
    let mut config = Config::new();
    config
        .wasm_component_model_async(true)
        .wasm_component_model_implements(true)
        // The same call has the same result, and uses the same fuel, on every processor.
        .cranelift_nan_canonicalization(true)
        .relaxed_simd_deterministic(true)
        .memory_init_cow(false)
        .consume_fuel(true);
    Engine::new(&config).expect("the processor is supported")
});

/// The components that the apps of this process use, by which none of them is compiled again.
static COMPILED: Mutex<BTreeMap<Digest, Weak<Compiled>>> = Mutex::new(BTreeMap::new());

struct Compiled {
    world: World,
    component: Component,
}

impl Compiled {
    /// Compiles the component `digest`, unless an app uses it.
    async fn load(log: &impl Log, digest: Digest) -> Result<Arc<Self>> {
        let all = || COMPILED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(compiled) = all().get(&digest).and_then(Weak::upgrade) {
            return Ok(compiled);
        }
        let bytes = load_into(log, digest, || Ok(Vec::new())).await?;
        let bytes = bytes.with_context(|| format!("the log has no blob {digest}"))?;
        let (world, component) = (World::of(&bytes)?, Component::new(&ENGINE, &bytes)?);
        let compiled = Arc::new(Self { world, component });
        let mut all = all();
        all.retain(|_, compiled| compiled.strong_count() > 0);
        all.insert(digest, Arc::downgrade(&compiled));
        Ok(compiled)
    }
}

/// A component that is linked to its arguments.
struct Loaded<L: 'static> {
    /// Remains in [`COMPILED`] while the app exists.
    _compiled: Arc<Compiled>,
    component: InstancePre<State<L>>,
    service: Option<ServicePre<State<L>>>,
    rules: rules::App,
    /// The shape of the values and the function of each handler.
    handlers: Vec<(Shape, ComponentExportIndex)>,
    accounts: BTreeMap<String, Account>,
}

impl<L: Log + 'static, O: Outside> Runtime<L, O> {
    /// Creates a runtime on the host `host`, which has the key `key`.
    pub fn new(host: HostName, key: SecretKey, log: L, outside: O) -> Self {
        let (log, durable, outside) = (Arc::new(log.ordered()), Arc::new(log), Arc::new(outside));
        Self { host, key, log, durable, outside }
    }

    /// Loads an app of a configuration, and links it to its arguments.
    ///
    /// `configuration` is the event that contains the app.
    ///
    /// # Errors
    ///
    /// Returns an error if the log does not have the component, if [`link`](crate::link) would
    /// reject the app, or if the token of an account is not encrypted for this host.
    pub async fn load(
        &self,
        name: AppName,
        app: &core::App,
        configuration: &Event,
    ) -> Result<App<L, O>> {
        Ok(App {
            loaded: self.link(&name, app, configuration.position).await?,
            name,
            configuration: configuration.position,
            secret: blake3::hash(&postcard::to_stdvec(&configuration.value)?),
            host: self.host.clone(),
            log: self.log.clone(),
            durable: self.durable.clone(),
            outside: self.outside.clone(),
        })
    }

    /// Runs the commands of an app for this host, if a configuration contains `app` and permits them.
    #[must_use]
    pub fn commands(
        &self,
        name: AppName,
        app: core::App,
    ) -> Option<impl Future<Output = ()> + Send + use<L, O>> {
        let (host, log, outside) = (self.host.clone(), self.durable.clone(), self.outside.clone());
        let is_permitted = app.arguments.values().any(|it| *it == Argument::Root(host.clone()));
        is_permitted
            .then_some(async move { commands(&log, &outside, &name, &host, &app.hosts).await })
    }

    async fn link(
        &self,
        name: &AppName,
        app: &core::App,
        configuration: Position,
    ) -> Result<Loaded<L>> {
        let compiled = Compiled::load(&*self.log, app.component).await?;
        let Compiled { world, component } = &*compiled;
        let linker = linker(&ENGINE, name, world, &app.arguments)?;
        let mut accounts = BTreeMap::new();
        for (account, argument) in &app.arguments {
            let Argument::Account { origin, token } = argument else { continue };
            let token = token.get(&self.host).context("the account has no token for this host")?;
            let token = [b"Bearer ", token.decrypt(&self.key)?.trim_ascii()].concat();
            let mut authorization = HeaderValue::try_from(token)?;
            authorization.set_sensitive(true);
            let origin = origin.parse::<Uri>()?;
            accounts.insert(account.clone(), Account { origin, authorization });
        }
        let key = Signed::<Configuration>::key("");
        let mut rules = rules::App { key, configuration, handlers: Vec::new() };
        let mut handlers = Vec::new();
        for (ty, EventType { interface, shape, .. }) in &world.handles {
            let interface = component.get_export_index(None, interface);
            let handle = interface.and_then(|it| component.get_export_index(Some(&it), "handle"));
            let handle = handle.with_context(|| format!("no function handles `{ty}`"))?;
            let id = format!("{name}/{ty}");
            rules.handlers.push(Handler {
                // An app receives the outcomes of its own effects.
                events: match ty.as_str() {
                    Answer::TYPE => Answer::key(name),
                    Output::TYPE => Output::key(name),
                    ty => ty.into(),
                },
                handled: Handled::key(&id),
                failed: Failed::key(&id),
            });
            handlers.push((shape.clone(), handle));
        }
        let component = linker.instantiate_pre(component)?;
        let service = world.web.then(|| ServicePre::new(component.clone())).transpose()?;
        Ok(Loaded { _compiled: compiled, component, service, rules, handlers, accounts })
    }
}

/// An app that runs on this host.
///
/// Each call has a new instance of the component, and its events are one batch. A call whose reads
/// have changed before the append is discarded and repeated.
pub struct App<L: 'static, O> {
    name: AppName,
    configuration: Position,
    /// The digest of the configuration, which only readers of the log know.
    secret: blake3::Hash,
    host: HostName,
    loaded: Loaded<L>,
    log: Arc<L>,
    durable: Arc<L>,
    outside: Arc<O>,
}

impl<L: Log + 'static, O: Outside> App<L, O> {
    /// Handles the events of the log, and performs the requests of the app. It does not return.
    ///
    /// The deployment has set the position from which it handles each event type. If a call fails,
    /// the app publishes `failed` and handles no further event. It begins with the same event under
    /// a later configuration, under which every app is loaded and run again.
    ///
    /// Dropping the future stops the app at any point, and running it again continues.
    pub async fn run(&self) {
        let Self { name, host, durable, outside, .. } = self;
        let requests = requests(durable, outside, name, host, &self.loaded.accounts);
        tokio::join!(self.handle(), requests);
    }

    /// Answers a web request.
    ///
    /// The events of the call and every event before them are durable when this returns. The
    /// response has the status 404 if the app has no web handler, 500 if the call fails, and 503 if
    /// there is a later configuration.
    ///
    /// Dropping the future ends the call. Its events may still be appended.
    pub async fn respond(&self, request: http::Request<Bytes>) -> http::Response<Bytes> {
        let Some(service) = &self.loaded.service else { return status(StatusCode::NOT_FOUND) };
        let (head, body) = request.into_parts();
        let (seed, time) = (self.outside.seed(), self.outside.now());
        let http::request::Parts { method, uri: url, headers, .. } = head;
        let visit = Encoded::new(&Visit { seed, time, method, url, headers, body });
        // The call receives what the blob contains.
        let Ok(decoded) = visit.decode::<Visit>() else { return status(StatusCode::BAD_REQUEST) };
        let digest = blake3::hash(visit.bytes()).into();
        loop {
            let states = [Signed::<Configuration>::key(""), Failed::key(&self.name)];
            let page = self.log.read(&states, None).await;
            // r[app.configuration]
            if !page.events.iter().any(|event| event.position == self.configuration) {
                return status(StatusCode::SERVICE_UNAVAILABLE);
            }
            let [configuration, failed] = states;
            let input = Input::Request(digest);
            let transaction =
                self.transaction(page.position, [configuration], input, decoded.time, decoded.seed);
            let ended = State::respond(service, &decoded, transaction).await;
            let Some((result, mut batch)) = ended else { continue };
            let response = result.unwrap_or_else(|reason| {
                batch.events.clear();
                // One failure is published until the next configuration, whatever visitors send.
                if page.events.iter().all(|event| event.key != failed) {
                    batch.publish(&self.name, Some(&Failed { reason }));
                }
                status(StatusCode::INTERNAL_SERVER_ERROR)
            });
            if batch.events.is_empty() {
                // A call that only reads leaves nothing in the log.
                batch.call = None;
            } else if let Err(error) = self.durable.store(&visit.bytes()[..]).await {
                tracing::error!("a web request can't be stored: {error}");
                return status(StatusCode::INTERNAL_SERVER_ERROR);
            }
            match self.durable.append(batch).await {
                Ok(_) => return response,
                Err(AppendError::Conflict) => {}
                Err(error) => {
                    tracing::error!("a web call can't be appended: {error}");
                    return status(StatusCode::INTERNAL_SERVER_ERROR);
                }
            }
        }
    }

    /// Handles the events after the positions of the app, one after another, until a call fails or
    /// there is a later configuration.
    async fn handle(&self) {
        let Loaded { rules, handlers, component, .. } = &self.loaded;
        let (states, prefixes) = (rules.state(), rules.prefixes());
        let (mut events, mut known, mut read) = (Vec::new(), Vec::new(), Position::default());
        loop {
            let state = self.log.read(&states, None).await;
            let next = rules.next(&view(&state.events), &known, read);
            let (event, handler): (&Event, _) = match next {
                Next::End => return,
                Next::Read(after) => {
                    let page = self.log.read(&prefixes, Some(after)).await;
                    (known, events, read) = (view(&page.events), page.events, page.position);
                    continue;
                }
                Next::Call { event, handler } => (&events[event], handler),
            };
            let input = Input::Event(event.position);
            let id = format!("{}@{}", self.name, event.position);
            let seed = *blake3::keyed_hash(self.secret.as_bytes(), id.as_bytes()).as_bytes();
            let transaction =
                self.transaction(state.position, states.clone(), input, event.time, seed);
            let (shape, handle) = &handlers[handler];
            let ended = State::handle(component, shape, handle, event, transaction).await;
            let Some((mut result, mut batch)) = ended else { continue };
            let Handler { handled, failed, .. } = &rules.handlers[handler];
            if result.is_ok() {
                let position = Handled { position: Some(event.position.into()) };
                batch.events.insert(handled.clone(), Some(Encoded::new(&position)));
                result = match self.log.append(batch.clone()).await {
                    Ok(_) | Err(AppendError::Conflict) => Ok(()),
                    Err(error) => Err(error.to_string()),
                };
            }
            if let Err(reason) = result {
                batch.events = [(failed.clone(), Some(Encoded::new(&Failed { reason })))].into();
                // On a conflict, the event is handled again.
                let _ = self.log.append(batch).await;
            }
        }
    }

    /// Returns a transaction that is computed from the state of the log at `after`.
    fn transaction(
        &self,
        after: Position,
        reads: impl IntoIterator<Item = Key>,
        input: Input,
        time: Timestamp,
        seed: [u8; 32],
    ) -> Transaction<L> {
        let (app, configuration) = (self.name.clone(), self.configuration);
        let mut batch = Batch::after(after);
        batch.call = Some(Call { app, configuration, input });
        batch.reads.extend(reads);
        let outside = Arc::clone(&self.outside);
        let now = Box::new(move || outside.now());
        Transaction { log: Arc::clone(&self.log), now, time, seed, batch: Mutex::new(batch) }
    }
}

/// Returns the events as the [`rules`] receive them.
fn view(events: &[Event]) -> Vec<rules::Event> {
    let view = |event: &Event| {
        let handled = event.decode::<Handled>().ok().flatten();
        let handled = handled.map(|it| it.position.map_or(event.position, Position::from));
        rules::Event { key: event.key.clone(), position: event.position, handled }
    };
    events.iter().map(view).collect()
}

/// Adds to the batch of a deployment the state with which its apps begin.
///
/// Each event type that is new to an app gets a position. The positions of the types that an app no
/// longer handles, the effects that its arguments no longer permit, and every failure are removed.
/// The batch conflicts with a call that changes this state.
///
/// # Panics
///
/// Panics if `worlds` does not have the world of a component.
pub async fn begin(
    log: &impl Log,
    batch: &mut Batch,
    apps: &BTreeMap<AppName, core::App>,
    worlds: &BTreeMap<Digest, World>,
) {
    let mut kept = Vec::new();
    for (app, core::App { component, arguments, .. }) in apps {
        for ty in worlds[component].handles.keys() {
            batch.publish(format_args!("{app}/{ty}"), Some(&Handled { position: None }));
        }
        kept.extend(arguments.iter().filter_map(|(name, argument)| match argument {
            Argument::Account { .. } => Some(Request::key(format_args!("{app}/{name}"))),
            Argument::Root(host) => Some(Command::key(format_args!("{app}/{host}"))),
            Argument::Setting(_) => None,
        }));
    }
    kept.extend(batch.events.keys().filter(|key| key.type_name() == Handled::TYPE).cloned());
    let revoked = [Request::key(""), Command::key(""), Failed::key("")];
    let states = revoked.iter().cloned().chain([Handled::key("")]).collect::<Vec<_>>();
    for Event { key, .. } in log.read(&states, None).await.events {
        if kept.iter().any(|kept| key.starts_with(kept)) {
            batch.events.remove(&key);
        } else {
            batch.events.insert(key, None);
        }
    }
    batch.reads.extend(revoked);
}

fn status(status: StatusCode) -> http::Response<Bytes> {
    let mut response = http::Response::default();
    *response.status_mut() = status;
    response
}

impl<L: 'static, O> fmt::Debug for Runtime<L, O> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Runtime").field("host", &self.host).finish_non_exhaustive()
    }
}

impl<L: 'static, O> fmt::Debug for App<L, O> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("App").field("name", &self.name).finish_non_exhaustive()
    }
}
