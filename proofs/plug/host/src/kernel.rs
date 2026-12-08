//! [`Kernel`]: components as one long-lived instance each, their asks delivered to the
//! instances that answer them.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use identity::{EndpointId, Root, Seed};
use iroh::protocol::Router;
use net::{Alpn, Loopback};
use tokio::sync::{mpsc, oneshot};
use wasmtime::component::{Accessor, Component, Instance, InstancePre, Linker, ResourceTable, TypedFunc};
use wasmtime::{Engine, Store};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

use crate::plug::{Blob, Caller, Event, Placement, Published, Refusal};
use crate::wire::{self, Ask, Protocol, Wire};

/// A package's `answer`, as the kernel calls it.
type Answer = TypedFunc<(Caller, Vec<u8>), (Result<Vec<u8>, Refusal>,)>;

/// `wasi:cli/run`'s `run`.
type Run = TypedFunc<(), (Result<(), ()>,)>;

/// A call into an instance, run within its store's event loop.
type Call<'a> = Pin<Box<dyn Future<Output = wasmtime::Result<()>> + Send + 'a>>;

/// What an instance's store holds: WASI's context and its resources.
pub struct State {
    wasi: WasiCtx,
    table: ResourceTable,
}

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

/// A kernel: its host's name, its engine, its components, the routes of their asks, the tables
/// of the topics they publish, and its endpoint once bound. Clones share the kernel.
#[derive(Clone)]
pub struct Kernel(pub(crate) Arc<Inner>);

pub(crate) struct Inner {
    host: String,
    engine: Engine,
    components: Mutex<HashMap<String, Handle>>,
    routes: Mutex<HashMap<String, Target>>,
    topics: Mutex<HashMap<String, BTreeMap<Vec<u8>, Event>>>,
    offset: AtomicU64,
    hosts: Mutex<HashMap<EndpointId, String>>,
    endpoint: Option<(net::Endpoint, Router)>,
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inner").field("host", &self.host).finish_non_exhaustive()
    }
}

/// A running component: where its requests go, and how many instances of it have started.
#[derive(Clone)]
struct Handle {
    requests: mpsc::UnboundedSender<Delivery>,
    instances: Arc<AtomicU64>,
}

/// One request of a component, and where its reply goes.
struct Delivery {
    caller: Caller,
    request: Vec<u8>,
    reply: oneshot::Sender<Result<Vec<u8>, Refusal>>,
}

/// What answers a package's requests: a component of this kernel, or one of another's.
#[derive(Clone)]
enum Target {
    Local(String),
    Remote {
        component: String,
        client: irpc::Client<Protocol>,
    },
}

/// The exports a kernel calls, by their names in the component.
#[derive(Debug, Clone, Default)]
struct Exports {
    answer: Option<String>,
    run: Option<String>,
}

impl Kernel {
    /// Returns a kernel of host `host` with no endpoint.
    pub fn new(host: &str) -> Kernel {
        Kernel(Arc::new(Inner::new(host, None)))
    }

    /// Returns a kernel of host `host` whose endpoint, on `network`, serves [`wire::ALPN`].
    pub async fn bind(host: &str, network: &Loopback) -> Kernel {
        let key = Seed::<Root>::generate().endpoint_key();
        let endpoint = net::Builder::new(key, None)
            .loopback(network)
            .admit(net::Open)
            .bind()
            .await
            .expect("an endpoint on loopback");
        Kernel(Arc::new_cyclic(|weak| {
            let router = endpoint
                .router()
                .accept(wire::ALPN, Wire(weak.clone()))
                .spawn();
            Inner::new(host, Some((endpoint, router)))
        }))
    }

    /// Returns the kernel's engine.
    pub fn engine(&self) -> &Engine {
        &self.0.engine
    }

    /// Returns the kernel's endpoint id.
    pub fn id(&self) -> EndpointId {
        self.endpoint().id()
    }

    fn endpoint(&self) -> &net::Endpoint {
        &self.0.endpoint.as_ref().expect("a bound kernel").0
    }

    /// Names `other`'s endpoint by its host, as the declaration names each host's key.
    pub fn knows(&self, other: &Kernel) {
        lock(&self.0.hosts).insert(other.id(), other.0.host.clone());
    }

    /// Returns the host `peer`'s endpoint is, if the kernel knows it.
    pub(crate) fn host_of(&self, peer: &EndpointId) -> Option<String> {
        lock(&self.0.hosts).get(peer).cloned()
    }

    /// Routes the requests of package `identity` to component `component` of `other`.
    pub fn route(&self, identity: &str, other: &Kernel, component: &str) {
        let client = self.endpoint().client(other.id(), Alpn::from_static(wire::ALPN));
        let target = Target::Remote {
            component: component.to_owned(),
            client,
        };
        lock(&self.0.routes).insert(identity.to_owned(), target);
    }

    /// Returns how many instances of `component` have started.
    pub fn instances(&self, component: &str) -> u64 {
        lock(&self.0.components)
            .get(component)
            .map_or(0, |handle| handle.instances.load(Ordering::SeqCst))
    }

    /// Returns the newest event of each key of topic `identity`.
    pub fn table(&self, identity: &str) -> BTreeMap<Vec<u8>, Event> {
        lock(&self.0.topics).get(identity).cloned().unwrap_or_default()
    }

    /// Compiles `wasm`, links each import by its name, and runs it as component `name`: one
    /// instance, started again once it ends.
    pub fn load(&self, name: &str, wasm: &[u8]) -> wasmtime::Result<()> {
        let component = Component::new(&self.0.engine, wasm)?;
        self.start(name, &component)
    }

    /// Links `component`'s imports by their names, and runs it as component `name`.
    pub fn start(&self, name: &str, component: &Component) -> wasmtime::Result<()> {
        let engine = &self.0.engine;
        let mut linker = Linker::<State>::new(engine);
        wasmtime_wasi::p3::cli::add_to_linker(&mut linker)?;
        wasmtime_wasi::p3::clocks::add_to_linker(&mut linker)?;
        wasmtime_wasi::p3::random::add_to_linker(&mut linker)?;
        let ty = component.component_type();
        for (import, _) in ty.imports(engine) {
            if import.starts_with("wasi:") {
                continue;
            }
            let (identity, interface) =
                crate::split(import).ok_or_else(|| wasmtime::format_err!("`{import}` is no package's interface"))?;
            match (identity.as_str(), interface) {
                ("locket:plug@1", "types") => drop(linker.instance(import)?),
                (_, "ask") => self.link_ask(&mut linker, import, name, identity)?,
                (_, "publish") => self.link_publish(&mut linker, import, name, identity)?,
                (_, "read") => self.link_read(&mut linker, import, identity)?,
                _ => wasmtime::bail!("`{import}` has no route"),
            }
        }
        let mut exports = Exports::default();
        for (export, _) in ty.exports(engine) {
            match crate::split(export) {
                Some((identity, "answer")) => {
                    lock(&self.0.routes)
                        .entry(identity)
                        .or_insert_with(|| Target::Local(name.to_owned()));
                    exports.answer = Some(export.to_owned());
                }
                Some((identity, "run")) if identity == "wasi:cli@0" => exports.run = Some(export.to_owned()),
                _ => {}
            }
        }
        let pre = linker.instantiate_pre(component)?;
        let (requests, receiver) = mpsc::unbounded_channel();
        let instances = Arc::new(AtomicU64::new(0));
        lock(&self.0.components).insert(
            name.to_owned(),
            Handle {
                requests,
                instances: instances.clone(),
            },
        );
        tokio::spawn(supervise(engine.clone(), pre, exports, receiver, instances));
        Ok(())
    }

    /// Asks component `component` of this kernel for `caller`.
    pub async fn deliver(&self, component: &str, caller: Caller, request: Vec<u8>) -> Result<Vec<u8>, Refusal> {
        let handle = lock(&self.0.components).get(component).cloned();
        let Some(handle) = handle else {
            return Err(Refusal::Reject(format!("no component `{component}`")));
        };
        let (reply, replied) = oneshot::channel();
        let delivery = Delivery { caller, request, reply };
        if handle.requests.send(delivery).is_err() {
            return Err(Refusal::Retry(format!("`{component}` is stopped")));
        }
        replied
            .await
            .unwrap_or_else(|_| Err(Refusal::Retry(format!("`{component}`'s instance ended"))))
    }

    /// Asks what answers package `identity` for component `from` of this kernel.
    async fn relay(&self, from: String, identity: &str, request: Vec<u8>) -> Result<Vec<u8>, Refusal> {
        let target = lock(&self.0.routes).get(identity).cloned();
        match target {
            None => Err(Refusal::Reject(format!("no route to `{identity}`"))),
            Some(Target::Local(component)) => {
                let caller = Caller::Component(Placement {
                    component: from,
                    host: self.0.host.clone(),
                });
                self.deliver(&component, caller, request).await
            }
            Some(Target::Remote { component, client }) => {
                let ask = Ask { from, to: component, request };
                client
                    .rpc(ask)
                    .await
                    .unwrap_or_else(|error| Err(Refusal::Retry(error.to_string())))
            }
        }
    }

    /// Links `import`, package `identity`'s `ask`, for component `name`.
    fn link_ask(&self, linker: &mut Linker<State>, import: &str, name: &str, identity: String) -> wasmtime::Result<()> {
        let (kernel, from) = (Arc::downgrade(&self.0), name.to_owned());
        linker
            .instance(import)?
            .func_wrap_concurrent("ask", move |_, (request,): (Vec<u8>,)| {
                let (kernel, from, identity) = (kernel.clone(), from.clone(), identity.clone());
                Box::pin(async move {
                    let reply = match upgrade(&kernel) {
                        Some(kernel) => kernel.relay(from, &identity, request).await,
                        None => Err(Refusal::Retry("the kernel stopped".to_owned())),
                    };
                    Ok((reply,))
                })
            })
    }

    /// Links `import`, topic `identity`'s `publish`, for component `name`: its events stored in
    /// the kernel's table of the topic.
    fn link_publish(&self, linker: &mut Linker<State>, import: &str, name: &str, identity: String) -> wasmtime::Result<()> {
        let (kernel, author) = (Arc::downgrade(&self.0), name.to_owned());
        linker.instance(import)?.func_wrap_concurrent(
            "publish",
            move |_, (key, value, blobs, after): (Vec<u8>, Option<Vec<u8>>, Vec<Blob>, Option<u64>)| {
                let (kernel, author, identity) = (kernel.clone(), author.clone(), identity.clone());
                Box::pin(async move {
                    let Some(kernel) = upgrade(&kernel) else {
                        return Ok((Err(Refusal::Retry("the kernel stopped".to_owned())),));
                    };
                    let mut topics = lock(&kernel.0.topics);
                    let table = topics.entry(identity).or_default();
                    if let Some(newest) = table.get(&key)
                        && after.is_some_and(|after| newest.offset > after)
                    {
                        return Ok((Ok(Published::Conflict(newest.offset)),));
                    }
                    let offset = kernel.0.offset.fetch_add(1, Ordering::SeqCst);
                    let author = Caller::Component(Placement {
                        component: author,
                        host: kernel.0.host.clone(),
                    });
                    let event = Event { offset, time: 0, author, key: key.clone(), value, blobs };
                    table.insert(key, event);
                    Ok((Ok(Published::Stored(offset)),))
                })
            },
        )
    }

    /// Links `import`, topic `identity`'s `read`, to the kernel's table of the topic.
    fn link_read(&self, linker: &mut Linker<State>, import: &str, identity: String) -> wasmtime::Result<()> {
        let kernel = Arc::downgrade(&self.0);
        let mut instance = linker.instance(import)?;
        let table = move |kernel: &Weak<Inner>, identity: &str| {
            upgrade(kernel).map(|kernel| kernel.table(identity))
        };
        {
            let (kernel, identity) = (kernel.clone(), identity.clone());
            instance.func_wrap_concurrent("get", move |_, (key,): (Vec<u8>,)| {
                let found = table(&kernel, &identity).map(|table| table.get(&key).cloned());
                Box::pin(async move { Ok((found.ok_or_else(|| Refusal::Retry("the kernel stopped".to_owned())),)) })
            })?;
        }
        {
            let (kernel, identity) = (kernel.clone(), identity.clone());
            instance.func_wrap_concurrent("entries", move |_, (after, limit): (Option<Vec<u8>>, u32)| {
                let found = table(&kernel, &identity).map(|table| {
                    let from = after.map_or(std::ops::Bound::Unbounded, std::ops::Bound::Excluded);
                    let range = table.range((from, std::ops::Bound::Unbounded));
                    range.take(limit as usize).map(|(_, event)| event.clone()).collect::<Vec<_>>()
                });
                Box::pin(async move { Ok((found.ok_or_else(|| Refusal::Retry("the kernel stopped".to_owned())),)) })
            })?;
        }
        instance.func_wrap_concurrent("range", move |_, (after, limit): (Option<u64>, u32)| {
            let found = table(&kernel, &identity).map(|table| {
                let mut events: Vec<Event> = table.into_values().filter(|event| after.is_none_or(|after| event.offset > after)).collect();
                events.sort_by_key(|event| event.offset);
                events.truncate(limit as usize);
                events
            });
            Box::pin(async move { Ok((found.ok_or_else(|| Refusal::Retry("the kernel stopped".to_owned())),)) })
        })
    }
}

impl Inner {
    fn new(host: &str, endpoint: Option<(net::Endpoint, Router)>) -> Inner {
        Inner {
            host: host.to_owned(),
            engine: Engine::default(),
            components: Mutex::default(),
            routes: Mutex::default(),
            topics: Mutex::default(),
            offset: AtomicU64::new(0),
            hosts: Mutex::default(),
            endpoint,
        }
    }
}

fn upgrade(kernel: &Weak<Inner>) -> Option<Kernel> {
    kernel.upgrade().map(Kernel)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Runs one instance of a component at a time, each until it traps, delivering `requests` to it;
/// returns once the kernel drops the component. A request in flight when an instance ends is
/// answered `retry`, by its reply's sender dropping.
async fn supervise(
    engine: Engine,
    pre: InstancePre<State>,
    exports: Exports,
    mut requests: mpsc::UnboundedReceiver<Delivery>,
    instances: Arc<AtomicU64>,
) {
    loop {
        let mut store = Store::new(
            &engine,
            State {
                wasi: WasiCtxBuilder::new().inherit_stderr().build(),
                table: ResourceTable::new(),
            },
        );
        let started = async {
            let instantiating = std::time::Instant::now();
            let instance = pre.instantiate_async(&mut store).await?;
            eprintln!("instantiated in {:?}", instantiating.elapsed());
            let answer = exports.answer.as_deref().map(|name| func(&instance, &mut store, name, "answer")).transpose()?;
            let run = exports.run.as_deref().map(|name| func(&instance, &mut store, name, "run")).transpose()?;
            wasmtime::Result::<_>::Ok((answer, run))
        };
        let (answer, run) = match started.await {
            Ok(funcs) => funcs,
            Err(error) => {
                eprintln!("instance failed to start: {error:#}");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        instances.fetch_add(1, Ordering::SeqCst);
        let ended = store
            .run_concurrent(async |accessor| serve(accessor, answer, run, &mut requests).await)
            .await;
        match ended {
            Ok(Ok(())) => return,
            Ok(Err(error)) | Err(error) => eprintln!("instance ended: {error:#}"),
        }
    }
}

/// Returns function `name` of the instance `interface` exports.
fn func<P, R>(instance: &Instance, store: &mut Store<State>, interface: &str, name: &str) -> wasmtime::Result<TypedFunc<P, R>>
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

/// Calls `run` again each time it returns, and `answer` for each request, concurrently; returns
/// an instance's trap, or once `requests` ends.
async fn serve(
    accessor: &Accessor<State>,
    answer: Option<Answer>,
    run: Option<Run>,
    requests: &mut mpsc::UnboundedReceiver<Delivery>,
) -> wasmtime::Result<()> {
    let mut calls: FuturesUnordered<Call<'_>> = FuturesUnordered::new();
    if let Some(run) = run {
        calls.push(Box::pin(async move {
            loop {
                let (_ran,) = run.call_concurrent(accessor, ()).await?;
            }
        }));
    }
    loop {
        tokio::select! {
            delivery = requests.recv() => {
                let Some(Delivery { caller, request, reply }) = delivery else {
                    return Ok(());
                };
                let Some(answer) = answer else {
                    drop(reply.send(Err(Refusal::Reject("the component answers no request".to_owned()))));
                    continue;
                };
                calls.push(Box::pin(async move {
                    let (answered,) = answer.call_concurrent(accessor, (caller, request)).await?;
                    drop(reply.send(answered));
                    Ok(())
                }));
            }
            Some(called) = calls.next() => called?,
        }
    }
}
