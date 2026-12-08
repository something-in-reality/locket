//! [`Slot`]: a component placed on this kernel, and the task that runs its one instance at a
//! time.
//!
//! The task reads the component's WebAssembly from the host's store, pulled from a store host
//! where the store lacks it, compiles and links it, and runs an instance in
//! one `run_concurrent` loop that answers each request concurrently with the others. A trap ends
//! the instance; the requests in flight are answered [`Error::Retry`], and a new instance starts
//! after [`Backoff`].

use std::collections::HashMap;
use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use locket::declaration::{Component, Declaration, Line, Source};
use locket::{Error, Import, Interface, Principal, Result, kernel};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use wasmtime::component::{Accessor, InstancePre, TypedFunc};
use wasmtime::{AsContextMut as _, Store};
use wasmtime_wasi_http::WasiHttpView as _;
use wasmtime_wasi_http::handler::{Prepared, Proxy};
use wasmtime_wasi_http::p3::bindings::Service;

use crate::bindings;
use crate::inner::{self, Inner, lock};
use crate::state::State;
use crate::wire::{HttpRequest, HttpResponse};
use crate::{names, runtime, state, web};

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

/// A request handed to an instance.
enum Job {
    /// A request on `import`, to the export `handler` that serves it.
    Request {
        principal: Principal,
        import: Import,
        bytes: Vec<u8>,
        reply: oneshot::Sender<Result<Vec<u8>>>,
    },
    /// A request on the export `wasi:http/handler`.
    Http {
        request: HttpRequest,
        reply: oneshot::Sender<HttpResponse>,
    },
}

/// The sending side of a component's requests.
#[derive(Clone)]
pub(crate) struct Jobs {
    name: Arc<str>,
    jobs: mpsc::UnboundedSender<Job>,
}

impl Jobs {
    /// Delivers `bytes` from `principal`, sent on `import`, to the export `handler` that serves
    /// it.
    pub(crate) async fn request(
        &self,
        principal: Principal,
        import: Import,
        bytes: Vec<u8>,
    ) -> Result<Vec<u8>> {
        let (reply, response) = oneshot::channel();
        let job = Job::Request {
            principal,
            import,
            bytes,
            reply,
        };
        if self.jobs.send(job).is_err() {
            return Err(Error::Retry(format!("`{}` stopped", self.name)));
        }
        let ended = || Error::Retry(format!("`{}` ended before it answered", self.name));
        response.await.map_err(|_| ended())?
    }

    /// Delivers `request` to the export `wasi:http/handler`.
    pub(crate) async fn http(&self, request: HttpRequest) -> HttpResponse {
        let (reply, response) = oneshot::channel();
        if self.jobs.send(Job::Http { request, reply }).is_err() {
            return web::status(http::StatusCode::SERVICE_UNAVAILABLE);
        }
        response
            .await
            .unwrap_or_else(|_| web::status(http::StatusCode::SERVICE_UNAVAILABLE))
    }
}

/// The state a component shows, shared with its task, which notifies `changed` of each change.
#[derive(Debug, Clone)]
struct Shared {
    state: Arc<Mutex<kernel::State>>,
    changed: Arc<tokio::sync::Notify>,
}

impl Shared {
    fn set(&self, state: kernel::State) {
        *lock(&self.state) = state;
        self.changed.notify_one();
    }

    fn reason(&self) -> String {
        match &*lock(&self.state) {
            kernel::State::Running => "running".to_owned(),
            kernel::State::Waiting(reason) | kernel::State::Restarting(reason) => reason.clone(),
        }
    }
}

/// A component placed on this kernel, as the declaration states it, and its task.
pub(crate) struct Slot {
    pub(crate) component: Component,
    jobs: Jobs,
    shown: Shared,
    task: JoinHandle<()>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Slot {
    /// Starts the task of the component `name`, which `component` states in `declaration`.
    pub(crate) fn start(
        inner: &Arc<Inner>,
        declaration: Arc<Declaration>,
        name: &str,
        component: Component,
    ) -> Slot {
        let (jobs, received) = mpsc::unbounded_channel();
        let state = kernel::State::Waiting("loading".into());
        let shown = Shared {
            state: Arc::new(Mutex::new(state)),
            changed: inner.changed.clone(),
        };
        let task = Task {
            inner: Arc::downgrade(inner),
            declaration,
            name: name.to_owned(),
            component: component.clone(),
            shown: shown.clone(),
            jobs: received,
        };
        Slot {
            component,
            jobs: Jobs {
                name: name.into(),
                jobs,
            },
            shown,
            task: tokio::spawn(task.supervise()),
        }
    }

    /// Returns the sending side of its requests.
    pub(crate) fn jobs(&self) -> Jobs {
        self.jobs.clone()
    }

    /// Returns whether it runs.
    pub(crate) fn state(&self) -> kernel::State {
        lock(&self.shown.state).clone()
    }
}

/// A component's exports, by name.
#[derive(Debug, Default)]
struct Exports {
    /// The export `handler` of each package, by the package's name and major version.
    handlers: HashMap<String, String>,
    /// `wasi:cli/run`.
    run: Option<String>,
    /// `wasi:http/handler`.
    http: bool,
}

impl Exports {
    /// Returns the exports of `component`.
    fn of(component: &wasmtime::component::Component) -> Exports {
        let mut exports = Exports::default();
        for (name, _) in component.component_type().exports(runtime::engine()) {
            if names::is(name, "wasi:http/handler") {
                exports.http = true;
            } else if names::is(name, "wasi:cli/run") {
                exports.run = Some(name.to_owned());
            } else if let Ok(line) = Line::from_name(name)
                && line.interface == Interface::Handler
            {
                exports.handlers.insert(line.package, name.to_owned());
            }
        }
        exports
    }
}

/// The export `handle` of a package's `handler`.
type Handle = TypedFunc<
    (bindings::Principal, bindings::Import, Vec<u8>),
    (std::result::Result<Vec<u8>, bindings::Error>,),
>;

/// The export `run` of `wasi:cli/run`.
type Run = TypedFunc<(), (std::result::Result<(), ()>,)>;

/// The functions of an instance.
struct Funcs {
    handlers: HashMap<String, Handle>,
    run: Option<Run>,
    http: Option<Arc<Proxy>>,
}

/// A component linked, from which each instance starts.
struct Loaded {
    pre: InstancePre<State>,
    exports: Exports,
}

/// A call in an instance's loop.
type Call<'a> = Pin<Box<dyn Future<Output = wasmtime::Result<()>> + Send + 'a>>;

/// The task of a component.
struct Task {
    inner: Weak<Inner>,
    declaration: Arc<Declaration>,
    name: String,
    component: Component,
    shown: Shared,
    jobs: mpsc::UnboundedReceiver<Job>,
}

impl Task {
    /// Loads the component and runs one instance at a time, each until it traps.
    async fn supervise(mut self) {
        let mut backoff = Backoff::new();
        let mut generation = 0;
        loop {
            let loaded = self.refusing(self.load()).await;
            let loaded = match loaded {
                Ok(loaded) => loaded,
                Err(reason) => {
                    tracing::warn!(component = %self.name, "loading failed: {reason}");
                    self.echo(&format!("loading failed: {reason}"));
                    self.shown.set(kernel::State::Restarting(reason));
                    self.refusing(tokio::time::sleep(backoff.next())).await;
                    continue;
                }
            };
            loop {
                generation += 1;
                let started = tokio::time::Instant::now();
                let reason = match self.run(&loaded, generation).await {
                    Ok(()) => return,
                    Err(reason) => reason,
                };
                tracing::warn!(component = %self.name, "instance ended: {reason}");
                self.echo(&format!("instance ended: {reason}"));
                if started.elapsed() > LONGEST {
                    backoff.reset();
                }
                self.shown.set(kernel::State::Restarting(reason));
                self.refusing(tokio::time::sleep(backoff.next())).await;
            }
        }
    }

    /// Writes `line` of the component to this process's standard error, where the kernel is
    /// built to.
    fn echo(&self, line: &str) {
        if let Some(inner) = self.inner.upgrade() {
            inner.echo(&self.name, line);
        }
    }

    /// Runs `future`, answering each request that arrives meanwhile [`Error::Retry`].
    async fn refusing<T>(&mut self, future: impl Future<Output = T>) -> T {
        let mut future = pin!(future);
        loop {
            tokio::select! {
                output = &mut future => return output,
                Some(job) = self.jobs.recv() => {
                    let reason = format!("`{}` is not running: {}", self.name, self.shown.reason());
                    match job {
                        Job::Request { reply, .. } => drop(reply.send(Err(Error::Retry(reason)))),
                        Job::Http { reply, .. } => {
                            drop(reply.send(web::status(http::StatusCode::SERVICE_UNAVAILABLE)));
                        }
                    }
                }
            }
        }
    }

    /// Reads, compiles and links the component.
    fn load(&self) -> impl Future<Output = std::result::Result<Loaded, String>> + use<> {
        let (inner, source, shown) = (
            self.inner.clone(),
            self.component.source.clone(),
            self.shown.clone(),
        );
        let (name, world) = (self.name.clone(), self.component.world.clone());
        async move {
            let Source::Blob(blob) = source else {
                return Err("a native component is not loaded".to_owned());
            };
            let wasm = read(&inner, blob.hash, &shown).await;
            let wasm = wasm.ok_or_else(|| "kernel stopped".to_owned())?;
            let component = runtime::compile(blob.hash, wasm)
                .await
                .map_err(|error| format!("compiling failed: {error:#}"))?;
            let inner = inner.upgrade().ok_or_else(|| "kernel stopped".to_owned())?;
            let linker = state::linker(&inner, &name, &world, &component)
                .map_err(|error| format!("linking failed: {error:#}"))?;
            let pre = linker
                .instantiate_pre(&component)
                .map_err(|error| format!("linking failed: {error:#}"))?;
            Ok(Loaded {
                pre,
                exports: Exports::of(&component),
            })
        }
    }

    /// Runs the `generation`th instance until it traps, or until the slot is dropped.
    async fn run(&mut self, loaded: &Loaded, generation: u64) -> std::result::Result<(), String> {
        let inner = self
            .inner
            .upgrade()
            .ok_or_else(|| "kernel stopped".to_owned())?;
        let state = State::new(
            &inner,
            &self.declaration,
            &self.name,
            &self.component,
            generation,
        )?;
        drop(inner);
        let mut store = Store::new(runtime::engine(), state);
        store.limiter(|state| &mut state.memory);
        let instance = loaded
            .pre
            .instantiate_async(&mut store)
            .await
            .map_err(|error| format!("instantiating failed: {error:#}"))?;
        let funcs = funcs(&instance, &mut store, &loaded.exports)
            .map_err(|error| format!("exports: {error:#}"))?;
        self.shown.set(kernel::State::Running);
        let (name, jobs) = (&self.name, &mut self.jobs);
        let served = store
            .run_concurrent(async |accessor| serve(accessor, name, &funcs, jobs).await)
            .await;
        match served {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) | Err(error) => Err(format!("{error:#}")),
        }
    }
}

/// Returns the functions of `instance` that `exports` names.
fn funcs(
    instance: &wasmtime::component::Instance,
    store: &mut Store<State>,
    exports: &Exports,
) -> wasmtime::Result<Funcs> {
    let mut handlers = HashMap::new();
    for (package, name) in &exports.handlers {
        handlers.insert(package.clone(), func(instance, store, name, "handle")?);
    }
    let run = exports
        .run
        .as_deref()
        .map(|name| func(instance, store, name, "run"))
        .transpose()?;
    let http = if exports.http {
        Some(Arc::new(Proxy::P3(Service::new(&mut *store, instance)?)))
    } else {
        None
    };
    Ok(Funcs {
        handlers,
        run,
        http,
    })
}

/// Returns the function `name` of the instance `interface` exports.
fn func<P, R>(
    instance: &wasmtime::component::Instance,
    store: &mut Store<State>,
    interface: &str,
    name: &str,
) -> wasmtime::Result<TypedFunc<P, R>>
where
    P: wasmtime::component::ComponentNamedList + wasmtime::component::Lower,
    R: wasmtime::component::ComponentNamedList + wasmtime::component::Lift,
{
    let exported = instance
        .get_export_index(&mut *store, None, interface)
        .ok_or_else(|| wasmtime::format_err!("no export `{interface}`"))?;
    let func = instance
        .get_export_index(&mut *store, Some(&exported), name)
        .ok_or_else(|| wasmtime::format_err!("no function `{name}` in `{interface}`"))?;
    instance.get_typed_func(&mut *store, &func)
}

/// Calls `run` once, and the export of each request `jobs` hands over, concurrently; returns
/// an instance's trap, or once `jobs` ends.
async fn serve(
    accessor: &Accessor<State>,
    name: &str,
    funcs: &Funcs,
    jobs: &mut mpsc::UnboundedReceiver<Job>,
) -> wasmtime::Result<()> {
    let mut calls: FuturesUnordered<Call<'_>> = FuturesUnordered::new();
    if let Some(run) = funcs.run {
        calls.push(Box::pin(async move {
            let (_ran,) = run.call_concurrent(accessor, ()).await?;
            Ok(())
        }));
    }
    loop {
        tokio::select! {
            job = jobs.recv() => match job {
                None => return Ok(()),
                Some(Job::Request { principal, import, bytes, reply }) => {
                    let package = inner::export(&import);
                    let Some(handle) = funcs.handlers.get(package).copied() else {
                        let refused = format!("`{name}` does not handle `{package}`");
                        drop(reply.send(Err(Error::Reject(refused))));
                        continue;
                    };
                    calls.push(Box::pin(async move {
                        let principal = bindings::Principal::from(principal);
                        let import = bindings::Import::from(import);
                        let arguments = (principal, import, bytes);
                        let (answered,) = handle.call_concurrent(accessor, arguments).await?;
                        drop(reply.send(answered.map_err(Error::from)));
                        Ok(())
                    }));
                }
                Some(Job::Http { request, reply }) => {
                    let Some(proxy) = funcs.http.clone() else {
                        drop(reply.send(web::status(http::StatusCode::NOT_FOUND)));
                        continue;
                    };
                    calls.push(Box::pin(answer(accessor, proxy, request, reply)));
                }
            },
            Some(called) = calls.next() => called?,
        }
    }
}

/// Answers `request` with the instance's `wasi:http/handler`; returns the instance's trap.
async fn answer(
    accessor: &Accessor<State>,
    proxy: Arc<Proxy>,
    request: HttpRequest,
    reply: oneshot::Sender<HttpResponse>,
) -> wasmtime::Result<()> {
    let (sender, receiver) = futures::channel::oneshot::channel();
    let prepared = accessor.with(|mut store| {
        Prepared::new(store.as_context_mut(), &proxy, request, State::http, sender)
    });
    // A request refused before the guest sees it is answered through `sender`.
    if let Ok(prepared) = prepared {
        prepared.run(accessor, std::future::pending::<()>()).await?;
    }
    let response = match receiver.await {
        Ok(Ok(response)) => response,
        Ok(Err(error)) if error.is::<wasmtime::Trap>() => return Err(error),
        Ok(Err(error)) => web::failed(&error),
        Err(_) => web::status(http::StatusCode::SERVICE_UNAVAILABLE),
    };
    drop(reply.send(response));
    Ok(())
}

/// Returns the WebAssembly of the blob `hash` from the host's store, pulled from a store host
/// where the store lacks it; waits while no store host serves it.
///
/// Returns `None` once the kernel stops.
async fn read(inner: &Weak<Inner>, hash: locket::Hash, shown: &Shared) -> Option<bytes::Bytes> {
    let mut backoff = Backoff::new();
    loop {
        let strong = inner.upgrade()?;
        let read = strong.store.bytes(hash, &strong.stores()).await;
        drop(strong);
        match read {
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
