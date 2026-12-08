//! [`Slot`]: a component placed on this kernel, and the task that runs its one instance at a
//! time.
//!
//! The task obtains the component's WebAssembly, compiles and links it, and runs an instance in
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
use locket::declaration::{Component, Declaration, Source};
use locket::{Blob, Client as _, Error, Hash, Principal, Result, kernel, nix};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use wasmtime::component::{Accessor, InstancePre, TypedFunc};
use wasmtime::{AsContextMut as _, Store};
use wasmtime_wasi_http::WasiHttpView as _;
use wasmtime_wasi_http::handler::{Prepared, Proxy};
use wasmtime_wasi_http::p3::bindings::Service;

use crate::bindings;
use crate::inner::{Inner, Operator, Own, lock};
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
    /// A request on the export `handler` of `package`.
    Request {
        principal: Principal,
        package: String,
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
    /// Delivers `bytes` from `principal` to the export `handler` of `package`.
    pub(crate) async fn request(
        &self,
        principal: Principal,
        package: String,
        bytes: Vec<u8>,
    ) -> Result<Vec<u8>> {
        let (reply, response) = oneshot::channel();
        let job = Job::Request {
            principal,
            package,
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

/// What a component shows of itself.
#[derive(Debug, Clone)]
struct Shown {
    hash: Option<Hash>,
    state: kernel::State,
}

/// The state a component shows, shared with its task.
#[derive(Debug, Clone)]
struct Shared(Arc<Mutex<Shown>>);

impl Shared {
    fn set(&self, state: kernel::State) {
        lock(&self.0).state = state;
    }

    fn hash(&self, hash: Hash) {
        lock(&self.0).hash = Some(hash);
    }

    fn reason(&self) -> String {
        match &lock(&self.0).state {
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
        let shown = Shared(Arc::new(Mutex::new(Shown { hash: None, state })));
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

    /// Returns the hash of its WebAssembly, once known.
    pub(crate) fn hash(&self) -> Option<Hash> {
        lock(&self.shown.0).hash
    }

    /// Returns its status, as the component `name`.
    pub(crate) fn status(&self, name: &str) -> kernel::Component {
        let shown = lock(&self.shown.0).clone();
        kernel::Component {
            name: name.to_owned(),
            hash: shown.hash,
            state: shown.state,
        }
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
            } else if let Some((package, locket::Interface::Handler)) = names::line(name) {
                exports.handlers.insert(package, name.to_owned());
            }
        }
        exports
    }
}

/// The export `handle` of a package's `handler`.
type Handle =
    TypedFunc<(bindings::Principal, Vec<u8>), (std::result::Result<Vec<u8>, bindings::Error>,)>;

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
                if started.elapsed() > LONGEST {
                    backoff.reset();
                }
                self.shown.set(kernel::State::Restarting(reason));
                self.refusing(tokio::time::sleep(backoff.next())).await;
            }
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

    /// Obtains, compiles and links the component.
    fn load(&self) -> impl Future<Output = std::result::Result<Loaded, String>> + use<> {
        let (inner, source, shown) = (
            self.inner.clone(),
            self.component.source.clone(),
            self.shown.clone(),
        );
        let name = self.name.clone();
        async move {
            let wasm = obtain(&inner, &source, &shown).await;
            let (hash, wasm) = wasm.ok_or_else(|| "kernel stopped".to_owned())?;
            shown.hash(hash);
            let component = runtime::compile(hash, wasm)
                .await
                .map_err(|error| format!("compiling failed: {error:#}"))?;
            let inner = inner.upgrade().ok_or_else(|| "kernel stopped".to_owned())?;
            let linker = state::linker(&inner, &name, &component)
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
                Some(Job::Request { principal, package, bytes, reply }) => {
                    let Some(handle) = funcs.handlers.get(&package).copied() else {
                        let refused = format!("`{name}` does not handle `{package}`");
                        drop(reply.send(Err(Error::Reject(refused))));
                        continue;
                    };
                    calls.push(Box::pin(async move {
                        let principal = bindings::Principal::from(principal);
                        let (answered,) = handle.call_concurrent(accessor, (principal, bytes)).await?;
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

/// Returns the WebAssembly of `source`, and its hash: from the cache directory, else from the
/// operator that handed the declaration or the blob's host. Waits for a derivation's build.
///
/// Returns `None` once the kernel stops.
async fn obtain(inner: &Weak<Inner>, source: &Source, shown: &Shared) -> Option<(Hash, Vec<u8>)> {
    let blob = match source {
        Source::Blob(blob) => blob.clone(),
        Source::Derivation(derivation) => built(inner, &derivation.path, shown).await?,
    };
    let path = inner
        .upgrade()?
        .directories
        .cache
        .join("components")
        .join(format!("{}.wasm", blob.hash));
    if let Ok(wasm) = tokio::fs::read(&path).await
        && Hash::of(&wasm) == blob.hash
    {
        return Some((blob.hash, wasm));
    }
    let mut backoff = Backoff::new();
    loop {
        shown.set(kernel::State::Waiting(format!("blob {}", blob.hash)));
        let strong = inner.upgrade()?;
        match fetch(&strong, &blob).await {
            Ok(wasm) => {
                let written = write(path, wasm.clone()).await;
                if let Err(error) = written {
                    tracing::warn!("caching blob {} failed: {error}", blob.hash);
                }
                return Some((blob.hash, wasm));
            }
            Err(error) => {
                shown.set(kernel::State::Waiting(format!(
                    "blob {}: {error}",
                    blob.hash
                )));
                tokio::time::sleep(backoff.next()).await;
            }
        }
    }
}

/// Reads `blob` from the operator that handed the declaration, or else from the blob's host.
async fn fetch(inner: &Inner, blob: &Blob) -> Result<Vec<u8>> {
    match inner.applied().and_then(|applied| applied.operator) {
        Some(operator) => locket::blob::read(&Operator(inner, operator), blob).await,
        None => locket::blob::read(&Own(inner), blob).await,
    }
}

/// Writes `bytes` to the file at `path`, replacing it whole.
async fn write(path: std::path::PathBuf, bytes: Vec<u8>) -> std::io::Result<()> {
    let written = tokio::task::spawn_blocking(move || {
        identity::file::write(path, 0o600, |file| std::io::Write::write_all(file, &bytes))
    });
    written.await.map_err(std::io::Error::other)?
}

/// Waits for the build of the derivation `path`, and returns the component it built.
///
/// Returns `None` once the kernel stops.
async fn built(inner: &Weak<Inner>, path: &str, shown: &Shared) -> Option<Blob> {
    let mut backoff = Backoff::new();
    // `None` until the derivation's newest run is read; then the offset the topic is watched
    // after, `None` for its start.
    let mut after: Option<Option<u64>> = None;
    shown.set(kernel::State::Waiting(format!("build of `{path}`")));
    loop {
        let strong = inner.upgrade()?;
        let read = match after {
            None => Own(&strong)
                .get::<nix::Run>(&path.to_owned())
                .await
                .map(|run| run.into_iter().collect()),
            Some(after) => Own(&strong).watch::<nix::Run>(after, 64).await,
        };
        drop(strong);
        let records: Vec<_> = match read {
            Ok(records) => records,
            Err(error) => {
                let reason = format!("build of `{path}`: {error}");
                shown.set(kernel::State::Waiting(reason));
                tokio::time::sleep(backoff.next()).await;
                continue;
            }
        };
        backoff.reset();
        after = Some(
            records
                .last()
                .map(|record| record.offset)
                .or(after.flatten()),
        );
        let runs = records.into_iter().filter(|record| record.key == path);
        let Some(run) = runs.filter_map(|record| record.value).next_back() else {
            continue;
        };
        match run.state {
            nix::State::Built {
                component: Some(blob),
                ..
            } => return Some(blob),
            nix::State::Built {
                component: None, ..
            } => {
                shown.set(kernel::State::Waiting(format!(
                    "`{path}` builds no component"
                )));
            }
            nix::State::Building { host } => {
                shown.set(kernel::State::Waiting(format!(
                    "build of `{path}` on `{host}`"
                )));
            }
            nix::State::Failed { host, reason } => {
                let reason = format!("build of `{path}` failed on `{host}`: {reason}");
                shown.set(kernel::State::Waiting(reason));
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
