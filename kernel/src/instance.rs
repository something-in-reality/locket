//! [`Slot`]: a component placed on this kernel, and the task that runs its one instance at a
//! time.
//!
//! The task reads the component's WebAssembly from the host's store, compiles and links it, and
//! runs an instance in one `run_concurrent` loop that runs each job it is handed concurrently with
//! the others: a call of an export, a request of its `wasi:http/handler`, an event told its
//! watcher or a message handed its consumer. A trap ends the instance; the jobs in flight are
//! dropped, so their requests are answered [`Error::Retry`], and a new instance starts after
//! [`Backoff`].

use std::collections::HashMap;
use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::future::FusedFuture as _;
use futures::stream::FuturesUnordered;
use futures::{FutureExt as _, StreamExt as _};
use http::Extensions;
use locket::declaration::{Component, Declaration, Source};
use locket::{Error, Name, Result, kernel};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio_util::task::AbortOnDropHandle;
use wasmtime::component::types::ComponentItem;
use wasmtime::component::{Accessor, Func, Instance, InstancePre, Val};
use wasmtime::{AsContextMut as _, Store, format_err};
use wasmtime_wasi_http::WasiHttpView as _;
use wasmtime_wasi_http::handler::{Prepared, Proxy};
use wasmtime_wasi_http::p3::bindings::Service;

use crate::bindings::{self, incoming_handler, watcher};
use crate::inner::{Inner, lock};
use crate::message::Message;
use crate::state::State;
use crate::web::{self, HttpRequest, HttpResponse};
use crate::{link, names, runtime, state};

/// The longest wait between two instances.
const LONGEST: Duration = Duration::from_secs(60);

/// A wait that doubles with each consecutive failure, from a second up to [`LONGEST`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Backoff {
    next: Duration,
}

impl Backoff {
    /// Returns the backoff of no failure yet.
    pub(crate) fn new() -> Backoff {
        Backoff {
            next: Duration::from_secs(1),
        }
    }

    /// Returns the wait after one more failure.
    pub(crate) fn next(&mut self) -> Duration {
        let wait = self.next;
        self.next = (self.next * 2).min(LONGEST);
        wait
    }

    /// Forgets the failures.
    pub(crate) fn reset(&mut self) {
        *self = Backoff::new();
    }
}

/// Why an instance does not start, or ends.
#[derive(Debug, thiserror::Error)]
enum Ended {
    /// The kernel stopped.
    #[error("the kernel stopped")]
    Stopped,
    /// The component is native, and is not loaded.
    #[error("a native component is not loaded")]
    Native,
    /// Its WebAssembly is no component.
    #[error("compiling failed")]
    Compile(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// An import is not linked.
    #[error("linking failed")]
    Link(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// Its state is not made.
    #[error("its state is not made")]
    State(#[from] state::Error),
    /// The instance does not start.
    #[error("instantiating failed")]
    Instantiate(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// An export does not resolve.
    #[error("its exports do not resolve")]
    Exports(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The instance trapped, or its `wasi:cli/run` returned an error.
    #[error("it trapped")]
    Trap(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// Returns `error` and its causes, each after a colon.
fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// A call in an instance's loop.
type Call<'a> = BoxFuture<'a, ()>;

/// A job handed to an instance: it runs in the instance's loop, and answers whoever handed it.
type Job = Box<dyn for<'a> FnOnce(&'a Accessor<State>, &'a Exports) -> Call<'a> + Send>;

/// The sending side of a component's jobs.
#[derive(Clone)]
pub(crate) struct Jobs {
    name: Arc<str>,
    jobs: mpsc::UnboundedSender<Job>,
}

impl Jobs {
    /// Runs `job` in the instance's loop, concurrently with the others, and returns what it
    /// returns: a trap, or its own answer.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the instance is not running, ends before `job` does, or
    /// traps in it.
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
        if self.jobs.send(job).is_err() {
            return Err(Error::Retry(format!("`{}` stopped", self.name)));
        }
        let ended = || Error::Retry(format!("`{}` is not running", self.name));
        let answered = answer.await.map_err(|_| ended())?;
        answered.map_err(|trap| Error::Retry(format!("{trap:#}")))
    }

    /// Calls `function` of the exported `interface` with `request`.
    pub(crate) async fn export(
        &self,
        interface: String,
        function: String,
        request: Message<Vec<u8>>,
    ) -> Result<Message<Vec<u8>>> {
        let name = self.name.clone();
        self.call(move |accessor, exports| {
            Box::pin(async move {
                let Some(&func) = exports.funcs.get(&(interface, function)) else {
                    return Ok(Err(Error::Reject(format!("`{name}` has no such function"))));
                };
                link::serve(accessor, func, request).await
            })
        })
        .await?
    }

    /// Hands `request` to the exported `wasi:http/handler`.
    pub(crate) async fn http(&self, request: HttpRequest) -> HttpResponse {
        let answered = self.call(move |accessor, exports| {
            Box::pin(async move { Ok(answer(accessor, exports.http.clone(), request).await) })
        });
        answered
            .await
            .unwrap_or_else(|_| web::status(http::StatusCode::SERVICE_UNAVAILABLE))
    }

    /// Tells the exported `locket:keyvalue/watcher` that `key` of `bucket` holds `value`, or,
    /// where `None`, was removed.
    pub(crate) async fn tell(
        &self,
        bucket: bindings::Bucket,
        key: String,
        value: Option<Vec<u8>>,
    ) -> Result<()> {
        self.call(move |accessor, exports| {
            Box::pin(async move {
                let watcher = accessor.with(|mut store| {
                    let pre = exports.instance.instance_pre(&store);
                    watcher::GuestIndices::new(&pre)?.load(&mut store, &exports.instance)
                })?;
                let bucket = accessor.with(|mut store| store.get().table.push(bucket))?;
                match value {
                    Some(value) => watcher.call_on_set(accessor, bucket, key, value).await,
                    None => watcher.call_on_delete(accessor, bucket, key).await,
                }
            })
        })
        .await
    }

    /// Hands `message` to the exported `locket:messaging/incoming-handler`: `Err` with why the
    /// handler fails it.
    pub(crate) async fn hand(
        &self,
        message: bindings::Message,
    ) -> Result<std::result::Result<(), String>> {
        self.call(move |accessor, exports| {
            Box::pin(async move {
                let handler = accessor.with(|mut store| {
                    let pre = exports.instance.instance_pre(&store);
                    incoming_handler::GuestIndices::new(&pre)?.load(&mut store, &exports.instance)
                })?;
                let message = accessor.with(|mut store| store.get().table.push(message))?;
                let handled = handler.call_handle(accessor, message).await?;
                Ok(handled.map_err(|error| format!("{error:?}")))
            })
        })
        .await
    }
}

/// A component placed on this kernel, as the declaration states it, and its task, aborted once
/// the slot is dropped.
pub(crate) struct Slot {
    pub(crate) component: Component,
    jobs: Jobs,
    shown: Shown,
    _task: AbortOnDropHandle<()>,
}

impl Slot {
    /// Starts the task of the component `name`, which `component` states in `declaration`.
    pub(crate) fn start(
        inner: &Arc<Inner>,
        declaration: Arc<Declaration>,
        name: &Name,
        component: Component,
    ) -> Slot {
        let (jobs, received) = mpsc::unbounded_channel();
        let shown = Shown {
            state: Arc::new(Mutex::new(kernel::State::Waiting("loading".into()))),
            changed: inner.changed.clone(),
        };
        let task = Task {
            inner: Arc::downgrade(inner),
            declaration,
            name: name.clone(),
            component: component.clone(),
            shown: shown.clone(),
            jobs: received,
        };
        Slot {
            component,
            jobs: Jobs {
                name: name.as_str().into(),
                jobs,
            },
            shown,
            _task: AbortOnDropHandle::new(tokio::spawn(task.supervise())),
        }
    }

    /// Returns the sending side of its jobs.
    pub(crate) fn jobs(&self) -> Jobs {
        self.jobs.clone()
    }

    /// Returns whether it runs.
    pub(crate) fn state(&self) -> kernel::State {
        lock(&self.shown.state).clone()
    }
}

/// The state a component shows, and what is notified at each change of it.
#[derive(Clone)]
struct Shown {
    state: Arc<Mutex<kernel::State>>,
    changed: Arc<Notify>,
}

impl Shown {
    /// Shows `state`.
    fn set(&self, state: kernel::State) {
        *lock(&self.state) = state;
        self.changed.notify_one();
    }
}

/// An instance's exports: each function of an exported interface, by the interface's and the
/// function's names, and its `wasi:http/handler`.
pub(crate) struct Exports {
    instance: Instance,
    funcs: HashMap<(String, String), Func>,
    http: Option<Arc<Proxy>>,
}

/// A component linked, from which each instance starts, and the slots its natives put.
struct Loaded {
    pre: InstancePre<State>,
    component: Arc<wasmtime::component::Component>,
    slots: Extensions,
}

/// The task of a component.
struct Task {
    inner: Weak<Inner>,
    declaration: Arc<Declaration>,
    name: Name,
    component: Component,
    shown: Shown,
    jobs: mpsc::UnboundedReceiver<Job>,
}

impl Task {
    /// Loads the component and runs one instance at a time, each until it traps.
    async fn supervise(mut self) {
        let mut backoff = Backoff::new();
        let mut generation = 0;
        loop {
            let loaded = match self.refusing(self.load()).await {
                Ok(loaded) => loaded,
                Err(ended) => {
                    self.ended("loading failed", &ended);
                    self.refusing(tokio::time::sleep(backoff.next())).await;
                    continue;
                }
            };
            loop {
                generation += 1;
                let started = tokio::time::Instant::now();
                let ended = match self.run(&loaded, generation).await {
                    Ok(()) => return,
                    Err(ended) => ended,
                };
                self.ended("instance ended", &ended);
                if started.elapsed() > LONGEST {
                    backoff.reset();
                }
                self.refusing(tokio::time::sleep(backoff.next())).await;
            }
        }
    }

    /// Shows the component restarting for `ended`, and takes it after `what` as its diagnostic.
    fn ended(&self, what: &str, ended: &Ended) {
        let reason = chain(ended);
        if let Some(inner) = self.inner.upgrade() {
            inner.diagnostic(&self.name, &format!("{what}: {reason}"));
        }
        self.shown.set(kernel::State::Restarting(reason));
    }

    /// Runs `future`, dropping each job that arrives meanwhile, which answers it
    /// [`Error::Retry`].
    async fn refusing<T>(&mut self, future: impl Future<Output = T>) -> T {
        let mut future = pin!(future);
        loop {
            tokio::select! {
                output = &mut future => return output,
                Some(job) = self.jobs.recv() => drop(job),
            }
        }
    }

    /// Reads, compiles and links the component.
    fn load(&self) -> impl Future<Output = std::result::Result<Loaded, Ended>> + use<> {
        let (inner, source, shown) = (
            self.inner.clone(),
            self.component.source.clone(),
            self.shown.clone(),
        );
        let (name, declaration) = (self.name.clone(), self.declaration.clone());
        async move {
            let Source::Blob(object) = source else {
                return Err(Ended::Native);
            };
            let wasm = read(&inner, object.hash, &shown)
                .await
                .ok_or(Ended::Stopped)?;
            let component = runtime::compile(object.hash, wasm)
                .await
                .map_err(|error| Ended::Compile(error.into()))?;
            let inner = inner.upgrade().ok_or(Ended::Stopped)?;
            let (linker, slots) = state::linker(&inner, &declaration, &name, &component)
                .map_err(|error| Ended::Link(error.into()))?;
            let pre = linker
                .instantiate_pre(&component)
                .map_err(|error| Ended::Link(error.into()))?;
            Ok(Loaded {
                pre,
                component,
                slots,
            })
        }
    }

    /// Runs the `generation`th instance until it traps, or until the slot is dropped.
    async fn run(&mut self, loaded: &Loaded, generation: u64) -> std::result::Result<(), Ended> {
        let inner = self.inner.upgrade().ok_or(Ended::Stopped)?;
        let state = State::new(
            &inner,
            &self.declaration,
            &self.name,
            &self.component,
            generation,
            loaded.slots.clone(),
        )?;
        drop(inner);
        let mut store = Store::new(runtime::engine(), state);
        store.limiter(|state| &mut state.memory);
        let instance = loaded
            .pre
            .instantiate_async(&mut store)
            .await
            .map_err(|error| Ended::Instantiate(error.into()))?;
        let exports = exports(&loaded.component, instance, &mut store)
            .map_err(|error| Ended::Exports(error.into()))?;
        self.shown.set(kernel::State::Running);
        let jobs = &mut self.jobs;
        let served = store
            .run_concurrent(async |accessor| serve(accessor, &exports, jobs).await)
            .await;
        served
            .and_then(|served| served)
            .map_err(|error| Ended::Trap(error.into()))
    }
}

/// Returns the exports of `instance`, an instance of `component` in `store`.
fn exports(
    component: &wasmtime::component::Component,
    instance: Instance,
    store: &mut Store<State>,
) -> wasmtime::Result<Exports> {
    let engine = component.engine();
    let mut funcs = HashMap::new();
    let mut http = None;
    for (interface, export) in component.component_type().exports(engine) {
        let ComponentItem::ComponentInstance(exported) = export.ty else {
            continue;
        };
        if names::is(interface, "wasi:http/handler") {
            http = Some(Arc::new(Proxy::P3(Service::new(&mut *store, &instance)?)));
        }
        let index = component
            .get_export_index(None, interface)
            .ok_or_else(|| format_err!("no export `{interface}`"))?;
        for (function, item) in exported.exports(engine) {
            if !matches!(item.ty, ComponentItem::ComponentFunc(_)) {
                continue;
            }
            let func = component
                .get_export_index(Some(&index), function)
                .and_then(|index| instance.get_func(&mut *store, index))
                .ok_or_else(|| format_err!("no function `{interface}/{function}`"))?;
            funcs.insert((interface.to_owned(), function.to_owned()), func);
        }
    }
    Ok(Exports {
        instance,
        funcs,
        http,
    })
}

/// Calls `wasi:cli/run` once where the instance exports it, and runs each job `jobs` hands over,
/// concurrently; returns once `jobs` ends.
///
/// # Errors
///
/// Returns an error, which ends the instance, where `wasi:cli/run` returns an error. One that
/// returns `ok` has finished, and the instance serves on.
async fn serve(
    accessor: &Accessor<State>,
    exports: &Exports,
    jobs: &mut mpsc::UnboundedReceiver<Job>,
) -> wasmtime::Result<()> {
    let mut calls: FuturesUnordered<Call<'_>> = FuturesUnordered::new();
    let run = exports.funcs.iter().find(|((interface, function), _)| {
        names::is(interface, "wasi:cli/run") && function == "run"
    });
    let run = run.map(|(_, &run)| run);
    let mut ran = pin!(
        async move {
            let Some(run) = run else {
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
            job = jobs.recv() => match job {
                Some(job) => calls.push(job(accessor, exports)),
                None => return Ok(()),
            },
            Some(()) = calls.next() => {}
            finished = &mut ran, if !ran.is_terminated() => finished?,
        }
    }
}

/// Answers `request` with the instance's `wasi:http/handler`, where it exports one.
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
    // A request refused before the guest sees it is answered through `sender`.
    if let Ok(prepared) = prepared {
        drop(prepared.run(accessor, std::future::pending::<()>()).await);
    }
    match receiver.await {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => web::failed(&error),
        Err(_) => web::status(http::StatusCode::SERVICE_UNAVAILABLE),
    }
}

/// Returns the WebAssembly of the blob `hash` from the host's store; waits while the store does
/// not hold it and no store host serves it.
///
/// Returns `None` once the kernel stops.
async fn read(inner: &Weak<Inner>, hash: locket::Hash, shown: &Shown) -> Option<bytes::Bytes> {
    let mut backoff = Backoff::new();
    loop {
        let read = inner.upgrade()?.read(hash);
        match read.await {
            Ok(wasm) => return Some(wasm),
            Err(error) => {
                shown.set(kernel::State::Waiting(format!("blob {hash}: {error}")));
                tokio::time::sleep(backoff.next()).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_backoff_doubles_up_to_a_minute_and_resets() {
        let mut backoff = Backoff::new();
        let waits: Vec<u64> = (0..8).map(|_| backoff.next().as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60]);
        backoff.reset();
        assert_eq!(backoff.next(), Duration::from_secs(1));
    }
}
