//! [`App`]: one component, prepared to serve, and the host's side of its world: `belmont:log`
//! and `belmont:cluster` over the log, `wasi:http/types`, and the `wasi:cli`, `wasi:clocks` and
//! `wasi:random` that Rust's std imports, with a fixed clock and a seeded generator.

use std::path::Path;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use crate::error::Error;
use futures_util::{Stream, StreamExt as _, stream};
use identity::Name;
use log::{Log, Offset, Payload, Record};
use rand::SeedableRng as _;
use rand::rngs::StdRng;
use tokio::sync::oneshot;
use tokio::time::error::Elapsed;
use tokio::time::{Instant, Sleep};
use wasmtime::component::{
    Access, Accessor, Component, Destination, HasSelf, Linker, ResourceTable, StreamProducer,
    StreamReader, StreamResult, TaskGroupId, VecBuffer,
};
use wasmtime::{Config, Engine, Store, StoreContextMut};
use wasmtime_wasi::{HostMonotonicClock, HostWallClock, WasiCtx, WasiCtxView, WasiView};
use wasmtime_wasi_http::handler::{
    HandlerState, Instance, ProxyPre, ShouldAccept, WorkerExpiration, WorkerState, WorkerStatus,
};
use wasmtime_wasi_http::p3::bindings::{ServicePre, http::types};
use wasmtime_wasi_http::{
    RequestOptions, WasiBody, WasiHttp, WasiHttpCtx, WasiHttpCtxView, WasiHttpHooks, WasiHttpView,
};

mod bindings {
    wasmtime::component::bindgen!({
        path: "wit",
        world: "belmont:app/imports",
        imports: {
            "belmont:log/log.read": store | trappable,
            "belmont:log/log.append": store | trappable,
            "belmont:cluster/cluster.declarations": store | trappable,
            "belmont:cluster/cluster.deploys": store | trappable,
            "belmont:cluster/cluster.statuses": store | trappable,
            "belmont:cluster/cluster.provisions": store | trappable,
        },
    });
}

use bindings::belmont::cluster::cluster;
use bindings::belmont::log::log as wit;

/// The seed of every instance's generators.
const SEED: u64 = 0;

/// The period of the engine's epoch, the unit a deadline interrupts a running component in.
const TICK: Duration = Duration::from_millis(10);

/// Returns an engine whose epoch advances every [`TICK`] while the engine lives, so a store's
/// epoch deadline interrupts its running component.
pub(crate) fn engine() -> wasmtime::Result<Engine> {
    let engine = Engine::new(Config::new().epoch_interruption(true))?;
    let weak = engine.weak();
    std::thread::Builder::new()
        .name("apps-epoch".to_owned())
        .spawn(move || {
            while let Some(engine) = weak.upgrade() {
                engine.increment_epoch();
                drop(engine);
                std::thread::sleep(TICK);
            }
        })?;
    Ok(engine)
}

/// Returns the linker of an app's world: `belmont:log`, `belmont:cluster`, `wasi:http/types`,
/// and `wasi:cli`, `wasi:clocks` and `wasi:random`. A component importing anything else fails to
/// prepare against it.
pub(crate) fn linker(engine: &Engine) -> wasmtime::Result<Linker<State>> {
    let mut linker = Linker::new(engine);
    wit::add_to_linker::<_, HasSelf<Belmont>>(&mut linker, |state: &mut State| &mut state.belmont)?;
    cluster::add_to_linker::<_, HasSelf<Belmont>>(&mut linker, |state: &mut State| {
        &mut state.belmont
    })?;
    types::add_to_linker::<_, WasiHttp>(&mut linker, State::http)?;
    wasmtime_wasi::p3::cli::add_to_linker(&mut linker)?;
    wasmtime_wasi::p3::clocks::add_to_linker(&mut linker)?;
    wasmtime_wasi::p3::random::add_to_linker(&mut linker)?;
    Ok(linker)
}

/// One app's component, compiled and linked, which [`HandlerState::instantiate`] instantiates
/// afresh for each request.
pub(crate) struct App {
    engine: Engine,
    pre: ProxyPre<State>,
    log: Log,
    topics: String,
    deadline: Duration,
}

impl App {
    /// Compiles the component at `path` as the app `name` and links it with `linker`. Each
    /// request has `deadline` to complete, the component's run and its calls to the log both.
    pub(crate) fn new(
        linker: &Linker<State>,
        path: &Path,
        name: &Name,
        log: Log,
        deadline: Duration,
    ) -> wasmtime::Result<App> {
        let engine = linker.engine().clone();
        let component = Component::from_file(&engine, path)?;
        let pre = ServicePre::new(linker.instantiate_pre(&component)?)?;
        Ok(App {
            engine,
            pre: ProxyPre::P3(pre),
            log,
            topics: format!("app/{name}/"),
            deadline,
        })
    }
}

impl HandlerState for App {
    type StoreData = State;
    type WorkerExpiration = Expiration;
    type WorkerState = OneRequest;

    /// Returns a fresh instance, whose one request ends at its deadline: the epoch interrupts its
    /// running component, and each call to the log times out.
    async fn instantiate(&self) -> wasmtime::Result<Instance<State, Expiration, OneRequest>> {
        let deadline = Instant::now() + self.deadline;
        let wasi = WasiCtx::builder()
            .inherit_stdout()
            .inherit_stderr()
            .wall_clock(Epoch)
            .monotonic_clock(Epoch)
            .secure_random(StdRng::seed_from_u64(SEED))
            .insecure_random(StdRng::seed_from_u64(SEED))
            .insecure_random_seed(u128::from(SEED))
            .build();
        let state = State {
            table: ResourceTable::new(),
            wasi,
            http: WasiHttpCtx::new(),
            hooks: Hooks,
            failure: None,
            belmont: Belmont {
                log: self.log.clone(),
                topics: self.topics.clone(),
                deadline,
            },
        };
        let mut store = Store::new(&self.engine, state);
        store.set_epoch_deadline(ticks(self.deadline));
        store.epoch_deadline_trap();
        let proxy = self.pre.instantiate_async(&mut store).await?;
        Ok(Instance {
            store,
            proxy,
            view: State::http,
            expiration: Expiration(Box::pin(tokio::time::sleep_until(deadline + 2 * TICK))),
            state: OneRequest,
        })
    }
}

/// One instance's store data: its resource table, the context of each interface it imports, and
/// where its request learns why the instance failed.
pub(crate) struct State {
    table: ResourceTable,
    wasi: WasiCtx,
    http: WasiHttpCtx,
    hooks: Hooks,
    failure: Option<Failure>,
    belmont: Belmont,
}

/// Where a request learns the error its instance failed with, which `ProxyHandler::handle`
/// reports only as a trap or panic.
pub(crate) type Failure = oneshot::Sender<wasmtime::Error>;

impl WasiView for State {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl WasiHttpView for State {
    fn http(&mut self) -> WasiHttpCtxView<'_> {
        WasiHttpCtxView {
            ctx: &mut self.http,
            table: &mut self.table,
            hooks: &mut self.hooks,
        }
    }
}

/// The clock an instance reads: the Unix epoch, still.
struct Epoch;

impl HostWallClock for Epoch {
    fn resolution(&self) -> Duration {
        Duration::from_nanos(1)
    }

    fn now(&self) -> Duration {
        Duration::ZERO
    }
}

impl HostMonotonicClock for Epoch {
    fn resolution(&self) -> u64 {
        1
    }

    fn now(&self) -> u64 {
        0
    }
}

/// The host's `wasi:http` hooks. `wasi:http/client` is outside an app's world, so a request is
/// refused.
struct Hooks;

impl WasiHttpHooks for Hooks {
    fn send_request(
        &mut self,
        _request: http::Request<WasiBody>,
        _options: Option<RequestOptions>,
        _io: Box<dyn Future<Output = Result<(), wasmtime_wasi_http::Error>> + Send>,
    ) -> Box<dyn Future<Output = OutgoingResponse> + Send> {
        Box::new(std::future::ready(Err(
            wasmtime_wasi_http::Error::HttpRequestDenied,
        )))
    }
}

/// What `WasiHttpHooks::send_request` resolves to.
type OutgoingResponse = Result<
    (
        http::Response<WasiBody>,
        Box<dyn Future<Output = Result<(), wasmtime_wasi_http::Error>> + Send>,
    ),
    wasmtime_wasi_http::Error,
>;

/// A worker's policy: accept one request, then exit once the response and the guest's work after
/// it are done.
pub(crate) struct OneRequest;

impl WorkerState for OneRequest {
    type StoreData = State;
    type RequestData = Failure;

    fn should_accept_request(&self, _concurrent: usize, total: usize) -> ShouldAccept {
        if total == 0 {
            ShouldAccept::Yes
        } else {
            ShouldAccept::Never
        }
    }

    fn on_request_start(
        &self,
        mut store: StoreContextMut<'_, State>,
        failure: Failure,
        _task_group: TaskGroupId,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + Sync>> {
        store.data_mut().failure = Some(failure);
        Box::pin(std::future::pending())
    }

    fn drop(&self, store: Store<State>, result: wasmtime::Result<()>) {
        if let (Err(error), Some(failure)) = (result, store.into_data().failure) {
            _ = failure.send(error);
        }
    }
}

/// Returns the epoch ticks within `deadline`, rounded up.
fn ticks(deadline: Duration) -> u64 {
    u64::try_from(deadline.as_nanos().div_ceil(TICK.as_nanos())).unwrap_or(u64::MAX)
}

/// A worker's expiration: two ticks past its request's deadline, when the epoch has interrupted
/// the component and every call to the log has timed out. `ProxyHandler` polls it outside the
/// store's event loop, so it ends an instance whose loop is blocked.
pub(crate) struct Expiration(Pin<Box<Sleep>>);

impl WorkerExpiration for Expiration {
    fn poll(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        _status: WorkerStatus,
        _start: std::time::Instant,
    ) -> Poll<()> {
        self.0.as_mut().poll(cx)
    }
}

/// The host's side of `belmont:log` and `belmont:cluster` for one instance: the log, the prefix
/// of the app's own topics, and the request's deadline.
struct Belmont {
    log: Log,
    topics: String,
    deadline: Instant,
}

/// Records as an instance reads them: each item converted, the stream trapping the guest on an
/// error.
type Records<T> = Pin<Box<dyn Stream<Item = wasmtime::Result<T>> + Send>>;

impl Belmont {
    /// Returns `topic`'s records from `from` to its current end, each payload as stored.
    fn read(&self, topic: String, from: u64) -> Records<Record<Vec<u8>>> {
        let log = self.log.clone();
        let deadline = self.deadline;
        history(async move {
            let history = log.history(&topic, Offset::from(from));
            tokio::time::timeout_at(deadline, history).await
        })
    }

    /// Returns `T`'s topic from `from` to its current end, each record decoded and converted. A
    /// record of a newer version than `T` reads is skipped.
    fn records<T: Payload, W: From<Record<T>> + Send + 'static>(&self, from: u64) -> Records<W> {
        self.read(T::TOPIC.to_owned(), from)
            .filter_map(|record| async move {
                let record = match record {
                    Ok(record) => record,
                    Err(error) => return Some(Err(error)),
                };
                match T::decode(&record.payload) {
                    Ok(payload) => Some(Ok(W::from(Record {
                        offset: record.offset,
                        time: record.time,
                        author: record.author,
                        payload,
                    }))),
                    Err(identity::Error::Version { .. }) => None,
                    Err(error) => Some(Err(wasmtime::Error::new(error))),
                }
            })
            .boxed()
    }
}

/// Returns the records `history` resolves to, one at a time. The log's error, or its deadline
/// passing, ends the stream with an error, which traps the guest.
fn history<F>(history: F) -> Records<Record<Vec<u8>>>
where
    F: Future<Output = Result<log::Result<Vec<Record<Vec<u8>>>>, Elapsed>> + Send + 'static,
{
    stream::once(history)
        .flat_map(|records| {
            let records: Vec<_> = match records {
                Ok(Ok(records)) => records.into_iter().map(Ok).collect(),
                Ok(Err(error)) => vec![Err(wasmtime::Error::new(error))],
                Err(Elapsed { .. }) => vec![Err(wasmtime::Error::new(Error::LogDeadline))],
            };
            stream::iter(records)
        })
        .boxed()
}

impl wit::Host for Belmont {}

impl<T> wit::HostWithStore<T> for HasSelf<Belmont> {
    fn read(
        mut store: Access<'_, T, Self>,
        topic: String,
        from: u64,
    ) -> wasmtime::Result<StreamReader<wit::Record>> {
        let records = store
            .get()
            .read(topic, from)
            .map(|record| record.map(wit::Record::from));
        StreamReader::new(store, Producer(records.boxed()))
    }

    async fn append(
        accessor: &Accessor<T, Self>,
        topic: String,
        payload: Vec<u8>,
    ) -> wasmtime::Result<Result<u64, String>> {
        let (log, topics, deadline) = accessor.with(|mut store| {
            let belmont = store.get();
            (
                belmont.log.clone(),
                belmont.topics.clone(),
                belmont.deadline,
            )
        });
        if !topic.starts_with(&topics) {
            return Ok(Err(format!(
                "expected a topic under `{topics}`, found `{topic}`"
            )));
        }
        // TODO: keep a writer per topic across appends; each append opens one.
        let appended = async { log.open(&topic).await?.append(&payload).await };
        let appended = tokio::time::timeout_at(deadline, appended)
            .await
            .map_err(|Elapsed { .. }| wasmtime::Error::new(Error::LogDeadline))?;
        Ok(appended.map(u64::from).map_err(|error| error.to_string()))
    }
}

impl cluster::Host for Belmont {}

impl<T> cluster::HostWithStore<T> for HasSelf<Belmont> {
    fn declarations(
        mut store: Access<'_, T, Self>,
        from: u64,
    ) -> wasmtime::Result<StreamReader<cluster::DeclarationRecord>> {
        let records = store.get().records::<protocol::Declaration, _>(from);
        StreamReader::new(store, Producer(records))
    }

    fn deploys(
        mut store: Access<'_, T, Self>,
        from: u64,
    ) -> wasmtime::Result<StreamReader<cluster::DeployRecord>> {
        let records = store.get().records::<protocol::Deploy, _>(from);
        StreamReader::new(store, Producer(records))
    }

    fn statuses(
        mut store: Access<'_, T, Self>,
        from: u64,
    ) -> wasmtime::Result<StreamReader<cluster::StatusRecord>> {
        let records = store.get().records::<protocol::Status, _>(from);
        StreamReader::new(store, Producer(records))
    }

    fn provisions(
        mut store: Access<'_, T, Self>,
        from: u64,
    ) -> wasmtime::Result<StreamReader<cluster::ProvisionRecord>> {
        let records = store.get().records::<protocol::Provision, _>(from);
        StreamReader::new(store, Producer(records))
    }
}

/// A [`Records`] stream as the host's end of a component `stream<T>`: each guest read takes the
/// items the stream has ready, up to the read's length, and an error traps the guest.
struct Producer<T>(Records<T>);

impl<T, D> StreamProducer<D> for Producer<T>
where
    T: Send + Sync + 'static,
{
    type Item = T;
    type Buffer = VecBuffer<T>;

    fn poll_produce<'a>(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        mut store: StoreContextMut<'a, D>,
        mut destination: Destination<'a, T, VecBuffer<T>>,
        finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        // A zero-length read asks whether the stream is open; it takes no item.
        let Some(capacity) = destination.remaining(&mut store).map(|n| n.max(1)) else {
            return Poll::Ready(Ok(StreamResult::Completed));
        };
        let mut items = Vec::new();
        let result = loop {
            if items.len() == capacity {
                break StreamResult::Completed;
            }
            match self.0.poll_next_unpin(cx) {
                Poll::Ready(Some(Ok(item))) => items.push(item),
                Poll::Ready(Some(Err(error))) => return Poll::Ready(Err(error)),
                Poll::Ready(None) => break StreamResult::Dropped,
                Poll::Pending if !items.is_empty() => break StreamResult::Completed,
                Poll::Pending if finish => return Poll::Ready(Ok(StreamResult::Cancelled)),
                Poll::Pending => return Poll::Pending,
            }
        };
        destination.set_buffer(items.into());
        Poll::Ready(Ok(result))
    }
}

impl From<Record<Vec<u8>>> for wit::Record {
    fn from(record: Record<Vec<u8>>) -> Self {
        wit::Record {
            offset: record.offset.into(),
            time: record.time.to_string(),
            author: record.author.to_string(),
            payload: record.payload,
        }
    }
}

/// Converts a system record to its WIT record: the offset, the time and the author's id as text,
/// and the payload converted.
macro_rules! record {
    ($payload:ty => $record:ident) => {
        impl From<Record<$payload>> for cluster::$record {
            fn from(record: Record<$payload>) -> Self {
                cluster::$record {
                    offset: record.offset.into(),
                    time: record.time.to_string(),
                    author: record.author.to_string(),
                    payload: record.payload.into(),
                }
            }
        }
    };
}

record!(protocol::Declaration => DeclarationRecord);
record!(protocol::Deploy => DeployRecord);
record!(protocol::Status => StatusRecord);
record!(protocol::Provision => ProvisionRecord);

/// Returns each item's text form.
fn texts<T: ToString>(items: impl IntoIterator<Item = T>) -> Vec<String> {
    items.into_iter().map(|item| item.to_string()).collect()
}

impl From<protocol::Declaration> for cluster::Declaration {
    fn from(declaration: protocol::Declaration) -> Self {
        let topology = &declaration.topology;
        let roles = topology.roles();
        cluster::Declaration {
            source: declaration.source.to_string(),
            closure: declaration.closure.to_string(),
            belmont: declaration.belmont.to_string(),
            topology: cluster::Topology {
                hosts: topology
                    .hosts()
                    .iter()
                    .map(|(name, id)| (name.to_string(), id.to_string()))
                    .collect(),
                roles: cluster::Roles {
                    log: roles.log.to_string(),
                    provisioner: roles.provisioner.as_ref().map(Name::to_string),
                    object: texts(&roles.object),
                    builder: texts(&roles.builder),
                },
                apps: topology
                    .apps()
                    .iter()
                    .map(|(name, app)| cluster::App {
                        name: name.to_string(),
                        hosts: texts(&app.hosts),
                        domain: app.domain.clone(),
                    })
                    .collect(),
                operators: texts(topology.operators()),
            },
        }
    }
}

impl From<protocol::Deploy> for cluster::Deploy {
    fn from(deploy: protocol::Deploy) -> Self {
        cluster::Deploy {
            host: deploy.host.to_string(),
            declaration: deploy.declaration.into(),
            result: deploy
                .result
                .map(|(system, closure)| (system.to_string(), closure.to_string())),
        }
    }
}

impl From<protocol::Status> for cluster::Status {
    fn from(status: protocol::Status) -> Self {
        cluster::Status {
            system: status.system.to_string(),
            result: status.result,
        }
    }
}

impl From<protocol::Provision> for cluster::Provision {
    fn from(provision: protocol::Provision) -> Self {
        cluster::Provision {
            declaration: provision.declaration.into(),
            result: provision.result,
        }
    }
}
