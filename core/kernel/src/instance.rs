//! [`changes`] computes the changes a kernel applies to its components to run the components the
//! declaration assigns to it. [`Placed`] is a component assigned to this kernel: one [`Slot`]
//! whose instance handles its requests and, while a newer declaration of the component loads, the
//! slot of that declaration. Each slot has a task, which runs one instance at a time.
//!
//! The task reads the component's WebAssembly from the file named by its source, compiles and
//! links it, and runs an instance in a single `run_concurrent` loop that runs each job it
//! receives concurrently with the others. A job is a call of an export, a request to its
//! `wasi:http/handler` or its `wasi:http/client`, or a call of an export by native code with its
//! own bindings. A trap ends the instance, as does a panic of the kernel's code while it runs.
//! The jobs in flight are dropped, so their requests fail with [`Error::Retry`], and a new
//! instance starts after the next wait from [`WAITS`]. A failed load is also retried after the
//! next wait, but a file that is not on the host yet is no failure: it is looked for every [`LOOKS`].
//!
//! The slot of a newer declaration loads alongside the serving slot, which handles every request
//! until the newer slot's instance is running, but one for an interface that only the newer
//! slot's world exports, which is refused for now. Then the newer slot serves, and the older
//! slot's task ends.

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
use schema::kernel::{self, Ended};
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
use crate::assignment::Assignment;
use crate::inner::Inner;
use crate::refused::Refused;
use crate::state::State;
use crate::web::{self, HttpRequest, HttpResponse};
use crate::{engine, link, state};

/// The longest wait between two instances. If an instance ran longer than this, [`WAITS`]
/// starts over.
pub(crate) const LONGEST: Duration = Duration::from_secs(60);

/// The waits after consecutive failures: starting at one second, doubling up to [`LONGEST`],
/// with no limit on the number of retries.
pub(crate) const WAITS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(LONGEST)
    .without_max_times();

/// The time between two looks for a component's file while it is on its way to the host.
const LOOKS: Duration = Duration::from_secs(1);

/// A change a kernel applies to a component to run the components the declaration assigns to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Change {
    /// Starts the component, because the kernel runs no component of that name.
    Start(Name),
    /// Starts the component as declared alongside its serving instance, replacing any instance
    /// that is loading.
    Replace(Name),
    /// Drops the component's loading instance, because the declaration again matches the
    /// serving instance.
    Cancel(Name),
    /// Stops the component, because the declaration no longer assigns it to this kernel.
    Stop(Name),
}

/// Returns the changes that make a kernel running `running` run `declared`, the WebAssembly
/// components the declaration assigns to it, each by what its instances are created from. Each
/// running component is compared by what its serving instance and the instance loading
/// alongside it were created from, so a change to anything else replaces no instance.
///
/// Stops come first, then the other changes in name order.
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

/// Returns `error` and its sources on one line, as a component's state reports it.
fn report(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> String {
    schema::Report::new(&*error.into()).to_string()
}

/// The number of jobs that wait for an instance's loop to take them: those sent while the
/// instance loads, or while the guest's code runs without yielding. A locket's components and
/// peers have far fewer requests in flight at once, so a full queue belongs to an instance that
/// has stalled, and a job that finds it full is refused for now ([`Refused::Busy`]) rather than
/// kept, with its values, in the kernel's memory. The loop runs each job it takes concurrently
/// with the others, until the job is answered or its caller stops waiting.
const QUEUED: usize = 1024;

/// A call in an instance's loop.
type Call<'a> = BoxFuture<'a, ()>;

/// A job sent to an instance. It runs in the instance's loop and replies to its sender.
type Job = Box<dyn for<'a> FnOnce(&'a Accessor<State>, &'a Exports) -> Call<'a> + Send>;

/// The sending side of a component's jobs, of which at most [`QUEUED`] wait to be taken.
#[derive(Clone)]
pub(crate) struct Jobs {
    name: Name,
    jobs: mpsc::Sender<Job>,
    shown: Shown,
}

impl Jobs {
    /// Returns the refusal of a job that no instance of the component answers, with the
    /// component's state.
    fn unready(&self) -> Refused {
        Refused::Unready {
            component: self.name.clone(),
            state: self.shown.state.lock().clone(),
        }
    }

    /// Runs `job` in the instance's loop, concurrently with other jobs, and returns its result:
    /// a trap, or the job's own result. A job sent while the component is loading waits for the
    /// instance.
    ///
    /// # Errors
    ///
    /// Returns [`Refused::Unready`] if the component's task has ended, or its instance ended
    /// before `job` finished, [`Refused::Busy`] if [`QUEUED`] jobs wait to be taken already, and
    /// [`Error::Retry`], with the trap, if the instance trapped during `job`.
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

    /// Calls `function` of the export that serves an import of `interface` with `request`.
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

    /// Sends `request` to the exported `wasi:http/handler` and returns the response.
    pub(crate) async fn http(&self, request: HttpRequest) -> HttpResponse {
        let answered = self.call(move |accessor, exports| {
            Box::pin(async move { Ok(answer(accessor, exports.http.clone(), request).await) })
        });
        answered
            .await
            .unwrap_or_else(|_| web::status(http::StatusCode::SERVICE_UNAVAILABLE))
    }

    /// Sends `request` through the exported `wasi:http/client` and returns the response.
    ///
    /// # Errors
    ///
    /// Returns the error the export answers, [`HttpError::DestinationNotFound`] if the instance
    /// exports no `wasi:http/client`, and [`HttpError::DestinationUnavailable`] if it is not
    /// running.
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

/// A component assigned to this kernel, with what its instances are created from, and its task,
/// which is aborted once the slot is dropped.
pub(crate) struct Slot {
    instance: declaration::Instance,
    jobs: Jobs,
    shown: Shown,
    _task: AbortOnDropHandle<()>,
}

impl Slot {
    /// Starts the task of the component `name` of `assignment`, whose instances are created
    /// from `instance`.
    pub(crate) fn start(
        inner: &Arc<Inner>,
        assignment: Arc<Assignment>,
        name: &Name,
        instance: declaration::Instance,
    ) -> Slot {
        let (jobs, received) = mpsc::channel(QUEUED);
        let shown = Shown {
            state: Arc::new(Mutex::new(kernel::State::Loading)),
            changed: inner.changed.clone(),
        };
        let task = Task {
            inner: Arc::downgrade(inner),
            assignment,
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

    /// Returns the sending side of the slot's jobs.
    pub(crate) fn jobs(&self) -> Jobs {
        self.jobs.clone()
    }

    /// Returns the slot's state.
    fn state(&self) -> kernel::State {
        self.shown.state.lock().clone()
    }

    /// Returns why the slot's instance ended, if it is restarting.
    fn ended(&self) -> Option<Ended> {
        match self.state() {
            kernel::State::Restarting(ended) => Some(ended),
            _ => None,
        }
    }
}

/// A component assigned to this kernel: the slot whose instance handles its requests, and, while
/// it loads, the slot of a newer declaration of the component.
pub(crate) struct Placed {
    serving: Slot,
    next: Option<Slot>,
}

impl Placed {
    /// Returns the assigned component with `slot` as its serving slot.
    pub(crate) fn new(slot: Slot) -> Placed {
        Placed {
            serving: slot,
            next: None,
        }
    }

    /// Returns what the serving slot's instances are created from, and what the next slot's are
    /// if one is loading.
    pub(crate) fn instances(&self) -> (&declaration::Instance, Option<&declaration::Instance>) {
        let next = self.next.as_ref().map(|next| &next.instance);
        (&self.serving.instance, next)
    }

    /// Sets `slot` as the next slot, replacing any existing next slot.
    pub(crate) fn replace(&mut self, slot: Slot) {
        self.next = Some(slot);
    }

    /// Drops the next slot, if there is one.
    pub(crate) fn cancel(&mut self) {
        self.next = None;
    }

    /// Makes the next slot the serving slot if it is the slot whose state is `shown`. The
    /// previous serving slot's task then ends.
    pub(crate) fn loaded(&mut self, shown: &Shown) {
        let loaded = |next: &mut Slot| Arc::ptr_eq(&next.shown.state, &shown.state);
        if let Some(next) = self.next.take_if(loaded) {
            self.serving = next;
        }
    }

    /// Returns the sending side of the jobs of the slot that answers a request for `interface`:
    /// the serving slot, which answers every request until the next slot's instance runs.
    ///
    /// # Errors
    ///
    /// Returns [`Refused::Unready`] for an interface that the next slot's world exports and the
    /// serving slot's does not: the request is answered once the next slot's instance runs.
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

    /// Returns whether the component runs as declared. Returns [`kernel::State::Replacing`] while
    /// the serving slot runs and the next slot does not, and the next slot's state if neither
    /// runs.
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

/// The state a component reports, and the notifier signaled at each change.
#[derive(Clone)]
pub(crate) struct Shown {
    state: Arc<Mutex<kernel::State>>,
    changed: Arc<Notify>,
}

impl Shown {
    /// Sets the reported state to `state`.
    pub(crate) fn set(&self, state: kernel::State) {
        *self.state.lock() = state;
        self.changed.notify_one();
    }
}

/// An instance's exports: each function that a request can call, keyed by its interface and its name,
/// and WASI's, which the kernel calls: `wasi:cli/run`, `wasi:http/handler` and `wasi:http/client`.
pub(crate) struct Exports {
    funcs: HashMap<(Interface, String), Func>,
    run: Option<Func>,
    http: Option<Arc<Proxy>>,
    client: Option<Arc<web::Exported>>,
}

/// A linked component, from which each instance is started.
struct Loaded {
    pre: InstancePre<State>,
    component: Arc<wasmtime::component::Component>,
}

/// The task of a component.
struct Task {
    inner: Weak<Inner>,
    /// The assignment the component is linked by.
    assignment: Arc<Assignment>,
    name: Name,
    instance: declaration::Instance,
    shown: Shown,
    jobs: mpsc::Receiver<Job>,
}

impl Task {
    /// Loads the component and runs one instance at a time, each until it traps or the kernel's
    /// code panics while it runs. Jobs sent while it loads wait for the instance. Jobs sent while
    /// it waits to restart fail with the reason for the failure.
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
                    Err(panic) => Ended::Trap(panicked(&*panic)),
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

    /// Reports the component's state as `state`: waiting for its file, or restarting. A restart
    /// is also a line of the component's output: `what`, followed by why the instance ended.
    fn ended(&self, what: &str, state: kernel::State) {
        if let kernel::State::Restarting(ended) = &state
            && let Some(inner) = self.inner.upgrade()
        {
            (inner.output)(&self.name, &format!("{what}: {ended}"));
        }
        self.shown.set(state);
    }

    /// Runs `future`, dropping each job that arrives in the meantime, which makes the job fail
    /// with [`Error::Retry`].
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

    /// Reads, compiles and links the component. Returns the component's state if it does not
    /// load: [`Missing`](kernel::State::Missing) if its file is not on the host yet, and
    /// otherwise [`Restarting`](kernel::State::Restarting) with the reason.
    fn load(&self) -> impl Future<Output = std::result::Result<Loaded, kernel::State>> + use<> {
        let inner = self.inner.clone();
        let (name, assignment) = (self.name.clone(), self.assignment.clone());
        let file = match inner.upgrade() {
            Some(inner) => file(&inner, &name, &self.instance.source),
            None => Err(Ended::Stopped),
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
                        _ => failed(Ended::Read {
                            file,
                            report: report(error),
                        }),
                    });
                }
            };
            let component = engine::compile(Hash::of(&wasm), wasm)
                .await
                .map_err(|error| failed(Ended::Compile(report(error))))?;
            let inner = inner.upgrade().ok_or_else(|| failed(Ended::Stopped))?;
            let linker = state::linker(&inner, &assignment, &name, &component)
                .map_err(|error| failed(Ended::Link(report(error))))?;
            let pre = linker
                .instantiate_pre(&component)
                .map_err(|error| failed(Ended::Link(report(error))))?;
            Ok(Loaded { pre, component })
        }
    }

    /// Runs an instance until it traps, or until the slot is dropped.
    async fn run(&mut self, loaded: &Loaded) -> std::result::Result<(), Ended> {
        let inner = self.inner.upgrade().ok_or(Ended::Stopped)?;
        let state = State::new(&inner, &self.name, &self.instance)
            .map_err(|error| Ended::State(report(error)))?;
        let mut store = engine::store(state, inner.ordered);
        drop(inner);
        store.limiter(|state| &mut state.memory);
        let instance = loaded
            .pre
            .instantiate_async(&mut store)
            .await
            .map_err(|error| Ended::Instantiate(report(error)))?;
        let exports = exports(&loaded.component, instance, &mut store)
            .map_err(|error| Ended::Exports(report(error)))?;
        let inner = self.inner.upgrade().ok_or(Ended::Stopped)?;
        inner.loaded(&self.name, &self.shown);
        drop(inner);
        let jobs = &mut self.jobs;
        let served = store
            .run_concurrent(async |accessor| serve(accessor, &exports, jobs).await)
            .await;
        served
            .and_then(|served| served)
            .map_err(|error| Ended::Trap(report(error)))
    }
}

/// Returns why an instance ended whose task panicked with `panic`: `panicked`, and the panic's
/// message where it has one.
fn panicked(panic: &(dyn Any + Send)) -> String {
    let message = (panic.downcast_ref::<&str>().copied())
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str));
    match message {
        Some(message) => format!("panicked: {message}"),
        None => "panicked".to_owned(),
    }
}

/// Returns the WebAssembly file of the component `name` of `inner`, whose source is `source`:
/// `<release>/<name>/component.wasm` for the release, or `<path>/component.wasm` for a store
/// path under the kernel's root.
fn file(inner: &Inner, name: &Name, source: &Source) -> std::result::Result<PathBuf, Ended> {
    match source {
        Source::Native => Err(Ended::Native),
        Source::Release => {
            let release = inner.release.as_ref().ok_or(Ended::Unreleased)?;
            Ok(release.join(name.as_str()).join(WASM))
        }
        Source::Store(built) => {
            let path = built.path.as_str().trim_start_matches('/');
            Ok(inner.directories.root.join(path).join(WASM))
        }
    }
}

/// Returns the exports of `instance`, an instance of `component` in `store`. An export that is
/// not an interface of a package is not one a request can name, and is left out, as is an interface of
/// types only.
///
/// # Errors
///
/// Returns an error if an interface other than WASI's three has a function that no request can call
/// ([`link::functions`]).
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
        } else if !link::types_only(&export.ty, engine) {
            for function in link::functions(&interface, export.ty, engine)? {
                let func = func(&function)?;
                exports.funcs.insert((interface.clone(), function), func);
            }
        }
    }
    Ok(exports)
}

/// Calls `wasi:cli/run` once if the instance exports it, and runs each job received from `jobs`
/// concurrently. Returns once `jobs` ends.
///
/// # Errors
///
/// Returns an error, which ends the instance, if `wasi:cli/run` returns an error. If it returns
/// `ok`, it has finished, and the instance continues serving.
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

/// Handles `request` with the instance's `wasi:http/handler` and returns the response, or
/// `404 Not Found` if the instance does not export one.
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

/// Sends `request` through `client`, the instance's exported `wasi:http/client`, and returns the
/// response.
///
/// # Errors
///
/// Returns the error the export answers, and [`HttpError::DestinationNotFound`] if the instance
/// exports no `wasi:http/client`.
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
    use schema::Hostname;
    use schema::declaration::{Component, Instance, Item, Secret};
    use schema::test::{CLOUD, GUEST, LAPTOP, SITE, declaration};
    use wasmtime::component::{Component as Compiled, Linker};

    use super::*;

    /// Returns `site` as declared in the canonical declaration.
    fn site() -> Component {
        let mut components = declaration().components;
        components
            .remove(&SITE)
            .expect("the canonical locket declares `site`")
    }

    /// Returns what `site`'s instances are created from, and the same with one more setting.
    fn instances() -> (Instance, Instance) {
        let site = site().instance;
        let mut configured = site.clone();
        configured
            .settings
            .insert("greeting".to_owned(), "hello".to_owned());
        (site, configured)
    }

    #[test]
    fn a_component_newly_placed_starts() {
        let (site, _) = instances();
        assert_eq!(
            changes(&BTreeMap::from([(&SITE, &site)]), &BTreeMap::new()),
            vec![Change::Start(SITE)]
        );
    }

    #[test]
    fn a_component_running_as_declared_is_left() {
        let (site, _) = instances();
        assert_eq!(
            changes(
                &BTreeMap::from([(&SITE, &site)]),
                &BTreeMap::from([(&SITE, (&site, None))])
            ),
            Vec::<Change>::new()
        );
    }

    #[test]
    fn a_component_whose_hosts_hostnames_or_items_change_keeps_its_instance() {
        let running = site();
        let sealed = Secret::Sealed(b"sealed".to_vec());
        let item = Item(BTreeMap::from([(CLOUD, sealed)]));
        let declared = Component {
            hosts: vec![CLOUD, GUEST, LAPTOP],
            hostnames: vec![Hostname::from_static("www.example.org")],
            sealed: BTreeMap::from([("key".to_owned(), item)]),
            ..running.clone()
        };
        assert_eq!(
            changes(
                &BTreeMap::from([(&SITE, &declared.instance)]),
                &BTreeMap::from([(&SITE, (&running.instance, None))])
            ),
            Vec::<Change>::new()
        );
    }

    #[test]
    fn a_component_whose_settings_change_is_replaced_beside_its_serving_instance() {
        let (site, configured) = instances();
        assert_eq!(
            changes(
                &BTreeMap::from([(&SITE, &configured)]),
                &BTreeMap::from([(&SITE, (&site, None))])
            ),
            vec![Change::Replace(SITE)]
        );
    }

    #[test]
    fn an_instance_already_loading_is_not_started_again() {
        let (site, configured) = instances();
        assert_eq!(
            changes(
                &BTreeMap::from([(&SITE, &configured)]),
                &BTreeMap::from([(&SITE, (&site, Some(&configured)))])
            ),
            Vec::<Change>::new()
        );
    }

    #[test]
    fn an_instance_declared_again_cancels_the_one_loading() {
        let (site, configured) = instances();
        assert_eq!(
            changes(
                &BTreeMap::from([(&SITE, &site)]),
                &BTreeMap::from([(&SITE, (&site, Some(&configured)))])
            ),
            vec![Change::Cancel(SITE)]
        );
    }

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

    #[test]
    fn a_component_no_longer_placed_stops() {
        let (site, _) = instances();
        assert_eq!(
            changes(&BTreeMap::new(), &BTreeMap::from([(&SITE, (&site, None))])),
            vec![Change::Stop(SITE)]
        );
    }

    #[tokio::test]
    async fn a_component_with_an_export_that_can_never_answer_does_not_load() {
        let text = r#"
            (component
              (core module $code (func (export "f")))
              (core instance $code (instantiate $code))
              (func $f (canon lift (core func $code "f")))
              (instance $api (export "f" (func $f)))
              (export "test:a/b" (instance $api)))
        "#;
        let engine = engine::engine();
        let component = Compiled::new(engine, text).expect("the component compiles");
        let mut store = engine::store((), true);
        let linker = Linker::new(engine);
        let instance = linker.instantiate_async(&mut store, &component).await;
        let instance = instance.expect("the component is instantiated");
        let refused = exports(&component, instance, &mut store).err();
        let refused = refused.expect("the export is refused").to_string();
        assert!(refused.contains("`test:a/b/f`"), "{refused}");
    }
}
