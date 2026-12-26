use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt, slice,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use bytes::Bytes;
use http::{HeaderValue, StatusCode, Uri};
use locket_core::{
    self as core, Answer, AppName, AppendError, Argument, Author, Batch, Call, Configuration,
    Encoded, Event, Failed, Handled, HostName, Input, Key, Log, Position, Record, Request,
    SecretKey, Signed,
};
use tokio::io::AsyncReadExt;
use wasmtime::{
    Config, Engine, Result,
    component::{Component, ComponentExportIndex, InstancePre},
    error::Context,
};
use wasmtime_wasi_http::p3::bindings::ServicePre;

use crate::{
    Outside, Shape, World,
    call::{Ended, State, Visit, linker},
    requests::{Account, perform},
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
    engine: Engine,
    /// The apps that have been loaded, by which an app that has not changed is not compiled again.
    loaded: Mutex<LoadedApps<L>>,
}

type LoadedApps<L> = BTreeMap<AppName, (core::App, Arc<Loaded<L>>)>;

/// A component that is linked to its arguments.
struct Loaded<L: 'static> {
    component: InstancePre<State<L>>,
    service: Option<ServicePre<State<L>>>,
    handlers: BTreeMap<String, (Shape, ComponentExportIndex)>,
    accounts: Arc<BTreeMap<String, Account>>,
}

impl<L: Log + 'static, O: Outside> Runtime<L, O> {
    /// Creates a runtime on the host `host`, which has the key `key`.
    ///
    /// # Errors
    ///
    /// Returns an error if the processor is not supported.
    pub fn new(host: HostName, key: SecretKey, log: L, outside: O) -> Result<Self> {
        let mut config = Config::new();
        config
            .wasm_component_model_async(true)
            .wasm_component_model_implements(true)
            // The same call has the same result, and uses the same fuel, on every processor.
            .cranelift_nan_canonicalization(true)
            .relaxed_simd_deterministic(true)
            .memory_init_cow(false)
            .consume_fuel(true);
        let engine = Engine::new(&config)?;
        let (log, durable, outside) = (Arc::new(log.ordered()), Arc::new(log), Arc::new(outside));
        Ok(Self { host, key, log, durable, outside, engine, loaded: Mutex::default() })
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
        let loaded = self.loaded().get(&name).filter(|(it, _)| it == app).map(|it| it.1.clone());
        let loaded = match loaded {
            Some(loaded) => loaded,
            None => Arc::new(self.compile(&name, app).await?),
        };
        self.loaded().insert(name.clone(), (app.clone(), Arc::clone(&loaded)));
        Ok(App {
            name,
            configuration: configuration.position,
            secret: blake3::hash(&postcard::to_stdvec(&configuration.value)?),
            host: self.host.clone(),
            loaded,
            log: self.log.clone(),
            durable: self.durable.clone(),
            outside: self.outside.clone(),
        })
    }

    fn loaded(&self) -> MutexGuard<'_, LoadedApps<L>> {
        self.loaded.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn compile(&self, name: &AppName, app: &core::App) -> Result<Loaded<L>> {
        let mut bytes = Vec::new();
        let blob = self.log.load(app.component).await;
        let blob = blob.with_context(|| format!("the log has no blob {}", app.component))?;
        Box::pin(blob).read_to_end(&mut bytes).await?;
        let world = World::of(&bytes)?;
        let component = Component::new(&self.engine, &bytes)?;
        let linker = linker(&self.engine, name, &world, &app.arguments)?;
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
        let mut handlers = BTreeMap::new();
        for (ty, shape) in &world.handles {
            let interface = component.get_export_index(None, &world.exports[ty]);
            let handle = interface.and_then(|it| component.get_export_index(Some(&it), "handle"));
            let handle = handle.with_context(|| format!("no function handles `{ty}`"))?;
            handlers.insert(ty.clone(), (shape.clone(), handle));
        }
        let component = linker.instantiate_pre(&component)?;
        let service = world.web.then(|| ServicePre::new(component.clone())).transpose()?;
        Ok(Loaded { component, service, handlers, accounts: Arc::new(accounts) })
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
    loaded: Arc<Loaded<L>>,
    log: Arc<L>,
    durable: Arc<L>,
    outside: Arc<O>,
}

/// The progress of an app as of the position `at`.
struct Progress {
    /// The position up to which each event type has been handled.
    handled: BTreeMap<String, Position>,
    at: Position,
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
        let requests = perform(durable, outside, name, host, &self.loaded.accounts);
        tokio::join!(self.handle(), requests);
    }

    /// Answers a web request.
    ///
    /// The events of the call and every event before them are durable when this returns. The
    /// response has the status 404 if the app has no web handler, and 500 if the call fails.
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
        let mut is_stored = false;
        loop {
            let failed = Key::of::<Failed>(&self.name);
            let page = self.log.read(slice::from_ref(&failed), None).await;
            let batch = self.batch(page.position, Input::Request(digest));
            let Ended { result, mut batch } =
                State::respond(service, &decoded, self.log.clone(), batch).await;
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
            } else if !is_stored {
                let stored = self.durable.store(&visit.bytes()[..]).await;
                is_stored = stored.is_ok();
            }
            match self.durable.append(batch).await {
                Ok(_) => return response,
                Err(AppendError::Conflict(_)) => {}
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
        let types = self.loaded.handlers.keys().map(|ty| {
            // An app receives the answers to its own requests.
            if ty == Answer::TYPE { Key::of::<Answer>(&self.name) } else { ty.as_str().into() }
        });
        let prefixes = types.chain(self.states()).collect::<Vec<_>>();
        let Some(mut progress) = self.progress().await else { return };
        let Some(mut read) = progress.handled.values().min().copied() else { return };
        let mut events = VecDeque::new();
        loop {
            events.retain(|event: &Event| {
                let handled = progress.handled.get(event.key.type_name());
                handled.is_some_and(|handled| event.position > *handled)
            });
            let Some(event) = events.front() else {
                let page = self.log.read(&prefixes, Some(read)).await;
                read = page.position;
                let is_state = |event: &Event| {
                    event.position > progress.at
                        && self.states().iter().any(|state| event.key.starts_with(state))
                };
                if page.events.iter().any(is_state) {
                    let Some(now) = self.progress().await else { return };
                    progress = now;
                }
                progress.at = progress.at.max(read);
                events.extend(page.events);
                continue;
            };
            let ty = event.key.type_name();
            let mut batch = self.batch(progress.at, Input::Event(event.position));
            batch.reads.extend(self.states());
            let (handle, log) = (&self.loaded.handlers[ty], self.log.clone());
            let Ended { result, mut batch } =
                State::handle(&self.loaded.component, handle, event, self.seed(event), log, batch)
                    .await;
            let has_failed = result.is_err();
            if let Err(reason) = result {
                batch.events.clear();
                batch.publish(&self.name, Some(&Failed { reason }));
            } else {
                let position = Some(event.position.into());
                batch.publish(format_args!("{}/{ty}", self.name), Some(&Handled { position }));
            }
            match self.log.append(batch).await {
                Ok(_) if has_failed => return,
                Ok(at) => {
                    progress.handled.insert(ty.to_owned(), event.position);
                    progress.at = at;
                }
                // A state of the app, or a value that the call has read, is a later one.
                Err(_) => {
                    let Some(now) = self.progress().await else { return };
                    progress = now;
                }
            }
        }
    }

    /// Returns the keys and prefixes on which it depends whether the app handles an event.
    fn states(&self) -> [Key; 3] {
        let (handled, failed) = (Key::of::<Handled>(&self.name), Key::of::<Failed>(&self.name));
        [Key::of::<Signed<Configuration>>(""), handled, failed]
    }

    /// Returns the progress of the app, or `None` if a call that handles an event has failed or there
    /// is a later configuration.
    async fn progress(&self) -> Option<Progress> {
        let page = self.log.read(&self.states(), None).await;
        let mut handled = BTreeMap::new();
        for event in page.events {
            if event.key.type_name() == <Signed<Configuration>>::TYPE {
                if event.position != self.configuration {
                    return None;
                }
            } else if let Ok(Some(Handled { position })) = event.decode() {
                let ty = event.key.id().rsplit('/').next().unwrap_or_default();
                handled.insert(ty.to_owned(), position.map_or(event.position, Position::from));
            } else if let Author::App(Call { input: Input::Event(_), .. }, _) = event.author {
                return None;
            }
        }
        Some(Progress { handled, at: page.position })
    }

    /// Returns the seed of the random numbers with which the app handles an event.
    fn seed(&self, event: &Event) -> [u8; 32] {
        let id = format!("{}@{}", self.name, event.position);
        *blake3::keyed_hash(self.secret.as_bytes(), id.as_bytes()).as_bytes()
    }

    fn batch(&self, position: Position, input: Input) -> Batch {
        let (app, configuration) = (self.name.clone(), self.configuration);
        let call = Some(Call { app, configuration, input });
        Batch { call, ..Batch::after(position) }
    }
}

/// Adds to the batch of a deployment the state with which its apps begin.
///
/// Each event type that an app did not handle before gets a position. Those of the types that it no
/// longer handles, every failure, and the state of the apps that are only in `old`, are removed. The
/// batch conflicts with a call that changes this state.
pub async fn begin(
    log: &impl Log,
    batch: &mut Batch,
    old: &BTreeMap<AppName, core::App>,
    apps: &BTreeMap<AppName, &World>,
) {
    let types = apps.iter().flat_map(|(app, world)| world.handles.keys().map(move |ty| (app, ty)));
    let new = types.map(|(app, ty)| Key::of::<Handled>(format_args!("{app}/{ty}")));
    let new: BTreeSet<_> = new.collect();
    let start = Encoded::new(&Handled { position: None });
    batch.events.extend(new.iter().map(|key| (key.clone(), Some(start.clone()))));
    let states = [Key::of::<Handled>(""), Key::of::<Request>(""), Key::of::<Failed>("")];
    for Event { key, .. } in log.read(&states, None).await.events {
        let app = key.id().split('/').next().and_then(|app| app.parse::<AppName>().ok());
        let is_request = key.type_name() == Request::TYPE;
        if new.contains(&key) || is_request && app.is_some_and(|app| apps.contains_key(&app)) {
            batch.events.remove(&key);
        } else {
            batch.events.insert(key, None);
        }
    }
    batch.reads.insert(Key::of::<Failed>(""));
    for app in old.keys().filter(|app| !apps.contains_key(*app)) {
        batch.reads.extend(states.iter().map(|state| Key::from(format!("{state}/{app}"))));
    }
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
