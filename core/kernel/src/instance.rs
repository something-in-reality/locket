//! The instances of the components that a kernel runs.
//!
//! A [`Placed`] component has one [`Slot`] whose instance answers its requests and, while a newer
//! declaration of it loads, the slot of that one, which takes over once its own instance runs. Each
//! slot has a task, which runs one instance at a time. A trap, or a panic of the kernel's code
//! while it runs, ends the instance, whose requests in flight fail with [`Error::Retry`], and
//! another starts after the next of [`WAITS`].

use std::any::Any;
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::io;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::{Arc, Weak};
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBuilder};
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::future::FusedFuture as _;
use futures::stream::FuturesUnordered;
use futures::{FutureExt as _, StreamExt as _};
use parking_lot::Mutex;
use schema::database::Hash;
use schema::declaration::{self, Source, WASM};
use schema::interface::cli::RUN;
use schema::interface::http::{CLIENT, HANDLER};
use schema::kernel;
use schema::{Error, Interface, Name, Result};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio_util::task::AbortOnDropHandle;
use wasmtime::component::{Accessor, Func, Instance, InstancePre, Val};
use wasmtime::{AsContextMut, format_err};
use wasmtime_wasi_http::Error as HttpError;
use wasmtime_wasi_http::WasiHttpView;
use wasmtime_wasi_http::handler::{Prepared, Proxy};
use wasmtime_wasi_http::p3::Request as HttpRequestResource;
use wasmtime_wasi_http::p3::bindings::Service;

use crate::Message;
use crate::inner::Inner;
use crate::refused::Refused;
use crate::state::State;
use crate::web::{self, HttpRequest, HttpResponse};
use crate::{engine, link, state};

/// The longest wait between two instances. After one that ran longer than this, [`WAITS`] starts
/// over.
pub(crate) const LONGEST: Duration = Duration::from_secs(60);

pub(crate) const WAITS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(LONGEST)
    .without_max_times();

const STOPPED: &str = "kernel stopped";

pub(crate) const NATIVE: &str = "native component not loaded";

/// The time between two looks for a component's file while it is on its way to the host.
const LOOKS: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Change {
    Start(Name),
    /// Beside its serving instance, in place of any that is loading.
    Replace(Name),
    /// Drops the loading instance, as the serving one is again as declared.
    Cancel(Name),
    Stop(Name),
}

/// Returns the changes that make a kernel that runs `running`, each a serving instance and the one
/// loading beside it, run `declared`. The stops come first.
pub(crate) fn changes(
    declared: &BTreeMap<&Name, &declaration::Instance>,
    running: &BTreeMap<&Name, (&declaration::Instance, Option<&declaration::Instance>)>,
) -> Vec<Change> {
    let stops = running
        .keys()
        .filter(|name| !declared.contains_key(*name))
        .map(|name| Change::Stop((*name).clone()));
    let rest = declared.iter().filter_map(|(name, instance)| {
        let name = (*name).clone();
        match running.get(&name) {
            None => Some(Change::Start(name)),
            Some((serving, loading)) if serving == instance => {
                loading.map(|_| Change::Cancel(name))
            }
            Some((_, Some(loading))) if loading == instance => None,
            Some(_) => Some(Change::Replace(name)),
        }
    });
    stops.chain(rest).collect()
}

fn report(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> String {
    schema::Report::new(&*error.into()).to_string()
}

/// The number of jobs that wait for an instance to take them. A full queue is that of an instance
/// that has stalled, and a job that finds it full is refused for now rather than kept in the
/// kernel's memory.
const QUEUED: usize = 1024;

type Call<'a> = BoxFuture<'a, ()>;

/// A job sent to an instance. It runs in the instance's loop, beside the others, and replies to its
/// sender.
type Job = Box<dyn for<'a> FnOnce(&'a Accessor<State>, &'a Exports) -> Call<'a> + Send>;

#[derive(Clone)]
pub(crate) struct Jobs {
    name: Name,
    jobs: mpsc::Sender<Job>,
    shown: Shown,
}

impl Jobs {
    fn unready(&self) -> Refused {
        Refused::Unready {
            component: self.name.clone(),
            state: self.shown.state.lock().clone(),
        }
    }

    /// Runs `job` in the instance's loop and returns its result. One sent while the component loads
    /// waits for the instance.
    async fn call<R, F>(&self, job: F) -> Result<R>
    where
        R: Send + 'static,
        F: for<'a> FnOnce(&'a Accessor<State>, &'a Exports) -> BoxFuture<'a, wasmtime::Result<R>>
            + Send
            + 'static,
    {
        let (reply, answer) = oneshot::channel();
        let job: Job = Box::new(move |accessor, exports| {
            Box::pin(async move { drop(reply.send(job(accessor, exports).await)) })
        });
        match self.jobs.try_send(job) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                return Err(Refused::Busy(self.name.clone()).into());
            }
            Err(mpsc::error::TrySendError::Closed(_)) => return Err(self.unready().into()),
        }
        let answered = answer.await.map_err(|_| self.unready())?;
        answered.map_err(|trap| Error::Retry(format!("{trap:#}")))
    }

    pub(crate) async fn export(
        &self,
        interface: Interface,
        function: String,
        request: Message<Vec<u8>>,
    ) -> Result<Message<Vec<u8>>> {
        let name = self.name.clone();
        self.call(move |accessor, exports| {
            Box::pin(async move {
                let exported = exports.funcs.iter().find(|((exported, called), _)| {
                    *called == function && exported.serves(&interface)
                });
                let Some((_, &func)) = exported else {
                    let refused = Refused::Unhandled {
                        component: name,
                        interface,
                        function,
                    };
                    return Ok(Err(refused.into()));
                };
                link::serve(accessor, func, request).await
            })
        })
        .await?
    }

    pub(crate) async fn http(&self, request: HttpRequest) -> HttpResponse {
        let answered = self.call(move |accessor, exports| {
            Box::pin(async move { Ok(answer(accessor, exports.http.clone(), request).await) })
        });
        answered
            .await
            .unwrap_or_else(|_| web::status(http::StatusCode::SERVICE_UNAVAILABLE))
    }

    pub(crate) async fn client(
        &self,
        request: HttpRequest,
    ) -> std::result::Result<HttpResponse, HttpError> {
        let sent = self.call(move |accessor, exports| {
            Box::pin(async move { Ok(send(accessor, exports.client.clone(), request).await) })
        });
        sent.await
            .map_err(|error| HttpError::from(web::unreachable(&error)))?
    }
}

/// A component as declared once, and its task, which is aborted once the slot is dropped.
pub(crate) struct Slot {
    instance: declaration::Instance,
    jobs: Jobs,
    shown: Shown,
    _task: AbortOnDropHandle<()>,
}

impl Slot {
    pub(crate) fn start(inner: &Arc<Inner>, name: &Name, instance: declaration::Instance) -> Slot {
        let (jobs, received) = mpsc::channel(QUEUED);
        let shown = Shown {
            state: Arc::new(Mutex::new(kernel::State::Loading)),
            changed: inner.changed.clone(),
        };
        let task = Task {
            inner: Arc::downgrade(inner),
            name: name.clone(),
            instance: instance.clone(),
            shown: shown.clone(),
            jobs: received,
        };
        Slot {
            instance,
            jobs: Jobs {
                name: name.clone(),
                jobs,
                shown: shown.clone(),
            },
            shown,
            _task: AbortOnDropHandle::new(tokio::spawn(task.supervise())),
        }
    }

    pub(crate) fn jobs(&self) -> Jobs {
        self.jobs.clone()
    }

    fn state(&self) -> kernel::State {
        self.shown.state.lock().clone()
    }

    fn ended(&self) -> Option<String> {
        match self.state() {
            kernel::State::Restarting(ended) => Some(ended),
            _ => None,
        }
    }
}

pub(crate) struct Placed {
    serving: Slot,
    next: Option<Slot>,
}

impl Placed {
    pub(crate) fn new(slot: Slot) -> Placed {
        Placed {
            serving: slot,
            next: None,
        }
    }

    pub(crate) fn instances(&self) -> (&declaration::Instance, Option<&declaration::Instance>) {
        let next = self.next.as_ref().map(|next| &next.instance);
        (&self.serving.instance, next)
    }

    pub(crate) fn replace(&mut self, slot: Slot) {
        self.next = Some(slot);
    }

    pub(crate) fn cancel(&mut self) {
        self.next = None;
    }

    /// Makes the next slot the serving one if it is the slot whose state is `shown`. The task of
    /// the one before then ends.
    pub(crate) fn loaded(&mut self, shown: &Shown) {
        let loaded = |next: &mut Slot| Arc::ptr_eq(&next.shown.state, &shown.state);
        if let Some(next) = self.next.take_if(loaded) {
            self.serving = next;
        }
    }

    /// Returns the jobs of the serving slot, which answers every request until the next slot's
    /// instance runs. One for an interface that only the next slot exports is refused for now.
    pub(crate) fn jobs(&self, interface: &Interface) -> std::result::Result<Jobs, Refused> {
        let exports = |slot: &Slot| slot.instance.world.exports(interface);
        match &self.next {
            Some(next) if exports(next) && !exports(&self.serving) => Err(Refused::Unready {
                component: self.serving.jobs.name.clone(),
                state: self.state(),
            }),
            Some(_) | None => Ok(self.serving.jobs()),
        }
    }

    pub(crate) fn state(&self) -> kernel::State {
        let serving = self.serving.state();
        match &self.next {
            None => serving,
            Some(next) if serving == kernel::State::Running => {
                kernel::State::Replacing(next.ended())
            }
            Some(next) => next.state(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Shown {
    state: Arc<Mutex<kernel::State>>,
    changed: Arc<Notify>,
}

impl Shown {
    pub(crate) fn set(&self, state: kernel::State) {
        *self.state.lock() = state;
        self.changed.notify_one();
    }
}

/// Each function that a request can call, by its interface and name, and WASI's three, which the
/// kernel calls.
pub(crate) struct Exports {
    funcs: HashMap<(Interface, String), Func>,
    run: Option<Func>,
    http: Option<Arc<Proxy>>,
    client: Option<Arc<web::Exported>>,
}

struct Loaded {
    pre: InstancePre<State>,
    component: Arc<wasmtime::component::Component>,
}

struct Task {
    inner: Weak<Inner>,
    name: Name,
    instance: declaration::Instance,
    shown: Shown,
    jobs: mpsc::Receiver<Job>,
}

impl Task {
    /// Loads the component and runs one instance at a time. Jobs sent while it loads wait for the
    /// instance, and those sent while it waits to start again fail with why it ended.
    async fn supervise(mut self) {
        let mut waits = WAITS.build();
        loop {
            let loaded = match self.load().await {
                Ok(loaded) => loaded,
                Err(state) => {
                    let wait = match state {
                        kernel::State::Missing { .. } => LOOKS,
                        _ => waits.next().expect("the waits are without end"),
                    };
                    self.ended("loading failed", state);
                    self.refusing(tokio::time::sleep(wait)).await;
                    continue;
                }
            };
            loop {
                let started = tokio::time::Instant::now();
                let ran = AssertUnwindSafe(self.run(&loaded)).catch_unwind().await;
                let ended = match ran {
                    Ok(Ok(())) => return,
                    Ok(Err(ended)) => ended,
                    Err(panic) => format!("trapped: {}", panicked(&*panic)),
                };
                self.ended("instance ended", kernel::State::Restarting(ended));
                if started.elapsed() > LONGEST {
                    waits = WAITS.build();
                }
                let wait = waits.next().expect("the waits are without end");
                self.refusing(tokio::time::sleep(wait)).await;
            }
        }
    }

    fn ended(&self, what: &str, state: kernel::State) {
        if let kernel::State::Restarting(ended) = &state
            && let Some(inner) = self.inner.upgrade()
        {
            (inner.output)(&self.name, &format!("{what}: {ended}"));
        }
        self.shown.set(state);
    }

    /// Runs `future`, and drops each job that arrives meanwhile, which makes it fail with
    /// [`Error::Retry`].
    async fn refusing<T>(&mut self, future: impl Future<Output = T>) -> T {
        let mut future = pin!(future);
        loop {
            tokio::select! {
                biased;
                output = &mut future => return output,
                Some(job) = self.jobs.recv() => drop(job),
            }
        }
    }

    /// Returns the component linked, or its state if it does not load.
    fn load(&self) -> impl Future<Output = std::result::Result<Loaded, kernel::State>> + use<> {
        let inner = self.inner.clone();
        let (name, instance) = (self.name.clone(), self.instance.clone());
        let file = match inner.upgrade() {
            Some(inner) => file(&inner, &name, &instance.source),
            None => Err(STOPPED.to_owned()),
        };
        let failed = kernel::State::Restarting;
        async move {
            let file = file.map_err(failed)?;
            let wasm = match crate::blocking(|| std::fs::read(&file)) {
                Ok(wasm) => Bytes::from(wasm),
                Err(error) => {
                    let file = file.display().to_string();
                    return Err(match error.kind() {
                        io::ErrorKind::NotFound => kernel::State::Missing { file },
                        _ => failed(format!("failed to read `{file}`: {}", report(error))),
                    });
                }
            };
            let component = engine::compile(Hash::of(&wasm), wasm)
                .await
                .map_err(|error| failed(because("compile", error)))?;
            let inner = inner.upgrade().ok_or_else(|| failed(STOPPED.to_owned()))?;
            let linker = state::linker(&inner, &name, &instance, &component)
                .map_err(|error| failed(because("link", error)))?;
            let pre = linker
                .instantiate_pre(&component)
                .map_err(|error| failed(because("link", error)))?;
            Ok(Loaded { pre, component })
        }
    }

    async fn run(&mut self, loaded: &Loaded) -> std::result::Result<(), String> {
        let inner = self.inner.upgrade().ok_or(STOPPED)?;
        let state = State::new(&inner, &self.name, &self.instance)
            .map_err(|error| because("create state", error))?;
        let mut store = engine::store(state, inner.ordered);
        drop(inner);
        store.limiter(|state| &mut state.memory);
        let instance = loaded
            .pre
            .instantiate_async(&mut store)
            .await
            .map_err(|error| because("instantiate", error))?;
        let exports = exports(&loaded.component, instance, &mut store)
            .map_err(|error| because("resolve exports", error))?;
        let inner = self.inner.upgrade().ok_or(STOPPED)?;
        inner.loaded(&self.name, &self.shown);
        drop(inner);
        let jobs = &mut self.jobs;
        let served = store
            .run_concurrent(async |accessor| serve(accessor, &exports, jobs).await)
            .await;
        served
            .and_then(|served| served)
            .map_err(|error| format!("trapped: {}", report(error)))
    }
}

/// Returns why an instance ended or did not load: `what` failed with `error`.
fn because(what: &str, error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> String {
    format!("failed to {what}: {}", report(error))
}

fn panicked(panic: &(dyn Any + Send)) -> String {
    let message = (panic.downcast_ref::<&str>().copied())
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str));
    match message {
        Some(message) => format!("panicked: {message}"),
        None => "panicked".to_owned(),
    }
}

/// Returns `<release>/<name>/component.wasm`, or `component.wasm` in a store path under the
/// kernel's root.
fn file(inner: &Inner, name: &Name, source: &Source) -> std::result::Result<PathBuf, String> {
    match source {
        Source::Native => Err(NATIVE.to_owned()),
        Source::Release => {
            let release = inner.release.as_ref().ok_or("kernel has no release")?;
            Ok(release.join(name.as_str()).join(WASM))
        }
        Source::Store(built) => {
            let path = built.path.as_str().trim_start_matches('/');
            Ok(inner.directories.root.join(path).join(WASM))
        }
    }
}

/// Returns the exports of `instance`. One that is no interface of a package, or an interface of
/// types alone, is left out, as no request can name it.
fn exports(
    component: &wasmtime::component::Component,
    instance: Instance,
    mut store: impl AsContextMut<Data: Send>,
) -> wasmtime::Result<Exports> {
    let engine = component.engine();
    let mut exports = Exports {
        funcs: HashMap::new(),
        run: None,
        http: None,
        client: None,
    };
    for (name, export) in component.component_type().exports(engine) {
        let Ok(interface) = name.parse::<Interface>() else {
            continue;
        };
        let index = component.get_export_index(None, name);
        let mut func = |function: &str| {
            component
                .get_export_index(index.as_ref(), function)
                .and_then(|index| instance.get_func(&mut store, index))
                .ok_or_else(|| format_err!("no function `{interface}/{function}`"))
        };
        if interface.eq_ignore_version(&RUN) {
            exports.run = Some(func("run")?);
        } else if interface.eq_ignore_version(&HANDLER) {
            let handler = Service::new(&mut store, &instance)?;
            exports.http = Some(Arc::new(Proxy::P3(handler)));
        } else if interface.eq_ignore_version(&CLIENT) {
            exports.client = Some(Arc::new(web::Exported::new(&mut store, &instance)?));
        } else {
            for function in link::functions(&interface, export.ty, engine)? {
                let func = func(&function)?;
                exports.funcs.insert((interface.clone(), function), func);
            }
        }
    }
    Ok(exports)
}

/// Calls `wasi:cli/run` once if the instance exports it, and runs each job beside it. The instance
/// goes on serving after that returns `ok`, and ends with its error.
async fn serve(
    accessor: &Accessor<State>,
    exports: &Exports,
    jobs: &mut mpsc::Receiver<Job>,
) -> wasmtime::Result<()> {
    let mut calls: FuturesUnordered<Call<'_>> = FuturesUnordered::new();
    let mut ran = pin!(
        async move {
            let Some(run) = exports.run else {
                return std::future::pending().await;
            };
            let results = accessor.with(|store| run.ty(&store).results().len());
            let mut results = vec![Val::Bool(false); results];
            run.call_concurrent(accessor, &[], &mut results).await?;
            match results.first() {
                Some(Val::Result(Ok(_))) => Ok(()),
                _ => Err(format_err!("`wasi:cli/run` returned an error")),
            }
        }
        .fuse()
    );
    loop {
        tokio::select! {
            biased;
            job = jobs.recv() => match job {
                Some(job) => calls.push(job(accessor, exports)),
                None => return Ok(()),
            },
            Some(()) = calls.next() => {}
            finished = &mut ran, if !ran.is_terminated() => finished?,
        }
    }
}

/// Returns `404 Not Found` if the instance exports no `wasi:http/handler`.
async fn answer(
    accessor: &Accessor<State>,
    proxy: Option<Arc<Proxy>>,
    request: HttpRequest,
) -> HttpResponse {
    let Some(proxy) = proxy else {
        return web::status(http::StatusCode::NOT_FOUND);
    };
    let (sender, receiver) = futures::channel::oneshot::channel();
    let prepared = accessor.with(|mut store| {
        Prepared::new(store.as_context_mut(), &proxy, request, State::http, sender)
    });
    // A request rejected before the guest sees it is answered through `sender`.
    if let Ok(prepared) = prepared {
        drop(prepared.run(accessor, std::future::pending::<()>()).await);
    }
    match receiver.await {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => web::failed(&error),
        Err(_) => web::status(http::StatusCode::SERVICE_UNAVAILABLE),
    }
}

async fn send(
    accessor: &Accessor<State>,
    client: Option<Arc<web::Exported>>,
    request: HttpRequest,
) -> std::result::Result<HttpResponse, HttpError> {
    let internal = |error: wasmtime::Error| HttpError::InternalError(Some(format!("{error:#}")));
    let client = client.ok_or(HttpError::DestinationNotFound)?;
    let pushed = accessor.with(|mut store| {
        let state = store.get();
        let (request, io) = HttpRequestResource::from_http(state.http().hooks, request);
        Ok::<_, wasmtime::Error>((state.table.push(request)?, io))
    });
    let (request, io) = pushed.map_err(internal)?;
    let sent = client.wasi_http_client().call_send(accessor, request).await;
    let response = sent.map_err(internal)?.map_err(HttpError::from)?;
    accessor
        .with(|mut store| {
            let response = store.get().table.delete(response)?;
            response.into_http_with_getter(&mut store, io, <State as WasiHttpView>::http)
        })
        .map_err(internal)
}

#[cfg(test)]
mod tests {
    use schema::test::SITE;

    use super::*;

    #[tokio::test]
    async fn a_job_sent_while_as_many_as_a_queue_keeps_wait_is_refused_for_now() {
        let (sender, _received) = mpsc::channel(QUEUED);
        let jobs = Jobs {
            name: SITE,
            jobs: sender,
            shown: Shown {
                state: Arc::new(Mutex::new(kernel::State::Loading)),
                changed: Arc::new(Notify::new()),
            },
        };
        for _ in 0..QUEUED {
            let queued: Job = Box::new(|_, _| Box::pin(async {}));
            assert!(jobs.jobs.try_send(queued).is_ok(), "the queue has room");
        }
        let refused = jobs.call(|_, _| Box::pin(async { Ok(()) })).await;
        assert_eq!(refused, Err(Error::Retry("`site` is busy".to_owned())));
    }
}
