use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt, slice,
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use http::{HeaderValue, StatusCode, Uri};
use locket_core::{
    self as core, Answer, AppName, AppendError, Argument, Batch, Configuration, Event, Failed,
    Handled, HostName, Key, Log, Position, Record, Request, SecretKey, Signed,
};
use tokio::io::AsyncReadExt;
use wasmtime::{
    Config, Engine, Result,
    component::{Component, ComponentExportIndex, InstancePre},
    error::Context,
    format_err,
};
use wasmtime_wasi_http::p3::bindings::ServicePre;

use crate::{
    Outside, Shape, World,
    call::{Call, Ended, Inputs, linker},
    requests::{Account, perform},
};

/// Runs the apps of a host.
///
/// It uses the log in two ways. The apps read `log`, whose futures can complete before the events
/// are durable. The effects of the apps, which are requests to accounts and web responses, follow
/// `durable`, whose futures complete when every event that has been ordered up to then is durable.
/// A client of a remote log is both.
pub struct Runtime<L, D, O> {
    host: HostName,
    key: SecretKey,
    log: Arc<L>,
    durable: Arc<D>,
    outside: Arc<O>,
    engine: Engine,
}

impl<L: Log + 'static, D: Log + 'static, O: Outside> Runtime<L, D, O> {
    /// Creates a runtime on the host `host`, which has the key `key`.
    ///
    /// # Errors
    ///
    /// Returns an error if the processor is not supported.
    pub fn new(host: HostName, key: SecretKey, log: L, durable: D, outside: O) -> Result<Self> {
        /// The interval at which a call is interrupted to measure its processor time.
        const TICK: Duration = Duration::from_millis(10);

        let mut config = Config::new();
        config
            .wasm_component_model_async(true)
            .wasm_component_model_implements(true)
            .cranelift_nan_canonicalization(true)
            .epoch_interruption(true);
        let engine = Engine::new(&config)?;
        let ticks = engine.weak();
        std::thread::spawn(move || {
            while let Some(engine) = ticks.upgrade() {
                engine.increment_epoch();
                drop(engine);
                std::thread::sleep(TICK);
            }
        });
        let (log, durable, outside) = (Arc::new(log), Arc::new(durable), Arc::new(outside));
        Ok(Self { host, key, log, durable, outside, engine })
    }

    /// Loads an app of the configuration, and links it to its arguments.
    ///
    /// # Errors
    ///
    /// Returns an error if the log does not have the component, if [`link`](crate::link) would
    /// reject the app, or if the token of an account is not encrypted for this host.
    pub async fn load(&self, name: AppName, app: &core::App) -> Result<App<L, D, O>> {
        let mut bytes = Vec::new();
        let blob = self.log.load(app.component).await;
        let blob = blob.ok_or_else(|| format_err!("the log has no blob {}", app.component))?;
        Box::pin(blob).read_to_end(&mut bytes).await?;
        let world = World::of(&bytes)?;
        let component = Component::new(&self.engine, &bytes)?;
        let linker = linker(&self.engine, &name, &world, &app.arguments)?;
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
        Ok(App {
            name,
            host: self.host.clone(),
            hosts: app.hosts.clone(),
            component,
            service,
            handlers,
            accounts: Arc::new(accounts),
            log: self.log.clone(),
            durable: self.durable.clone(),
            outside: self.outside.clone(),
        })
    }

    /// Removes the state of every app that is not in `apps`: its position, its requests and its
    /// failure.
    ///
    /// `configuration` is the position of the configuration that contains `apps`. This does nothing
    /// if the log has a newer one.
    pub async fn retain(&self, configuration: Position, apps: &BTreeSet<AppName>) {
        let current = Key::of::<Signed<Configuration>>("");
        let states = [
            current.clone(),
            Key::of::<Handled>(""),
            Key::of::<Request>(""),
            Key::of::<Failed>(""),
        ];
        loop {
            let page = self.log.read(&states, None).await;
            let mut batch = Batch::after(page.position);
            batch.reads.insert(current.clone());
            for Event { key, position, .. } in page.events {
                if key == current {
                    if position != configuration {
                        return;
                    }
                    continue;
                }
                let of_unit = key.type_name() == Failed::TYPE && key.id().contains('/');
                let app = key.id().split('/').next().unwrap_or_default();
                if !of_unit && !apps.iter().any(|it| it.to_string() == app) {
                    batch.events.insert(key, None);
                }
            }
            if batch.events.is_empty() || self.log.append(batch).await.is_ok() {
                return;
            }
        }
    }
}

/// An app that runs on this host.
///
/// Each call has a new instance of the component, and its events are one batch. A call whose reads
/// have changed before the append is discarded and repeated.
pub struct App<L: 'static, D, O> {
    name: AppName,
    host: HostName,
    hosts: BTreeSet<HostName>,
    component: InstancePre<Call<L>>,
    service: Option<ServicePre<Call<L>>>,
    handlers: BTreeMap<String, (Shape, ComponentExportIndex)>,
    accounts: Arc<BTreeMap<String, Account>>,
    log: Arc<L>,
    durable: Arc<D>,
    outside: Arc<O>,
}

/// How far an app has come: the position up to which it has handled the log, and a later one at
/// which this was so.
struct Progress {
    handled: Position,
    at: Position,
}

impl<L: Log + 'static, D: Log + 'static, O: Outside> App<L, D, O> {
    /// Handles the events of the log, and performs the requests of the app. It does not return.
    ///
    /// `configuration` is the position of the configuration that contains the app. An app without a
    /// position begins there. If a call fails, the app publishes `failed` and handles no further
    /// event. It begins with the same event when it runs under a later configuration.
    ///
    /// Dropping the future stops the app at any point, and running it again continues.
    pub async fn run(&self, configuration: Position) {
        let Self { name, host, hosts, accounts, durable, outside, .. } = self;
        let requests = perform(durable, outside, name, host, hosts, accounts);
        tokio::join!(self.handle(configuration), requests);
    }

    /// Answers a web request.
    ///
    /// The events of the call and every event before them are durable when this returns. The
    /// response has the status 404 if the app has no web handler, and 500 if the call fails.
    ///
    /// Dropping the future ends the call. Its events may still be appended.
    pub async fn respond(&self, request: http::Request<Bytes>) -> http::Response<Bytes> {
        let Some(service) = &self.service else { return status(StatusCode::NOT_FOUND) };
        let failed = Key::of::<Failed>(&self.name);
        loop {
            let page = self.log.read(slice::from_ref(&failed), None).await;
            let inputs = Inputs { time: self.outside.now(), seed: self.outside.seed() };
            let (log, batch) = (self.log.clone(), self.batch(page.position));
            let Ended { result, mut batch } =
                Call::respond(service, request.clone(), log, batch, inputs).await;
            let response = result.unwrap_or_else(|reason| {
                batch.events.clear();
                // One failure is published until the next configuration, whatever visitors send.
                if page.events.is_empty() {
                    batch.publish(&self.name, Some(&Failed { reason, event: None }));
                }
                status(StatusCode::INTERNAL_SERVER_ERROR)
            });
            if self.durable.append(batch).await.is_ok() {
                return response;
            }
        }
    }

    /// Handles the events after the position of the app, one after another.
    async fn handle(&self, configuration: Position) {
        let own = Key::of::<Handled>(&self.name);
        let types = self.handlers.keys().map(|ty| {
            // An app receives the answers to its own requests.
            if ty == Answer::TYPE { Key::of::<Answer>(&self.name) } else { ty.as_str().into() }
        });
        let prefixes = types.chain([own.clone()]).collect::<Vec<_>>();
        let Some(mut progress) = self.progress(configuration, true).await else { return };
        let mut events = VecDeque::new();
        let mut read = progress.handled;
        loop {
            events.retain(|event: &Event| event.position > progress.handled);
            let Some(event) = events.front() else {
                let page = self.log.read(&prefixes, Some(read)).await;
                read = page.position;
                progress.at = progress.at.max(read);
                for event in page.events {
                    if event.key != own {
                        events.push_back(event);
                    } else if let Ok(Some(Handled { position })) = event.decode() {
                        progress.handled = progress.handled.max(position.into());
                    }
                }
                continue;
            };
            let handler = &self.handlers[event.key.type_name()];
            let (log, mut batch) = (self.log.clone(), self.batch(progress.at));
            batch.reads.insert(own.clone());
            let Ended { result, mut batch } =
                Call::handle(&self.component, handler, event, log, batch).await;
            let failed = result.is_err();
            if let Err(reason) = result {
                batch.events.clear();
                let event = Some(event.position.into());
                batch.publish(&self.name, Some(&Failed { reason, event }));
            } else {
                batch.publish(&self.name, Some(&Handled { position: event.position.into() }));
            }
            match self.log.append(batch).await {
                Ok(_) if failed => return,
                Ok(at) => progress = Progress { handled: event.position, at },
                // Another host has handled the event, or a value that the call read has changed.
                Err(_) => match self.progress(configuration, false).await {
                    Some(now) => progress = now,
                    None => return,
                },
            }
        }
    }

    /// Returns the progress of the app, or `None` if it has failed under this configuration.
    ///
    /// At the start of the app, it creates the position and removes the failure of an earlier
    /// configuration. Later, an app without a position has been removed.
    async fn progress(&self, configuration: Position, start: bool) -> Option<Progress> {
        let keys = [Key::of::<Handled>(&self.name), Key::of::<Failed>(&self.name)];
        loop {
            let page = self.log.read(&keys, None).await;
            let mut batch = self.batch(page.position);
            let (mut handled, mut stopped) = (None, None);
            for event in page.events {
                if let Ok(Some(Handled { position })) = event.decode() {
                    handled = Some(Position::from(position));
                } else if start && event.position < configuration {
                    batch.publish::<Failed>(&self.name, None);
                } else if let Ok(Some(Failed { event, .. })) = event.decode() {
                    stopped = event.map(Position::from);
                }
            }
            if stopped > handled {
                return None;
            }
            if start && handled.is_none() {
                batch.publish(&self.name, Some(&Handled { position: configuration.into() }));
            }
            if batch.events.is_empty() {
                return Some(Progress { handled: handled?, at: page.position });
            }
            // On a conflict, another host of the app has started it.
            let _: Result<Position, AppendError> = self.log.append(batch).await;
        }
    }

    fn batch(&self, position: Position) -> Batch {
        Batch { app: Some(self.name.clone()), ..Batch::after(position) }
    }
}

fn status(status: StatusCode) -> http::Response<Bytes> {
    let mut response = http::Response::default();
    *response.status_mut() = status;
    response
}

impl<L, D, O> fmt::Debug for Runtime<L, D, O> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Runtime").field("host", &self.host).finish_non_exhaustive()
    }
}

impl<L: 'static, D, O> fmt::Debug for App<L, D, O> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("App").field("name", &self.name).finish_non_exhaustive()
    }
}
